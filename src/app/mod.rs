use std::{
    collections::HashMap,
    sync::{
        Arc,
        mpsc::{Receiver, channel},
    },
    time::{Duration, Instant},
};

use blit::{Constraints, Easing, Sides, Size, Tween, Ui};
use blit_desktop::{Application, EventLoopProxy, wgpu};
use blit_gui::{
    color::Color,
    rectangle::Rectangle,
    style::{Border, BorderRadius, Fill, GradientStop, LinearGradient},
    text::{Text, TextOptions, TextStyle},
};
use blit_gui_widget::text_input::{TextInput, TextInputState};
use blit_widget::{
    interact,
    layout::{Align, absolute, absolute::Anchor, flex},
    scroll::ScrollListState,
};

use crate::{
    Context,
    app::input::{handle_key, search_keymap},
    domain::{
        lyrics::{Lyrics, LyricsDiskCache, LyricsKey},
        models::{Library, SongId},
        playback::RodioPlayer,
        session::Session,
        settings::Settings,
        state::{Effect, Section, State},
    },
    ui::{
        ColorExt,
        cover::CoverCache,
        lyrics::LYRICS_HEIGHT,
        player::{BAR_HEIGHT, PlayerAction, build_player},
        song_list::{ScrollRequest, build_header, build_song_list, widest_number_width},
        text_button,
        theme::Animations,
    },
};

mod input;

/// song being looked up and the worker channel returning its lyrics
type LyricsFetch = (SongId, Receiver<(SongId, LyricsKey, Option<Lyrics>)>);

/// consecutive failed Play effects per `apply` call before deferring
/// the rest to later frames (track-end detection resumes the chain)
const MAX_PLAY_FAILURES_PER_APPLY: usize = 8;

pub struct App {
    player: RodioPlayer,
    state: State,
    search_input: TextInputState,
    scrolls: [ScrollListState<f32>; 3],
    cover: CoverCache,
    animations: Animations,
    scroll_request: ScrollRequest,
    /// mirrors the search TextInput's focused state from the last
    /// bar build: gates the focused border and list selection
    search_focused: bool,
    /// cached widest-number column width, keyed by widest list length
    index_width_cache: Option<(usize, f32)>,
    /// selected-row border: shown after keyboard movement, hidden
    /// after the selection was last changed with the mouse
    selection_border_visible: bool,
    /// last mouse click on a row (section, song, instant) for
    /// double-click detection: a second click on the same song
    /// within 500ms plays
    last_click: Option<(Section, SongId, Instant)>,
    search_echo_skip: u8,
    viewport_rows: usize,
    last_viewport_height: f32,
    play_failed_pending: bool,
    profile_enabled: bool,
    proxy: EventLoopProxy<()>,
    library_rx: Option<Receiver<Arc<Library>>>,
    settings: Settings,
    /// debounced filesystem-change batches from the watcher thread
    fs_rx: Option<Receiver<Vec<std::path::PathBuf>>>,
    /// in-flight background incremental apply, if any
    fs_apply_rx: Option<Receiver<Arc<Library>>>,
    /// right-click context menu open over a song row, if any
    menu: Option<crate::ui::song_list::SongMenu>,
    /// lyrics panel revealed below the player
    lyrics_open: bool,
    lyrics_view: crate::ui::lyrics::LyricsView,
    /// fetched lyrics per song; None = fetched but unavailable,
    /// missing entry = not requested yet
    lyrics_cache: HashMap<SongId, Option<Arc<Lyrics>>>,
    /// in-flight lyrics fetch
    lyrics_pending: Option<LyricsFetch>,
    /// lyrics persisted across launches, keyed by lookup metadata
    lyrics_disk: LyricsDiskCache,
    /// saved session waiting for the initial library scan to land
    pending_session: Option<Session>,
    /// true once the saved session has been restored and state can be
    /// persisted again
    session_ready: bool,
    /// last session written to disk (to skip unchanged saves)
    last_session: Option<Session>,
    last_session_save: Instant,
    /// pointer is currently dragging the progress bar (audio is paused
    /// while scrubbing if it was playing)
    progress_dragging: bool,
    progress_was_playing: bool,
    /// optimistic progress fraction shown while dragging, before the
    /// single seek committed on release
    progress_scrub: Option<f32>,
}

fn section_index(section: Section) -> usize {
    match section {
        Section::Library => 0,
        Section::Queue => 1,
        Section::Search => 2,
    }
}

/// collect the paths of a filesystem event that can change the
/// library (creations, writes, removals, renames); reads/accesses
/// are noise (cover decodes, playback) and are dropped
fn push_event_paths(res: Result<notify::Event, notify::Error>, out: &mut Vec<std::path::PathBuf>) {
    let Ok(event) = res else {
        return;
    };
    use notify::EventKind;
    // notify reports renames as Modify(Name(..)) on this version
    if matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    ) {
        out.extend(event.paths);
    }
}

/// watch the music directories recursively; a dedicated thread
/// debounces bursts (file copies/downloads) into batches with a 1s
/// quiet period, then hands each batch to the App and pings the
/// event loop. Returns `None` if the thread cannot spawn.
fn spawn_library_watcher(
    roots: &[std::path::PathBuf],
    proxy: &EventLoopProxy<()>,
) -> Option<Receiver<Vec<std::path::PathBuf>>> {
    let (batch_tx, batch_rx) = channel();
    let (event_tx, event_rx) = channel::<Result<notify::Event, notify::Error>>();
    let roots = roots.to_vec();
    let proxy = proxy.clone();
    let spawned = std::thread::Builder::new()
        .name("library_watch".to_string())
        .spawn(move || {
            use notify::Watcher;
            let mut watcher = match notify::recommended_watcher(move |res| {
                let _ = event_tx.send(res);
            }) {
                Ok(w) => w,
                Err(e) => {
                    eprintln!("rust_music: failed to create library watcher ({e})");
                    return;
                }
            };
            for root in &roots {
                if let Err(e) = watcher.watch(root, notify::RecursiveMode::Recursive) {
                    eprintln!("rust_music: failed to watch {} ({e})", root.display());
                }
            }
            loop {
                let first = match event_rx.recv() {
                    Ok(r) => r,
                    Err(_) => return,
                };
                let mut paths = Vec::new();
                push_event_paths(first, &mut paths);
                // quiet-period debounce: a copy/download burst lands
                // as one batch, and half-written files settle first
                let mut deadline = Instant::now() + Duration::from_secs(1);
                loop {
                    match event_rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(r) => {
                            push_event_paths(r, &mut paths);
                            deadline = Instant::now() + Duration::from_secs(1);
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                if paths.is_empty() {
                    continue;
                }
                let mut seen = std::collections::HashSet::new();
                paths.retain(|p| seen.insert(p.clone()));
                if batch_tx.send(paths).is_err() {
                    return;
                }
                let _ = proxy.send_event(());
            }
        });
    match spawned {
        Ok(_) => Some(batch_rx),
        Err(e) => {
            eprintln!("rust_music: failed to spawn library watcher ({e})");
            None
        }
    }
}
impl App {
    pub(crate) fn new(proxy: EventLoopProxy<()>, settings: &Settings) -> Self {
        let mut player = RodioPlayer::open();
        player.set_volume(1.0);

        // scan on a background thread so a slow/hung filesystem cannot
        // block the first frame; the UI shows a loading state until the
        // result arrives (see poll_library)
        let empty = Arc::new(Library::new(Vec::new(), Vec::new()));
        let mut state = State::new(empty.clone());
        let mut cover = CoverCache::new(proxy.clone(), empty);
        let (tx, rx) = channel::<Arc<Library>>();
        let scan_settings = settings.clone();
        let scan_proxy = proxy.clone();
        let mut library_rx = Some(rx);
        let spawned = std::thread::Builder::new()
            .name("library_scan".to_string())
            .spawn(move || {
                let library = crate::domain::library::get_library(&scan_settings);
                if tx.send(library).is_ok() {
                    let _ = scan_proxy.send_event(());
                }
            });
        if let Err(e) = spawned {
            eprintln!("rust_music: failed to spawn library scan ({e}); scanning synchronously");
            let library = crate::domain::library::get_library(settings);
            state.library = library.clone();
            cover = CoverCache::new(proxy.clone(), library);
            library_rx = None;
        }

        subsecond::register_handler(Arc::new({
            let proxy = proxy.clone();
            move || {
                let _ = proxy.send_event(());
            }
        }));

        // watch the music directories from the start; batches are
        // debounced by the watcher thread and applied incrementally
        // in poll_fs_events (events during the initial scan simply
        // queue in the channel and apply once it lands)
        let fs_rx = spawn_library_watcher(&settings.music_directories, &proxy);

        Self {
            player,
            state,
            search_input: TextInputState::new(),
            scrolls: std::array::from_fn(|_| ScrollListState::default()),
            cover,
            animations: Animations::new(),
            scroll_request: ScrollRequest::None,
            search_focused: false,
            index_width_cache: None,
            selection_border_visible: true,
            last_click: None,
            search_echo_skip: 0,
            viewport_rows: 10,
            last_viewport_height: 0.0,
            play_failed_pending: false,
            profile_enabled: std::env::var_os("RUST_MUSIC_PROFILE").is_some(),
            proxy,
            library_rx,
            settings: settings.clone(),
            fs_rx,
            fs_apply_rx: None,
            menu: None,
            lyrics_open: false,
            lyrics_view: crate::ui::lyrics::LyricsView::new(),
            lyrics_cache: HashMap::new(),
            lyrics_pending: None,
            lyrics_disk: LyricsDiskCache::load(settings.lyrics_cache_path.clone()),
            pending_session: Session::load(&settings.session_path),
            session_ready: false,
            last_session: None,
            last_session_save: Instant::now(),
            progress_dragging: false,
            progress_was_playing: false,
            progress_scrub: None,
        }
    }

    /// restore the saved session once the initial library scan has
    /// landed; the player starts paused at the saved position
    fn restore_session(&mut self) {
        if self.session_ready || self.library_rx.is_some() {
            return;
        }
        self.session_ready = true;
        let Some(session) = self.pending_session.take() else {
            return;
        };
        let Some((path, position)) = session.restore(&mut self.state) else {
            return;
        };
        if self.player.play(&path, true).is_ok() {
            self.player.seek(position);
        } else {
            let fx = self.state.on_play_failed();
            self.apply(fx);
        }
    }

    /// write the current queue, player position and volume when they
    /// changed: structural changes and paused seeks save immediately,
    /// playing positions at most once per second (Drop writes the
    /// final position on exit)
    fn persist_session(&mut self) {
        if !self.session_ready {
            return;
        }
        let snapshot = Session::capture(&self.state, self.player.position());
        let Some(prev) = &self.last_session else {
            snapshot.save(&self.settings.session_path);
            self.last_session = Some(snapshot);
            self.last_session_save = Instant::now();
            return;
        };
        if *prev == snapshot {
            return;
        }
        if !prev.same_playback(&snapshot)
            || !self.state.player_state.is_playing()
            || self.last_session_save.elapsed() >= Duration::from_secs(1)
        {
            snapshot.save(&self.settings.session_path);
            self.last_session = Some(snapshot);
            self.last_session_save = Instant::now();
        }
    }

    /// pick up a finished lyrics fetch
    fn poll_lyrics(&mut self) {
        let Some((pending, rx)) = &self.lyrics_pending else {
            return;
        };
        let pending = *pending;
        match rx.try_recv() {
            Ok((id, key, result)) => {
                if let Some(lyrics) = &result {
                    self.lyrics_disk.insert(key, lyrics.clone());
                }
                self.lyrics_cache.insert(id, result.map(Arc::new));
                self.lyrics_pending = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // the worker died without reporting: cache a miss
                self.lyrics_pending = None;
                self.lyrics_cache.entry(pending).or_insert(None);
            }
        }
    }

    /// fetch lyrics for the playing song when the panel is open and
    /// the song is not cached yet (off the UI thread)
    fn ensure_lyrics(&mut self) {
        if !self.lyrics_open {
            return;
        }
        let Some(id) = self.state.player_state.id() else {
            return;
        };
        if self.lyrics_cache.contains_key(&id) {
            return;
        }
        let Some(song) = self.state.library.song(id) else {
            return;
        };
        if self.lyrics_pending.as_ref().is_some_and(|(p, _)| *p == id) {
            return;
        }
        let title = song.title.clone();
        let artist = song.artist.clone();
        let album = self.state.library.album_of(song).title.clone();
        let duration = song.duration;
        let key = LyricsKey::new(&title, &artist, &album, duration);
        if let Some(lyrics) = self.lyrics_disk.get(&key).cloned() {
            self.lyrics_cache.insert(id, Some(Arc::new(lyrics)));
            return;
        }
        let fetch_key = key;
        let (tx, rx) = channel();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("lyrics_fetch".to_string())
            .spawn(move || {
                let result = crate::domain::lyrics::fetch(&title, &artist, &album, duration);
                if tx.send((id, fetch_key, result)).is_ok() {
                    let _ = proxy.send_event(());
                }
            });
        if spawned.is_ok() {
            self.lyrics_pending = Some((id, rx));
        } else {
            self.lyrics_cache.insert(id, None);
        }
    }

    fn poll_library(&mut self) {
        enum Poll {
            Arrived(Arc<Library>),
            Pending,
            Gone,
        }
        let poll = match &self.library_rx {
            Some(rx) => match rx.try_recv() {
                Ok(library) => Poll::Arrived(library),
                Err(std::sync::mpsc::TryRecvError::Empty) => Poll::Pending,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Poll::Gone,
            },
            None => Poll::Pending,
        };
        match poll {
            Poll::Arrived(library) => {
                self.library_rx = None;
                self.state.library = library.clone();
                self.cover = CoverCache::new(self.proxy.clone(), library);
                // a query typed against the placeholder library is stale
                let query = self.search_input.value().to_string();
                if !query.trim().is_empty() {
                    self.state.compute_search(&query);
                }
                let idx = section_index(self.state.section);
                self.scrolls[idx].jump_to(self.state.clamped_entry(), 0.0);
            }
            Poll::Gone => {
                // scan thread died without sending: stop showing loading
                self.library_rx = None;
            }
            Poll::Pending => {}
        }
    }

    /// drain debounced watcher batches and apply them incrementally
    /// on a background thread (tag parsing must not hitch the UI);
    /// the result is swapped in by apply_library_update. Batches
    /// queue harmlessly while the initial scan or an apply is in
    /// flight, and coalesce into the next apply.
    fn poll_fs_events(&mut self) {
        if let Some(rx) = &self.fs_apply_rx {
            match rx.try_recv() {
                Ok(updated) => {
                    self.fs_apply_rx = None;
                    self.apply_library_update(updated);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.fs_apply_rx = None;
                }
            }
        }
        if self.fs_apply_rx.is_some() || self.library_rx.is_some() {
            return;
        }
        let mut paths: Vec<std::path::PathBuf> = Vec::new();
        let mut disconnected = false;
        {
            let Some(rx) = &self.fs_rx else {
                return;
            };
            loop {
                match rx.try_recv() {
                    Ok(mut batch) => paths.append(&mut batch),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.fs_rx = None;
            eprintln!("rust_music: library watcher stopped; new files appear on restart");
        }
        if paths.is_empty() {
            return;
        }
        let library = self.state.library.clone();
        let roots = self.settings.music_directories.clone();
        let (tx, rx) = channel();
        let proxy = self.proxy.clone();
        let thread_paths = paths.clone();
        let thread_roots = roots.clone();
        let spawned = std::thread::Builder::new()
            .name("library_fs_apply".to_string())
            .spawn(move || {
                if let Some(updated) =
                    crate::domain::library::apply_paths(&library, &thread_paths, &thread_roots)
                    && tx.send(updated).is_ok()
                {
                    let _ = proxy.send_event(());
                }
            });
        match spawned {
            Ok(_) => self.fs_apply_rx = Some(rx),
            Err(e) => {
                eprintln!("rust_music: failed to spawn library apply ({e}); applying inline");
                if let Some(updated) =
                    crate::domain::library::apply_paths(&self.state.library, &paths, &roots)
                {
                    self.apply_library_update(updated);
                }
            }
        }
    }

    /// swap an incrementally updated library into the session:
    /// stable ids keep queue/player/selection pointing at the same
    /// songs, so only the library reference (and the cover workers'
    /// snapshot) changes
    fn apply_library_update(&mut self, updated: Arc<Library>) {
        // keep the viewport anchored to the same first song
        let idx = section_index(self.state.section);
        let (first, within) = self.scrolls[idx].position();
        let first_id = self.state.song_at(first).map(|(id, _)| id);
        let query = self.search_input.value().to_string();
        let fx = self.state.swap_library(updated.clone(), &query);
        self.cover.set_library(updated);
        if let Some(fid) = first_id
            && let Some(pos) = self.state.view_ids().iter().position(|&x| x == fid)
        {
            self.scrolls[idx].jump_to(pos, within);
        }
        self.apply(fx);
        eprintln!(
            "rust_music: library updated, {} songs",
            self.state.library.len()
        );
    }
    // the one way to change section: owns the scroll jump and the
    // search-echo suppression that entering Search needs
    fn show_section(&mut self, section: Section) {
        self.menu = None;
        self.state.switch_section(section);
        if !matches!(section, Section::Search) {
            self.search_focused = false;
        }
        // each section keeps its own ScrollListState (position retained
        // by blit); stop the incoming one's motion at the section boundary
        self.scrolls[section_index(section)].stop();
        if matches!(section, Section::Search) && !self.search_focused {
            // the text event for the initiating '/' (or tab click) arrives
            // next frame and would land in the input we are about to focus
            self.search_echo_skip = 3;
        }
    }

    /// apply one pure-state transition to the audio device; a failed Play
    /// (vanished/corrupt file) skips to the next song;
    /// at most MAX_PLAY_FAILURES_PER_APPLY failures are probed per call, and
    /// the rest of the chain resumes on later frames via track-end
    /// detection (the sink is empty while Playing).
    pub(crate) fn apply(&mut self, effect: Option<Effect>) {
        let mut current = effect;
        let mut failures = 0usize;
        while let Some(fx) = current.take() {
            match fx {
                Effect::Play(id, paused) => {
                    let played = self
                        .state
                        .library
                        .song(id)
                        .map(|s| s.path.clone())
                        .is_some_and(|p| self.player.play(&p, paused).is_ok());
                    if !played {
                        failures += 1;
                        if failures >= MAX_PLAY_FAILURES_PER_APPLY {
                            // empty the sink so stall detection fires;
                            // frame-top resumes the chain
                            self.player.stop();
                            self.play_failed_pending = true;
                            break;
                        }
                        current = self.state.on_play_failed();
                    } else {
                        self.play_failed_pending = false;
                    }
                }
                Effect::Stop => {
                    self.player.stop();
                    self.play_failed_pending = false;
                }
                Effect::Pause => self.player.pause(),
                Effect::Resume => {
                    // a paused-at-end-of-queue player has an empty sink:
                    // restart the current song rather than silently resuming
                    if self.player.is_finished() {
                        let played = self
                            .state
                            .player_state
                            .id()
                            .and_then(|id| self.state.library.song(id).map(|s| s.path.clone()))
                            .is_some_and(|path| self.player.play(&path, false).is_ok());
                        if !played {
                            self.player.stop();
                            self.play_failed_pending = true;
                        }
                    } else {
                        self.player.resume();
                    }
                }
                Effect::SetVolume(v) => self.player.set_volume(v),
            }
        }
    }

    fn progress_target(&self, fraction: f32) -> Duration {
        let duration = self
            .state
            .player_state
            .id()
            .and_then(|id| self.state.library.song(id))
            .map(|song| song.duration)
            .unwrap_or_default();
        duration.mul_f32(fraction.clamp(0.0, 1.0))
    }

    fn begin_progress_drag(&mut self) {
        if self.progress_dragging {
            return;
        }
        self.progress_dragging = true;
        self.progress_was_playing = self.state.player_state.is_playing();
        if self.progress_was_playing {
            self.player.pause();
        }
    }

    fn seek_to(&mut self, target: Duration) {
        if self.state.player_state.is_paused() && self.player.is_finished() {
            let path = self
                .state
                .player_state
                .id()
                .and_then(|id| self.state.library.song(id).map(|song| song.path.clone()));
            if let Some(path) = path
                && self.player.play(&path, true).is_ok()
            {
                self.player.seek(target);
            }
        } else {
            self.player.seek(target);
        }
    }

    fn build_frame(&mut self, mut ui: Ui<'_, Context>) {
        self.poll_library();
        self.restore_session();
        self.poll_fs_events();
        self.poll_lyrics();
        self.ensure_lyrics();

        if self.play_failed_pending && self.player.is_finished() {
            let fx = self.state.on_stalled();
            if fx.is_none() {
                self.play_failed_pending = false;
            }
            self.apply(fx);
        } else if self.state.player_state.is_playing() && self.player.is_finished() {
            let fx = self.state.on_track_finished();
            self.apply(fx);
        }

        self.cover.drain();
        let want_slide =
            self.state.player_state.is_playing() || self.state.player_state.is_paused();
        let slide = ui
            .animate(
                if want_slide { 1.0 } else { 0.0 },
                Tween::new(0.15, Easing::EASE_IN_OUT),
            )
            .initial(0.0)
            .value();
        // the lyrics panel is only shown while the player bar is shown
        let lyrics_slide = ui
            .animate(
                if self.lyrics_open && want_slide {
                    1.0
                } else {
                    0.0
                },
                Tween::new(0.2, Easing::EASE_IN_OUT),
            )
            .initial(0.0)
            .value();
        let theme = {
            let accents = self.cover.accents();
            self.animations.update(&mut ui, &self.state, accents)
        };

        let mut root = ui.layout(flex::column().align(Align::Stretch).gap(0.0));
        root.context_mut().theme = theme;

        // one position fetch per frame, reused for the player bar, the
        // lyrics view and its wake schedule; the device is only polled
        // while something is loaded
        let position = if slide > 0.0 {
            self.player.position()
        } else {
            Duration::ZERO
        };
        // while playing, wake ~1/sec for progress + track-end detection
        // (blit timer deadlines feed the event loop's wake schedule);
        // with synced lyrics open also arm a one-shot at the next timed
        // line so it advances on time without polling at 10 Hz
        if self.state.player_state.is_playing() || self.play_failed_pending {
            root.interval(Duration::from_secs(1));
        }
        if self.lyrics_open
            && self.state.player_state.is_playing()
            && let Some(id) = self.state.player_state.id()
            && let Some(Some(lyrics)) = self.lyrics_cache.get(&id)
            && lyrics.synced
            && let Some(delay) = crate::domain::lyrics::next_line_delay(&lyrics.lines, position)
        {
            root.timer(delay).reset();
        }

        let screen_w = root.screen().size().width;
        let screen_h = root.screen().size().height;
        // the lyrics panel is bottom-anchored; the player sits 16 units
        // above it and rides up as the panel is revealed
        let lyrics_h = LYRICS_HEIGHT * lyrics_slide;
        let player_lift = lyrics_h + 16.0 * lyrics_slide;
        let player_top = screen_h - 16.0 - player_lift - BAR_HEIGHT * slide;
        let list_bottom = screen_h - (BAR_HEIGHT + 16.0) * slide - player_lift;
        let fade_geom = (slide > 0.001).then_some((list_bottom, list_bottom - 16.0, player_top));

        // diagonal backdrop: the playing cover's darkened accent at the
        // bottom-left fading to black at the top-right (315 degrees points
        // that way; stop 0 sits at the opposite end)
        let stops = [
            GradientStop::new(0.0, theme.backdrop),
            GradientStop::new(1.0, Color::BLACK),
        ];
        root.insert(Rectangle::new().background(LinearGradient::new(&stops).angle(315.0)));

        // capture the backdrop strip before the list paints over it,
        // for the shader fade at the list's bottom edge (see ui/fade.rs)
        if let Some((_, strip_top, player_top)) = fade_geom {
            let capture = root.child().place(
                blit::Id::ROOT,
                absolute::place()
                    .target_anchor(Anchor::TopLeft)
                    .child_anchor(Anchor::TopLeft)
                    .x(16.0)
                    .y(strip_top)
                    .width((screen_w - 32.0).max(0.0))
                    .height((player_top - strip_top).max(0.0)),
            );
            capture
                .layout(flex::column())
                .insert(crate::ui::fade::BackdropCapture);
        }

        if let Some(key) = root.interact(interact::keyboard(handle_key)) {
            self.apply_key(&mut root, key);
        }

        let mut search_focused = false;
        let mut tab_clicked: Option<Section> = None;
        {
            // the row sizes to its tallest child
            // (the 32px search bar) plus padding, and Align::Center
            // centers tabs and search bar vertically within that
            let mut header = root
                .child()
                .layout(flex::row().align(Align::Center).gap(16.0))
                .pad(Sides::all(16.0));

            for (label, section) in [
                ("Library", Section::Library),
                ("Queue", Section::Queue),
                ("Search", Section::Search),
            ] {
                if text_button(header.child().ui(), label, self.state.section == section) {
                    tab_clicked = Some(section);
                }
            }

            if matches!(self.state.section, Section::Search) {
                search_focused =
                    self.build_search_bar(header.child().item(flex::item().grow()).ui());
            } else {
                header.child().item(flex::item().grow()).insert(());
            }
        }

        if let Some(section) = tab_clicked {
            self.show_section(section);
        }

        let library_len = self.state.library.len();
        let index_basis = library_len.max(self.state.queue.len());
        let index_w = match self.index_width_cache {
            Some((len, w)) if len == index_basis => w,
            _ => {
                let w = widest_number_width(root.context_mut(), index_basis);
                self.index_width_cache = Some((index_basis, w));
                w
            }
        };
        build_header(
            root.child().ui(),
            index_w,
            self.state.list_len() > 0,
            self.state.list_len(),
            self.state.count_label(),
        );

        let mut outcome = crate::ui::song_list::ListOutcome::default();
        {
            // bottom padding clears the floating player in
            // proportion to its slide-in: at full slide the list's
            // bottom edge touches the player's top edge (player
            // height + its 16px bottom margin); the 16px of space
            // after the last row lives inside the scroll content
            // (trailing spacer in build_song_list) so the bottom
            // row can rest above the fade strip; while the player
            // is hidden (slide == 0) there is no padding at all
            let mut panel = root
                .child()
                .item(flex::item().grow())
                .layout(flex::column().align(Align::Stretch))
                .pad(Sides {
                    top: 0.0,
                    right: 16.0,
                    bottom: (BAR_HEIGHT + 16.0) * slide + player_lift,
                    left: 16.0,
                });

            if self.library_rx.is_some() {
                let mut loading = panel.child().item(flex::item().grow()).layout(
                    flex::column()
                        .align(Align::Center)
                        .justify(blit_widget::layout::Justify::Center),
                );
                loading.child().insert(
                    Text::new("Loading library…")
                        .style(TextStyle::new().size(15.0).color(theme.fg))
                        .options(TextOptions::new().max_lines(1)),
                );
            } else {
                outcome = build_song_list(
                    panel.child().item(flex::item().grow()).ui(),
                    &self.state,
                    &mut self.scrolls[section_index(self.state.section)],
                    &mut self.viewport_rows,
                    &mut self.last_viewport_height,
                    &mut self.cover,
                    &mut self.scroll_request,
                    index_w,
                    self.selection_border_visible,
                    search_focused,
                    slide > 0.001,
                );
            }
        }

        if let Some(opened) = outcome.opened {
            self.menu = Some(opened);
        }

        if let Some(index) = outcome.clicked {
            self.selection_border_visible = false;
            let now = Instant::now();
            let clicked_song = self.state.song_at(index).map(|(id, _)| id);
            let double_click = matches!(
                self.last_click,
                Some((section, id, t))
                    if section == self.state.section
                        && Some(id) == clicked_song
                        && now.duration_since(t) <= Duration::from_millis(500)
            );
            self.last_click = match (double_click, clicked_song) {
                (true, _) => None,
                (false, Some(id)) => Some((self.state.section, id, now)),
                (false, None) => None,
            };
            *self.state.entry_mut() = index;
            if double_click {
                let fx = self.state.play_selected();
                self.apply(fx);
            }
        }

        // fade the list's bottom edge into the captured backdrop while
        // the player is shown (custom shader paint, see ui/fade.rs):
        // alpha ramps over the strip's top 16 units down to the
        // player's top edge, so rows dissolve instead of clipping
        if let Some((content_bottom, strip_top, player_top)) = fade_geom {
            let mut fade = root.child().place(
                blit::Id::ROOT,
                absolute::place()
                    .target_anchor(Anchor::TopLeft)
                    .child_anchor(Anchor::TopLeft)
                    .x(16.0)
                    .y(strip_top)
                    .width((screen_w - 32.0).max(0.0))
                    .height((player_top - strip_top).max(0.0)),
            );
            fade.parent(blit::Id::ROOT).z_index(1);
            fade.layout(flex::column())
                .insert(crate::ui::fade::ListFade {
                    content_bottom,
                    fade_top: strip_top,
                });
        }

        if lyrics_slide > 0.001 {
            let current = self.state.player_state.id();
            let lyrics = current
                .and_then(|id| self.lyrics_cache.get(&id))
                .and_then(|entry| entry.clone());
            let loading = current.is_some_and(|id| {
                self.lyrics_pending
                    .as_ref()
                    .is_some_and(|(pending, _)| *pending == id)
            });
            let mut lyrics_box = root.child().place(
                blit::Id::ROOT,
                absolute::place()
                    .target_anchor(Anchor::BottomLeft)
                    .child_anchor(Anchor::BottomLeft)
                    .x(16.0)
                    .y(-16.0)
                    .width((screen_w - 32.0).max(0.0))
                    .height(lyrics_h),
            );
            lyrics_box.z_index(1);
            let lyrics_action = crate::ui::lyrics::build_lyrics(
                lyrics_box,
                &self.state,
                &mut self.lyrics_view,
                lyrics.as_deref(),
                current,
                loading,
                position,
            );
            if let Some(crate::ui::lyrics::LyricsAction::Seek(time)) = lyrics_action {
                // clicking a lyric line resumes a paused song from the
                // clicked time; at the end of the queue the sink is empty,
                // so Resume restarts the track first and then we seek
                if self.state.player_state.is_paused()
                    && let Some(fx) = self.state.toggle_pause()
                {
                    self.apply(Some(fx));
                }
                self.player.seek(time);
                root.request_frame();
            }
        }

        // the player floats absolutely over the page (16px margins
        // left/right/bottom), lifted above the lyrics panel; its height
        // still animates with slide, bottom-anchored
        let mut player_box = root.child().place(
            blit::Id::ROOT,
            absolute::place()
                .target_anchor(Anchor::BottomLeft)
                .child_anchor(Anchor::BottomLeft)
                .x(16.0)
                .y(-16.0 - player_lift)
                .width((screen_w - 32.0).max(0.0))
                .height(BAR_HEIGHT * slide),
        );
        player_box.z_index(1);
        let player_action = build_player(
            player_box,
            &self.state,
            &mut self.cover,
            slide,
            position,
            self.lyrics_open,
            self.progress_scrub,
        );

        let mut progress_held = false;
        if let Some(action) = player_action {
            let fx = match action {
                PlayerAction::ToggleLyrics => {
                    self.lyrics_open = !self.lyrics_open;
                    None
                }
                PlayerAction::SetVolume(fraction) => Some(self.state.set_volume(fraction)),
                PlayerAction::SetProgress { fraction, held } => {
                    progress_held = held;
                    let fraction = fraction.clamp(0.0, 1.0);
                    if held {
                        self.begin_progress_drag();
                        self.progress_scrub = Some(fraction);
                    } else if self.progress_dragging {
                        self.progress_scrub = Some(fraction);
                    } else {
                        let target = self.progress_target(fraction);
                        self.seek_to(target);
                    }
                    None
                }
                PlayerAction::ToggleMute => Some(self.state.toggle_mute()),
                PlayerAction::SeekBackward => self.state.seek_backward(position),
                PlayerAction::TogglePause => self.state.toggle_pause(),
                PlayerAction::PlayNext => self.state.play_next(),
            };
            self.apply(fx);
        }
        if self.progress_dragging && !progress_held {
            self.progress_dragging = false;
            if let Some(fraction) = self.progress_scrub.take() {
                let target = self.progress_target(fraction);
                self.seek_to(target);
            }
            if self.progress_was_playing && self.state.player_state.is_playing() {
                self.player.resume();
            }
        }

        // row context menu (right-click), rendered over the list and
        // player bar; a menu whose song left its row (library changed
        // underneath) is dropped instead of acting on the wrong song
        if self
            .menu
            .is_some_and(|m| self.state.song_at(m.index).map(|(id, _)| id) != Some(m.id))
        {
            self.menu = None;
        }
        if let Some(menu) = self.menu {
            match crate::ui::song_list::build_context_menu(
                root.child().ui(),
                self.state.section,
                self.state.queue.len(),
                fade_geom.map(|(_, _, player_top)| player_top),
                &menu,
            ) {
                crate::ui::song_list::MenuOutcome::Close => self.menu = None,
                crate::ui::song_list::MenuOutcome::Action(action) => {
                    self.menu = None;
                    self.apply_menu_action(action, &menu);
                }
                crate::ui::song_list::MenuOutcome::Keep => {}
            }
        }

        // FPS badge, placed last and raised so it paints above everything;
        // the profiler (incl. GPU timestamp queries) only runs when
        // RUST_MUSIC_PROFILE is set
        root.context_mut()
            .profiler
            .set_enabled(self.profile_enabled);

        if self.profile_enabled {
            let fps = root.context().profiler.fps();

            let mut badge = root.child().place(
                blit::Id::ROOT,
                absolute::place()
                    .target_anchor(Anchor::TopRight)
                    .child_anchor(Anchor::TopRight)
                    .x(-12.0)
                    .y(12.0),
            );
            badge.z_index(2);

            let mut badge = badge
                .layout(flex::row().align(Align::Center))
                .pad(Sides::xy(10.0, 6.0));

            badge.insert(
                Rectangle::new()
                    .background(Fill::Solid(Color::BLACK))
                    .radius(BorderRadius::all(6.0)),
            );

            let label_scratch;
            let label: &str = if let Some(fps) = fps {
                label_scratch = badge.scratch().fmt(format_args!("{fps:.0} FPS"));
                &label_scratch
            } else {
                "-- FPS"
            };

            badge.child().insert(
                Text::new(label)
                    .style(TextStyle::new().size(13.0).weight(600).color(Color::WHITE))
                    .options(TextOptions::new().max_lines(1)),
            );
        }

        if self.play_failed_pending {
            root.request_frame();
        }
        self.persist_session();
    }

    // the search-bar shell: height-constrained pill with a
    // theme.fg background at 8% alpha; callers fill it (the text
    // input in build_search_bar)
    fn search_bar_shell(
        mut ui: Ui<'_, Context>,
        focused: bool,
    ) -> blit::Container<'_, Context, flex::Layout<f32>> {
        let theme = ui.context().theme;

        ui.constrain(Constraints {
            min: Size::new(0.0, 32.0),
            max: Size::new(f32::INFINITY, 32.0),
        });
        let mut bar = ui
            .layout(flex::row().align(Align::Center))
            .pad(Sides::x(16.0));

        let mut rect = Rectangle::new()
            .background(Fill::Solid(theme.fg.with_alpha(0.16)))
            .radius(BorderRadius::all(16.0));
        if focused {
            rect = rect.border(Border::new(1.0, theme.fg));
        }
        bar.insert(rect);
        bar
    }

    // the single search bar: pill shell + one TextInput. The
    // TextInput owns the keyboard while it is
    // focused (its keymap claims every key, Esc/Enter blur it);
    // entering Search or clicking the bar focuses it. While
    // search_echo_skip counts down the input stays unfocused while
    // the echoed initiating keystroke (the '/' that opened Search)
    // passes; focus is applied on the frame the countdown finishes.
    // Returns whether the input is focused
    // (for selection suppression in the list below).
    fn build_search_bar(&mut self, mut ui: Ui<'_, Context>) -> bool {
        let press = ui.interact(interact::press());
        let theme = ui.context().theme;
        let focused = self.search_focused || press.clicked || self.search_echo_skip > 0;
        let mut field = Self::search_bar_shell(ui, focused);

        let mut text_ui = field.child().item(flex::item().grow()).ui();

        let echoing = self.search_echo_skip > 0;
        if echoing {
            self.search_echo_skip -= 1;
        }
        let force_focus = press.clicked || (echoing && self.search_echo_skip == 0);
        if force_focus && !text_ui.interact(interact::focus()) {
            // focus the exact node the text input is built on: keyboard
            // routing only reaches handlers on the focused node or ancestors
            text_ui.focus();
            text_ui.request_frame();
        }

        let response = TextInput::new(&mut self.search_input)
            .keymap(search_keymap)
            .style(TextStyle::new().size(16.0).color(theme.fg))
            .placeholder("Search your library")
            .placeholder_color(theme.fg.with_alpha(0.48))
            .selection_background(theme.row_bg.with_alpha(1.))
            .cursor_background(theme.fg)
            .build(text_ui);

        if response.submitted {
            // Enter in the search field: blur (drive only blurs on
            // Edit::Blur) and show the selection border, like a
            // movement key would
            field.clear_focus();
            self.selection_border_visible = true;
        }

        if echoing {
            // unfocused drive cannot change the text; keep frames
            // coming until the countdown finishes and focus lands
            self.search_focused = force_focus;
            field.request_frame();
            return self.search_focused;
        }

        self.search_focused = response.focused || press.clicked;

        if response.changed {
            self.state.compute_search(self.search_input.value());
            self.scrolls[section_index(Section::Search)].jump_to(0, 0.0);
        }

        self.search_focused
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if !self.session_ready {
            return;
        }
        let snapshot = Session::capture(&self.state, self.player.position());
        if self.last_session.as_ref() != Some(&snapshot) {
            snapshot.save(&self.settings.session_path);
        }
    }
}

impl Application for App {
    type Input = ();
    type Graphics = wgpu::Backend;
    type Context = Context;

    fn input(&mut self, _: Self::Input) {}

    fn build(&mut self, ui: Ui<'_, Self::Context>) {
        // hotpatch point: each frame detours through the latest build_frame
        // code when running under dx serve --hotpatch (see README).
        // subsecond::call may retry the closure after a stale-code panic, so
        // the Ui handle is taken out of an Option; a retry just drops the frame.
        let mut ui = Some(ui);
        subsecond::call(|| {
            if let Some(ui) = ui.take() {
                self.build_frame(ui);
            }
        });
    }
}
