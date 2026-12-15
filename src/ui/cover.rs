use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
};

use blit::Ui;
use blit_desktop::GraphicsBackend as _;
use blit_gui::{
    color::Color,
    image::{Image, ImageData, ImageFit, ImageFormat, ImageHandle, ImagePixels},
    rectangle::Rectangle,
    style::{BorderRadius, Fill},
    text::{HorizontalAlign, Text, TextOptions, TextStyle, VerticalAlign},
};
use blit_widget::layout::{Align, Justify, flex};
use image::GenericImageView as _;

use crate::domain::models::{AlbumId, Library};
use crate::domain::state::Section;

use crate::ui::theme::{CoverAccent, DEFAULT_ACCENT, chroma_fraction, rgb_to_oklch};

/// Album covers, keyed by AlbumId (one decode per album).
///
/// Design notes:
/// * Workers re-read the embedded art from a representative song file
///   (`Library::cover_source`) when the cover is first shown. Memory
///   and the on-disk library cache therefore scale with track metadata.
/// * Decoded textures live in a bounded LRU: GPU memory is capped at
///   ~MAX_CACHED_COVERS x 256KiB regardless of how the user scrolls,
///   and recently seen covers survive scrolling away and back.
/// * Accents are retained for the library's lifetime (a few bytes per
///   album, bounded by the library size), so the backdrop theme can
///   switch instantly, texture cached or evicted.
/// * Requests have two lanes: normal (song rows) and urgent (the player
///   bar's playing cover, whose accent also drives the theme). Stale
///   queued requests are pruned by `retain` when the list jumps.
pub struct CoverCache {
    handles: HashMap<AlbumId, CacheEntry>,
    slots: HashMap<AlbumId, Slot>,
    missing: HashMap<AlbumId, std::time::Instant>,
    accents: HashMap<AlbumId, CoverAccent>,
    queue: Arc<CoverQueue>,
    library: Arc<Library>,
    results: Receiver<WorkerMsg>,
    tick: u64,
    next_gen: u64,
    uploads_this_frame: usize,
    last_retain_key: Option<RetainKey>,
}

/// identity of the retained window (section, search generation,
/// first/last rendered index, playing album, list length);
/// retain() is skipped while this is unchanged
pub type RetainKey = (Section, u64, usize, usize, Option<AlbumId>, usize);

/// hard bound on decoded GPU textures: 192 x (256x256 RGBA) ~= 48 MiB
const MAX_CACHED_COVERS: usize = 192;
/// decoded-but-not-yet-uploaded slots kept outside the retain window
const MAX_READY_SLOTS: usize = 48;
/// max texture uploads per frame on the UI thread (urgent bypasses):
/// bounds the first-scroll-through-a-region upload burst
const MAX_UPLOADS_PER_FRAME: usize = 4;
const THUMB_MAX: u32 = 192;

struct CacheEntry {
    handle: ImageHandle,
    last_used: u64,
}

enum Slot {
    /// request generation: results carrying an older generation (the
    /// request was pruned and re-issued while in flight) are ignored
    Pending(u64),
    Ready(ImageData),
}

enum WorkerMsg {
    Ready {
        album: AlbumId,
        generation: u64,
        image: ImageData,
        accent: CoverAccent,
    },
    Missing {
        album: AlbumId,
        generation: u64,
    },
}

impl Drop for CoverCache {
    fn drop(&mut self) {
        self.queue.close();
    }
}

impl CoverCache {
    pub fn new(proxy: blit_desktop::EventLoopProxy<()>, library: Arc<Library>) -> Self {
        let queue = Arc::new(CoverQueue::new(library.clone()));
        let (sender, results) = channel::<WorkerMsg>();
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 8);
        queue.live.store(workers, Ordering::Relaxed);
        for i in 0..workers {
            let spawned = std::thread::Builder::new()
                .name(format!("cover_worker-{i}"))
                .spawn({
                    let queue = queue.clone();
                    let sender = sender.clone();
                    let proxy = proxy.clone();
                    move || cover_pool_worker(queue, sender, proxy)
                });
            if let Err(e) = spawned {
                eprintln!("rust_music: failed to spawn cover worker {i}: {e}");
                queue.live.fetch_sub(1, Ordering::Relaxed);
            }
        }
        Self {
            handles: HashMap::new(),
            slots: HashMap::new(),
            missing: HashMap::new(),
            accents: HashMap::new(),
            queue,
            library,
            results,
            tick: 0,
            next_gen: 0,
            uploads_this_frame: 0,
            last_retain_key: None,
        }
    }

    /// point workers (and urgent lookups) at an incrementally updated
    /// library. AlbumIds are stable across the swap, so decoded
    /// handles, slots and accents carry over; only the missing set
    /// and retain key reset (a changed cover source must re-decode).
    pub fn set_library(&mut self, library: Arc<Library>) {
        self.queue.set_library(library.clone());
        self.library = library;
        self.missing.clear();
        self.last_retain_key = None;
    }

    /// pick up every decode finished since the last frame (called once
    /// per frame by the App; workers coalesce their wakeups to match).
    /// Results whose generation no longer matches the pending slot
    /// (pruned and re-issued while in flight) are dropped.
    pub fn drain(&mut self) {
        self.queue.wake_pending.store(false, Ordering::Relaxed);
        self.uploads_this_frame = 0;
        while let Ok(msg) = self.results.try_recv() {
            match msg {
                WorkerMsg::Ready {
                    album,
                    generation,
                    image,
                    accent,
                } => {
                    if matches!(self.slots.get(&album), Some(Slot::Pending(g)) if *g == generation)
                    {
                        self.accents.insert(album, accent);
                        self.slots.insert(album, Slot::Ready(image));
                    }
                }
                WorkerMsg::Missing { album, generation } => {
                    if matches!(self.slots.get(&album), Some(Slot::Pending(g)) if *g == generation)
                    {
                        self.slots.remove(&album);
                        self.missing.insert(album, std::time::Instant::now());
                    }
                }
            }
        }
    }

    pub fn accents(&self) -> &HashMap<AlbumId, CoverAccent> {
        &self.accents
    }

    pub fn retain_is_current(&self, key: RetainKey) -> bool {
        self.last_retain_key == Some(key)
    }

    /// the list has settled on `ids` (window around the viewport plus
    /// the playing album): drop queued requests outside it. No-op
    /// while `key` is unchanged. Handles are governed by the LRU cap;
    /// accents and the missing set are kept.
    pub fn retain(&mut self, key: RetainKey, ids: &HashSet<AlbumId>) {
        if self.last_retain_key == Some(key) {
            return;
        }
        self.last_retain_key = Some(key);
        self.queue.retain(ids);
        self.slots
            .retain(|k, v| ids.contains(k) || matches!(v, Slot::Ready(_)));
        // bound decoded-but-not-uploaded slots kept outside the window
        let ready = self
            .slots
            .values()
            .filter(|v| matches!(v, Slot::Ready(_)))
            .count();
        if ready > MAX_READY_SLOTS {
            self.slots
                .retain(|k, v| ids.contains(k) || !matches!(v, Slot::Ready(_)));
        }
    }

    /// `urgent` jumps the decode queue and retries a previously
    /// missing album (used for the playing song in the player bar,
    /// where texture and accent are needed immediately)
    pub fn handle_for(
        &mut self,
        ui: &mut Ui<'_, crate::Context>,
        album: AlbumId,
        urgent: bool,
        defer: bool,
    ) -> Option<ImageHandle> {
        self.tick += 1;
        let tick = self.tick;
        if let Some(entry) = self.handles.get_mut(&album) {
            entry.last_used = tick;
            return Some(entry.handle.clone());
        }
        if let Some(since) = self.missing.get(&album) {
            if !urgent {
                return None;
            }
            // a missing album with no source in this (static) library
            // stays missing; a decode failure retries after a backoff
            if self.library.cover_source(album).is_none()
                || since.elapsed() < std::time::Duration::from_secs(5)
            {
                return None;
            }
            self.missing.remove(&album);
        }
        match self.slots.get(&album) {
            Some(Slot::Ready(_)) => {
                if !urgent && self.uploads_this_frame >= MAX_UPLOADS_PER_FRAME {
                    // decoded but throttled: schedule a retry next frame
                    // (nothing else may wake the loop once workers idle)
                    ui.request_frame();
                    return None;
                }
                self.uploads_this_frame += 1;
                let Some(Slot::Ready(data)) = self.slots.remove(&album) else {
                    unreachable!()
                };
                let handle = ui.context_mut().graphics.create_image(data);
                if self.handles.len() >= MAX_CACHED_COVERS {
                    let lru = self
                        .handles
                        .iter()
                        .min_by_key(|(_, e)| e.last_used)
                        .map(|(k, _)| *k);
                    if let Some(lru) = lru {
                        self.handles.remove(&lru);
                    }
                }
                self.handles.insert(
                    album,
                    CacheEntry {
                        handle: handle.clone(),
                        last_used: tick,
                    },
                );
                Some(handle)
            }
            Some(Slot::Pending(_)) if self.queue.live_workers() > 0 => {
                if urgent {
                    self.queue.promote(album);
                }
                None
            }
            _ => {
                if defer {
                    // list still moving: the settled frame will request it then
                    return None;
                }
                if self.queue.live_workers() == 0 {
                    // no worker to decode: do it on this thread rather
                    // than wedging the slot in Pending forever
                    self.slots.remove(&album);
                    match self
                        .library
                        .cover_source(album)
                        .and_then(read_cover_bytes)
                        .and_then(|bytes| decode_cover(&bytes))
                    {
                        Some((image, accent)) => {
                            self.accents.insert(album, accent);
                            self.slots.insert(album, Slot::Ready(image));
                            ui.request_frame();
                        }
                        None => {
                            self.missing.insert(album, std::time::Instant::now());
                        }
                    }
                    return None;
                }
                self.slots.remove(&album);
                self.next_gen += 1;
                let generation = self.next_gen;
                self.slots.insert(album, Slot::Pending(generation));
                self.queue.push(album, generation, urgent);
                None
            }
        }
    }
}
/// the shared cover slot widget: decoded image if ready, otherwise a
/// placeholder with the title's initial. Used by the song list rows
/// (40px, DIM) and the player bar (80px, theme foreground, bordered)
#[allow(clippy::too_many_arguments)]
pub fn build_cover_thumbnail(
    ui: Ui<'_, crate::Context>,
    album: Option<AlbumId>,
    cover: &mut CoverCache,
    urgent: bool,
    initial: char,
    font_size: f32,
    defer: bool,
) {
    let theme = ui.context().theme;

    let mut slot = ui;
    slot.clip_rounded(8.0);
    match album.and_then(|a| cover.handle_for(&mut slot, a, urgent, defer)) {
        Some(handle) => {
            slot.insert(Image::new(handle).fit(ImageFit::Cover));
        }
        None => {
            let mut placeholder =
                slot.layout(flex::column().align(Align::Center).justify(Justify::Center));
            let rect = Rectangle::new()
                .background(Fill::Solid(theme.accent_dim))
                .radius(BorderRadius::all(8.0));
            placeholder.insert(rect);
            let label = placeholder.scratch().fmt(format_args!("{initial}"));
            placeholder.child().insert(
                Text::new(&label)
                    .style(
                        TextStyle::new()
                            .size(font_size)
                            .weight(500)
                            .color(theme.fg_variant),
                    )
                    .options(
                        TextOptions::new()
                            .max_lines(1)
                            .horizontal_align(HorizontalAlign::Center)
                            .vertical_align(VerticalAlign::Center),
                    ),
            );
        }
    }
}

struct CoverQueue {
    inner: Mutex<QueueInner>,
    available: Condvar,
    wake_pending: AtomicBool,
    live: AtomicUsize,
    /// current library snapshot for workers; swapped on incremental
    /// updates (AlbumIds are stable, so queued jobs stay valid)
    library: Mutex<Arc<Library>>,
}

#[derive(Default)]
struct QueueInner {
    urgent: VecDeque<(AlbumId, u64)>,
    normal: VecDeque<(AlbumId, u64)>,
    pending: HashSet<AlbumId>,
    closed: bool,
}

impl CoverQueue {
    fn new(library: Arc<Library>) -> Self {
        Self {
            inner: Mutex::new(QueueInner::default()),
            available: Condvar::new(),
            wake_pending: AtomicBool::new(false),
            live: AtomicUsize::new(0),
            library: Mutex::new(library),
        }
    }

    fn library_snapshot(&self) -> Arc<Library> {
        self.library.lock().unwrap().clone()
    }

    fn set_library(&self, library: Arc<Library>) {
        *self.library.lock().unwrap() = library;
    }

    fn close(&self) {
        self.inner.lock().unwrap().closed = true;
        self.available.notify_all();
    }

    fn live_workers(&self) -> usize {
        self.live.load(Ordering::Relaxed)
    }

    fn promote(&self, id: AlbumId) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(pos) = inner.normal.iter().position(|(i, _)| *i == id) {
            let item = inner.normal.remove(pos).unwrap();
            inner.urgent.push_back(item);
            self.available.notify_one();
        }
    }
    fn push(&self, id: AlbumId, generation: u64, urgent: bool) {
        let mut inner = self.inner.lock().unwrap();
        if !inner.closed && inner.pending.insert(id) {
            if urgent {
                inner.urgent.push_back((id, generation));
            } else {
                inner.normal.push_back((id, generation));
            }
            self.available.notify_one();
        }
    }
    fn pop(&self) -> Option<(AlbumId, u64)> {
        let mut inner = self.inner.lock().unwrap();
        loop {
            if inner.closed {
                return None;
            }
            let next = inner
                .urgent
                .pop_front()
                .or_else(|| inner.normal.pop_front());
            if let Some((id, generation)) = next {
                inner.pending.remove(&id);
                return Some((id, generation));
            }
            inner = self.available.wait(inner).unwrap();
        }
    }
    fn retain(&self, ids: &HashSet<AlbumId>) {
        let mut inner = self.inner.lock().unwrap();
        inner.urgent.retain(|(id, _)| ids.contains(id));
        inner.normal.retain(|(id, _)| ids.contains(id));
        inner.pending.retain(|id| ids.contains(id));
    }
}

struct LiveGuard(Arc<CoverQueue>);
impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::Relaxed);
    }
}

fn cover_pool_worker(
    queue: Arc<CoverQueue>,
    sender: Sender<WorkerMsg>,
    proxy: blit_desktop::EventLoopProxy<()>,
) {
    let _guard = LiveGuard(queue.clone());
    while let Some((album, generation)) = queue.pop() {
        let library = queue.library_snapshot();
        // a panic on malformed art must not lose this generation's job:
        // report it Missing so the slot clears and the worker survives
        let decoded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            library
                .cover_source(album)
                .and_then(read_cover_bytes)
                .and_then(|bytes| decode_cover(&bytes))
        }))
        .unwrap_or(None);
        match decoded {
            Some((image, accent)) => {
                if sender
                    .send(WorkerMsg::Ready {
                        album,
                        generation,
                        image,
                        accent,
                    })
                    .is_err()
                {
                    return;
                }
                // coalesce wakeups: only the first finisher per frame wakes
                if !queue.wake_pending.swap(true, Ordering::Relaxed)
                    && proxy.send_event(()).is_err()
                {
                    queue.wake_pending.store(false, Ordering::Relaxed);
                    return;
                }
            }
            None => {
                // no art / unreadable / undecodable: tell the UI once; the
                // placeholder it is already showing stays correct
                if sender
                    .send(WorkerMsg::Missing { album, generation })
                    .is_err()
                {
                    return;
                }
                if !queue.wake_pending.swap(true, Ordering::Relaxed)
                    && proxy.send_event(()).is_err()
                {
                    queue.wake_pending.store(false, Ordering::Relaxed);
                    return;
                }
            }
        }
    }
}

fn read_cover_bytes(path: &Path) -> Option<Vec<u8>> {
    multitag::Tag::read_from_path(path)
        .ok()?
        .get_album_info()?
        .cover
        .map(|c| c.data)
}

/// Decode embedded art to a <=256px premultiplied RGBA thumbnail plus
/// its accent color. Premultiplication happens here, on a worker:
/// blit's wgpu backend premultiplies straight RGBA per pixel on the
/// UI thread inside `create_image`, so we hand it premultiplied data.
/// The integer math matches blit's exactly ((c * a) / 255 truncated).
/// The accent is sampled from the straight-alpha pixels first, since
/// premultiplied values would darken semi-transparent art.
pub(crate) fn decode_cover(bytes: &[u8]) -> Option<(ImageData, CoverAccent)> {
    let mut limits = image::Limits::default();
    // the default is 512 MiB *per decode*; with up to 8 workers in
    // parallel that bounds nothing overall. Cap each decode at
    // 64 MiB (a 6000x6000 RGBA bitmap alone is 144 MiB).
    limits.max_alloc = Some(64 * 1024 * 1024);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let img = reader.decode().ok()?;
    // thumbnail() would upscale a 64px cover to 256px; keep small art
    // at native size and let the GPU's fit scaling handle display
    let img = if img.width() <= THUMB_MAX && img.height() <= THUMB_MAX {
        img
    } else {
        img.thumbnail(THUMB_MAX, THUMB_MAX)
    };
    let (width, height) = img.dimensions();
    let mut rgba = img.to_rgba8();
    let accent = average_rgba(rgba.as_raw(), width, height);
    premultiply(rgba.as_mut());
    Some((
        ImageData::new(
            ImagePixels::Owned(rgba.into_raw().into_boxed_slice()),
            ImageFormat::Rgba8Premultiplied,
            width,
            height,
        ),
        accent,
    ))
}

fn premultiply(rgba: &mut [u8]) {
    for p in rgba.as_chunks_mut::<4>().0 {
        let a = p[3] as u16;
        if a == 255 {
            continue;
        }
        p[0] = (p[0] as u16 * a / 255) as u8;
        p[1] = (p[1] as u16 * a / 255) as u8;
        p[2] = (p[2] as u16 * a / 255) as u8;
    }
}

/// relative chroma (fraction of the gamut maximum) below which a
/// sampled color counts as grey: its hue is quantization noise there
const GREY_SATURATION: f32 = 0.05;

fn is_grey(color: Color) -> bool {
    chroma_fraction(color) < GREY_SATURATION
}

/// hue of the default accent, used when a cover has no usable hue
fn default_hue() -> f32 {
    rgb_to_oklch(DEFAULT_ACCENT)
        .2
        .to_degrees()
        .rem_euclid(360.0)
}

fn hue_of(color: Color) -> f32 {
    rgb_to_oklch(color).2.to_degrees().rem_euclid(360.0)
}

// hue of the average sampled pixel (straight alpha, stride = width*4);
// a (near-)greyscale average takes the hue of the largest non-grey
// color in the image instead, falling back to the default accent's hue
fn average_rgba(bytes: &[u8], width: u32, height: u32) -> CoverAccent {
    if width == 0 || height == 0 {
        return CoverAccent { hue: default_hue() };
    }
    let (width, height) = (width as usize, height as usize);
    let row_step = (height / 48).max(1);
    let col_step = (width / 48).max(1);
    let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
    let mut samples: Vec<[u8; 3]> = Vec::new();
    for y in (0..height).step_by(row_step) {
        for x in (0..width).step_by(col_step) {
            let i = (y * width + x) * 4;
            let Some(pixel) = bytes.get(i..i + 4) else {
                continue;
            };
            if pixel[3] < 200 {
                continue;
            }
            samples.push([pixel[0], pixel[1], pixel[2]]);
            r += pixel[0] as u64;
            g += pixel[1] as u64;
            b += pixel[2] as u64;
            n += 1;
        }
    }
    if n == 0 {
        return CoverAccent { hue: default_hue() };
    }
    let average = Color::rgb((r / n) as u8, (g / n) as u8, (b / n) as u8);
    let hue = if !is_grey(average) {
        hue_of(average)
    } else {
        dominant_hue(&samples).unwrap_or_else(default_hue)
    };
    CoverAccent { hue }
}

// hue of the largest-coverage non-grey color among sampled pixels
// (bucketed at 4 bits/channel, largest bucket first), or None when
// every sampled color is (near-)grey
fn dominant_hue(samples: &[[u8; 3]]) -> Option<f32> {
    use std::collections::HashMap;
    let mut buckets: HashMap<u16, (u64, u64, u64, u32)> = HashMap::new();
    for &[r, g, b] in samples {
        let key = (((r >> 4) as u16) << 8) | (((g >> 4) as u16) << 4) | (b >> 4) as u16;
        let e = buckets.entry(key).or_default();
        e.0 += r as u64;
        e.1 += g as u64;
        e.2 += b as u64;
        e.3 += 1;
    }
    let mut entries: Vec<(u16, (u64, u64, u64, u32))> = buckets.into_iter().collect();
    entries.sort_by(|a, b| b.1.3.cmp(&a.1.3).then_with(|| a.0.cmp(&b.0)));
    for (_key, (r, g, b, count)) in entries {
        let rep = Color::rgb(
            (r / count as u64) as u8,
            (g / count as u64) as u8,
            (b / count as u64) as u8,
        );
        if !is_grey(rep) {
            return Some(hue_of(rep));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn premultiply_matches_blit_gpu_math() {
        let mut px = vec![200, 100, 50, 128, 10, 20, 30, 255, 90, 80, 70, 0];
        premultiply(&mut px);
        assert_eq!(px, vec![100, 50, 25, 128, 10, 20, 30, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn decode_premultiplies_but_accents_straight_pixels() {
        // 2x1 PNG: opaque pixel drives the accent, translucent pixel
        // must come out premultiplied (200*128/255 = 100 truncated)
        let img = image::RgbaImage::from_fn(2, 1, |x, _| {
            if x == 0 {
                image::Rgba([200, 100, 50, 255])
            } else {
                image::Rgba([200, 100, 50, 128])
            }
        });
        let mut buf = Vec::new();
        img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        let (data, accent) = decode_cover(&buf).unwrap();
        assert_eq!(data.format, ImageFormat::Rgba8Premultiplied);
        assert_eq!(data.pixels.bytes(), &[200, 100, 50, 255, 100, 50, 25, 128]);
        // the hue comes from the straight-alpha pixels only
        assert!((accent.hue - hue_of(Color::rgb(200, 100, 50))).abs() < 0.5);
        assert!(decode_cover(b"not an image").is_none());
    }
    #[test]
    fn greyscale_average_takes_hue_from_largest_color_else_default() {
        // 7x1 samples: grey x3, red x2, cyan x2 -> average is exact
        // grey; the grey bucket is largest but greyscale, and the
        // red/cyan tie (2 each) breaks by bucket key, so cyan's hue wins
        let mut px = Vec::new();
        for p in [
            [128, 128, 128],
            [128, 128, 128],
            [128, 128, 128],
            [255, 0, 0],
            [255, 0, 0],
            [0, 255, 255],
            [0, 255, 255],
        ] {
            px.extend_from_slice(&[p[0], p[1], p[2], 255]);
        }
        let cyan = hue_of(Color::rgb(0, 255, 255));
        assert!((average_rgba(&px, 7, 1).hue - cyan).abs() < 0.5);
        // purely greyscale cover: no second color, the default hue
        let grey = [128, 128, 128, 255, 128, 128, 128, 255];
        assert!((average_rgba(&grey, 2, 1).hue - default_hue()).abs() < 0.5);
    }

    fn album(i: u32) -> AlbumId {
        AlbumId(i)
    }

    #[test]
    fn queue_serves_urgent_first_and_retain_prunes_stale() {
        let q = CoverQueue::new(Arc::new(Library::new(Vec::new(), Vec::new())));
        q.push(album(1), 1, false);
        q.push(album(2), 1, false);
        q.push(album(3), 1, true);
        // duplicate while pending: ignored
        q.push(album(3), 2, false);
        assert_eq!(q.pop(), Some((album(3), 1)));
        // prune everything except album 1: album 2 must never decode
        q.retain(&HashSet::from([album(1)]));
        assert_eq!(q.pop(), Some((album(1), 1)));
        // re-requesting a pruned id works again (with a new generation)
        q.push(album(2), 2, false);
        assert_eq!(q.pop(), Some((album(2), 2)));
    }
}
