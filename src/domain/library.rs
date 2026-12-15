use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

use rodio::Source;

use crate::domain::{
    models::{Album, AlbumId, Library, Song, SongId},
    settings::Settings,
};

const MAGIC: &[u8; 4] = b"RMB6";

#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
struct CacheAlbum {
    title: String,
    artist: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
struct CacheSong {
    /// stable slot id; gaps (removed songs) are simply absent
    id: u32,
    title: String,
    artist: String,
    duration_millis: u64,
    album: u32,
    path: Vec<u8>,
    mtime_secs: u64,
    mtime_nanos: u32,
    size: u64,
    ctime_secs: u64,
    ctime_nanos: u32,
    has_cover: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CacheFile {
    fingerprint: u64,
    albums: Vec<CacheAlbum>,
    songs: Vec<CacheSong>,
}

#[derive(Clone)]
struct FileEntry {
    path: PathBuf,
    mtime_secs: u64,
    mtime_nanos: u32,
    ctime_secs: u64,
    ctime_nanos: u32,
    size: u64,
}

fn album_index_ok(album: u32, len: usize) -> bool {
    (album as usize) < len
}

// inode change time: unlike mtime it cannot be reset by cp -p/rsync -t,
// so timestamp-preserving rewrites are still detected as changed
#[cfg(unix)]
fn ctime_of(meta: &std::fs::Metadata) -> (u64, u32) {
    use std::os::unix::fs::MetadataExt;
    (meta.ctime().max(0) as u64, meta.ctime_nsec() as u32)
}
#[cfg(not(unix))]
fn ctime_of(_meta: &std::fs::Metadata) -> (u64, u32) {
    (0, 0)
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}
#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}
#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
}
#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

impl FileEntry {
    fn matches(&self, s: &CacheSong) -> bool {
        s.mtime_secs == self.mtime_secs
            && s.mtime_nanos == self.mtime_nanos
            && s.ctime_secs == self.ctime_secs
            && s.ctime_nanos == self.ctime_nanos
            && s.size == self.size
    }
}

/// a freshly parsed file, before album interning
struct Parsed {
    /// stable id to place this song at (`None` = allocate a fresh one
    /// above every explicit id)
    id: Option<SongId>,
    title: String,
    artist: String,
    duration: Duration,
    album_title: String,
    album_artist: Option<String>,
    has_cover: bool,
    path: PathBuf,
}

fn parse_file(entry: &FileEntry) -> Option<Parsed> {
    use std::io::{Seek, SeekFrom};
    // one open for both tag reading and audio decoding
    let ext = entry
        .path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let mut file = std::fs::File::open(&entry.path).ok()?;
    let tag = multitag::Tag::read_from(&ext, &mut file).ok()?;
    let title = tag.title().map(|t| t.to_string()).unwrap_or_else(|| {
        entry
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Unknown Title".to_string())
    });
    let artist = tag.artist().unwrap_or_else(|| "Unknown Artist".to_string());
    let (album_title, album_artist, has_cover) = match tag.get_album_info() {
        Some(album) => (
            album.title.unwrap_or_else(|| "Unknown Album".to_string()),
            album.artist,
            album.cover.is_some(),
        ),
        None => ("Unknown Album".to_string(), None, false),
    };
    file.seek(SeekFrom::Start(0)).ok()?;
    let decoded = rodio::Decoder::try_from(file).ok()?;
    let duration = decoded.total_duration().unwrap_or_default();
    Some(Parsed {
        id: None,
        title,
        artist,
        duration,
        album_title,
        album_artist,
        has_cover,
        path: entry.path.clone(),
    })
}

fn entry_for_path(path: PathBuf) -> Option<FileEntry> {
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let (secs, nanos) = match meta.modified() {
        Ok(t) => t
            .duration_since(UNIX_EPOCH)
            .map(|d| (d.as_secs(), d.subsec_nanos()))
            .unwrap_or((0, 0)),
        Err(_) => (0, 0),
    };
    let (ctime_secs, ctime_nanos) = ctime_of(&meta);
    Some(FileEntry {
        path,
        mtime_secs: secs,
        mtime_nanos: nanos,
        ctime_secs,
        ctime_nanos,
        size: meta.len(),
    })
}

// recursive walk; hidden directories are excluded and unreadable
// entries are skipped
fn is_hidden_name(name: &std::ffi::OsStr) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_bytes().first() == Some(&b'.')
    }
    #[cfg(not(unix))]
    {
        name.to_str().is_some_and(|n| n.starts_with('.'))
    }
}

fn collect_entries(directories: &[PathBuf]) -> Vec<FileEntry> {
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = directories.to_vec();
    let mut seen_dirs: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    while let Some(dir) = stack.pop() {
        if let Ok(canon) = dir.canonicalize()
            && !seen_dirs.insert(canon)
        {
            continue;
        }
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            let path = entry.path();
            let is_dir = ft.is_dir()
                || (ft.is_symlink() && entry.metadata().map(|m| m.is_dir()).unwrap_or(false));
            if is_dir {
                let hidden = is_hidden_name(&entry.file_name())
                    || (ft.is_symlink()
                        && path
                            .canonicalize()
                            .ok()
                            .and_then(|p| p.file_name().map(is_hidden_name))
                            .unwrap_or(false));
                if !hidden {
                    stack.push(path);
                }
            } else if (ft.is_file() || ft.is_symlink())
                && let Some(entry) = entry_for_path(path)
            {
                out.push(entry);
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    // overlapping music directories (~/Music and ~/Music/Rock) would
    // otherwise collect and duplicate every file under the overlap
    out.dedup_by(|a, b| a.path == b.path);
    // symlinks can reach the same file by different paths: keep the
    // first (path-sorted) occurrence of each canonical file
    let mut seen_files: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    out.retain(|e| seen_files.insert(e.path.canonicalize().unwrap_or_else(|_| e.path.clone())));
    out
}

fn fingerprint(entries: &[FileEntry]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for e in entries {
        e.path.hash(&mut hasher);
        e.mtime_secs.hash(&mut hasher);
        e.mtime_nanos.hash(&mut hasher);
        e.ctime_secs.hash(&mut hasher);
        e.ctime_nanos.hash(&mut hasher);
        e.size.hash(&mut hasher);
    }
    hasher.finish()
}

fn load_cache(path: &Path) -> Option<CacheFile> {
    let bytes = std::fs::read(path).ok()?;
    let body = bytes.strip_prefix(MAGIC)?;
    postcard::from_bytes(body).ok()
}

fn store_cache(path: &Path, cache: &CacheFile) {
    let Ok(mut encoded) = postcard::to_allocvec(cache) else {
        return;
    };
    let mut bytes = MAGIC.to_vec();
    bytes.append(&mut encoded);
    // atomic replace via a create_new temp file
    let tmp = path.with_extension(format!("bin.tmp{}", std::process::id()));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    let write_tmp = |tmp: &Path| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(tmp)?;
        f.write_all(&bytes)
    };
    if write_tmp(&tmp).is_err() {
        let _ = std::fs::remove_file(&tmp);
        if write_tmp(&tmp).is_err() {
            return;
        }
    }
    let _ = std::fs::rename(&tmp, path);
}

/// interns an album key into the append-only album table, keeping
/// existing AlbumIds stable
fn intern_album(
    title: &str,
    artist: Option<&str>,
    albums: &mut Vec<Album>,
    index: &mut HashMap<(String, Option<String>), AlbumId>,
) -> AlbumId {
    let key = (title.to_owned(), artist.map(str::to_owned));
    *index.entry(key).or_insert_with(|| {
        let id = AlbumId::from_index(albums.len());
        albums.push(Album {
            title: title.to_owned(),
            artist: artist.map(str::to_owned),
        });
        id
    })
}

impl Parsed {
    fn into_song(self, album: AlbumId) -> Song {
        Song {
            title: self.title,
            artist: self.artist,
            duration: self.duration,
            album,
            path: self.path,
            has_cover: self.has_cover,
        }
    }
}
// intern albums (shared by all tracks of an album) into the existing
// album table (append-only, so AlbumIds stay stable) and place Songs
// at their stable ids (see ui/cover.rs). `None` ids allocate above
// every explicit id in the batch.
fn intern(parsed: Vec<Parsed>, mut albums: Vec<Album>) -> (Vec<Option<Song>>, Vec<Album>) {
    let mut index: HashMap<(String, Option<String>), AlbumId> = albums
        .iter()
        .enumerate()
        .map(|(i, a)| ((a.title.clone(), a.artist.clone()), AlbumId::from_index(i)))
        .collect();
    let mut next_alloc = parsed
        .iter()
        .filter_map(|p| p.id)
        .map(|id| id.0.saturating_add(1))
        .max()
        .unwrap_or(0);
    let mut slots: Vec<Option<Song>> = Vec::new();
    for p in parsed {
        let album_id = intern_album(
            &p.album_title,
            p.album_artist.as_deref(),
            &mut albums,
            &mut index,
        );
        let slot_id = match p.id {
            Some(id) => {
                next_alloc = next_alloc.max(id.0.saturating_add(1));
                id
            }
            None => {
                let id = SongId(next_alloc);
                next_alloc += 1;
                id
            }
        };
        if slots.len() <= slot_id.index() {
            slots.resize_with(slot_id.index() + 1, || None);
        }
        // a duplicate explicit id (corrupt cache): first writer wins
        if slots[slot_id.index()].is_none() {
            slots[slot_id.index()] = Some(p.into_song(album_id));
        }
    }
    (slots, albums)
}

impl From<CacheAlbum> for Album {
    fn from(a: CacheAlbum) -> Self {
        Album {
            title: a.title,
            artist: a.artist,
        }
    }
}

fn from_cache(cache: CacheFile) -> Arc<Library> {
    let albums: Vec<Album> = cache.albums.into_iter().map(Album::from).collect();
    let slot_count = cache
        .songs
        .iter()
        .map(|s| s.id)
        .max()
        .map(|m| m as usize + 1)
        .unwrap_or(0);
    let mut slots: Vec<Option<Song>> = vec![None; slot_count];
    for s in cache.songs {
        if !album_index_ok(s.album, albums.len()) {
            continue;
        }
        let slot = &mut slots[s.id as usize];
        // a duplicate id (corrupt cache): first writer wins
        if slot.is_none() {
            *slot = Some(Song {
                title: s.title,
                artist: s.artist,
                duration: Duration::from_millis(s.duration_millis),
                album: AlbumId(s.album),
                path: path_from_bytes(&s.path),
                has_cover: s.has_cover,
            });
        }
    }
    Arc::new(Library::from_slots(slots, albums))
}

impl CacheFile {
    fn from_library(library: &Library, fingerprint: u64, entries: &[FileEntry]) -> Self {
        let by_entry_path: HashMap<&Path, &FileEntry> =
            entries.iter().map(|e| (e.path.as_path(), e)).collect();
        CacheFile {
            fingerprint,
            albums: library
                .albums
                .iter()
                .map(|a| CacheAlbum {
                    title: a.title.clone(),
                    artist: a.artist.clone(),
                })
                .collect(),
            songs: library
                .songs
                .iter()
                .enumerate()
                .filter_map(|(i, slot)| {
                    let s = slot.as_ref()?;
                    let e = by_entry_path.get(s.path.as_path()).copied();
                    Some(CacheSong {
                        id: i as u32,
                        title: s.title.clone(),
                        artist: s.artist.clone(),
                        duration_millis: s.duration.as_millis() as u64,
                        album: s.album.0,
                        path: path_bytes(&s.path),
                        mtime_secs: e.map(|e| e.mtime_secs).unwrap_or(0),
                        mtime_nanos: e.map(|e| e.mtime_nanos).unwrap_or(0),
                        ctime_secs: e.map(|e| e.ctime_secs).unwrap_or(0),
                        ctime_nanos: e.map(|e| e.ctime_nanos).unwrap_or(0),
                        size: e.map(|e| e.size).unwrap_or(0),
                        has_cover: s.has_cover,
                    })
                })
                .collect(),
        }
    }
}
/// scan the music directories, reusing cache entries whose file is
/// unchanged (path + mtime + ctime + size) and parsing only new/changed files,
/// in parallel across scoped worker threads
pub fn get_library(settings: &Settings) -> Arc<Library> {
    let entries = collect_entries(&settings.music_directories);
    let fp = fingerprint(&entries);
    let cached = load_cache(&settings.cache_path);

    if cached.as_ref().is_some_and(|c| {
        c.fingerprint == fp
            && c.songs
                .iter()
                .all(|s| album_index_ok(s.album, c.albums.len()))
    }) {
        return from_cache(cached.unwrap());
    }

    // keys borrow the cache
    let by_path: HashMap<&[u8], &CacheSong> = cached
        .as_ref()
        .map(|c| c.songs.iter().map(|s| (s.path.as_slice(), s)).collect())
        .unwrap_or_default();
    let cached_albums: &[CacheAlbum] = cached.as_ref().map(|c| c.albums.as_slice()).unwrap_or(&[]);

    let mut missing: Vec<FileEntry> = Vec::new();
    let mut reused: Vec<Parsed> = Vec::new();
    for entry in &entries {
        let key = path_bytes(&entry.path);
        match by_path.get(key.as_slice()) {
            Some(s) if entry.matches(s) && album_index_ok(s.album, cached_albums.len()) => {
                let album = &cached_albums[s.album as usize];
                reused.push(Parsed {
                    id: Some(SongId(s.id)),
                    title: s.title.clone(),
                    artist: s.artist.clone(),
                    duration: Duration::from_millis(s.duration_millis),
                    album_title: album.title.clone(),
                    album_artist: album.artist.clone(),
                    has_cover: s.has_cover,
                    path: entry.path.clone(),
                });
            }
            _ => missing.push(entry.clone()),
        }
    }

    let mut fresh: Vec<Option<Parsed>> = Vec::new();
    fresh.resize_with(missing.len(), || None);
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    if missing.len() < 16 || workers == 1 {
        for (slot, entry) in fresh.iter_mut().zip(&missing) {
            *slot = parse_file(entry);
        }
    } else {
        let chunk = missing.len().div_ceil(workers);
        std::thread::scope(|scope| {
            for (entries_chunk, slots) in missing.chunks(chunk).zip(fresh.chunks_mut(chunk)) {
                scope.spawn(move || {
                    for (slot, entry) in slots.iter_mut().zip(entries_chunk) {
                        *slot = parse_file(entry);
                    }
                });
            }
        });
    }
    // stable ids for fresh parses: a changed file keeps its cached
    // id, a new file gets one above every id the cache ever held
    // (including ids of since-deleted songs, so ids are never reused)
    let mut next_id = cached
        .as_ref()
        .and_then(|c| c.songs.iter().map(|s| s.id).max())
        .map(|m| m.saturating_add(1))
        .unwrap_or(0);
    for p in fresh.iter_mut().flatten() {
        let key = path_bytes(&p.path);
        p.id = Some(match by_path.get(key.as_slice()) {
            Some(s) => SongId(s.id),
            None => {
                let id = SongId(next_id);
                next_id += 1;
                id
            }
        });
    }
    reused.extend(fresh.into_iter().flatten());

    // albums start from the cached table (append-only) so AlbumIds
    // survive rescans; new album keys append
    let albums_table: Vec<Album> = cached_albums
        .iter()
        .map(|a| Album {
            title: a.title.clone(),
            artist: a.artist.clone(),
        })
        .collect();
    let (slots, albums) = intern(reused, albums_table);
    let library = Arc::new(Library::from_slots(slots, albums));
    store_cache(
        &settings.cache_path,
        &CacheFile::from_library(&library, fp, &entries),
    );
    library
}

/// whether any directory component between a watched root and `path`
/// is hidden (mirrors the full scan, which skips hidden directories
/// but keeps hidden files directly under a root)
fn under_hidden_dir(roots: &[PathBuf], path: &Path) -> bool {
    for root in roots {
        if let Ok(rel) = path.strip_prefix(root) {
            let comps: Vec<_> = rel.components().collect();
            let dirs = comps.len().saturating_sub(1);
            if comps[..dirs].iter().any(|c| is_hidden_name(c.as_os_str())) {
                return true;
            }
        }
    }
    false
}

fn tombstone(id: SongId, slots: &mut [Option<Song>], by_path: &mut HashMap<PathBuf, SongId>) {
    if let Some(song) = slots[id.index()].take() {
        by_path.remove(&song.path);
    }
}

/// parse (or re-parse) one file into the slot table: an existing path
/// keeps its id, a new path appends a fresh slot. Unparseable files
/// are left alone — a file still being copied will be reported again
/// by a later event, and must not evict the previous good parse.
#[allow(clippy::too_many_arguments)]
fn upsert(
    entry: &FileEntry,
    parse: &dyn Fn(&FileEntry) -> Option<Parsed>,
    slots: &mut Vec<Option<Song>>,
    albums: &mut Vec<Album>,
    album_index: &mut HashMap<(String, Option<String>), AlbumId>,
    by_path: &mut HashMap<PathBuf, SongId>,
) -> bool {
    let Some(p) = parse(entry) else {
        return false;
    };
    let album = intern_album(
        &p.album_title,
        p.album_artist.as_deref(),
        albums,
        album_index,
    );
    let song = p.into_song(album);
    match by_path.get(&entry.path) {
        Some(&id) => {
            let slot = &mut slots[id.index()];
            if slot.as_ref() == Some(&song) {
                false
            } else {
                *slot = Some(song);
                true
            }
        }
        None => {
            slots.push(Some(song));
            by_path.insert(entry.path.clone(), SongId::from_index(slots.len() - 1));
            true
        }
    }
}

/// apply a batch of filesystem changes (files, directories, deletions)
/// to `library` incrementally: new files append fresh ids, changed
/// files keep theirs, removed files tombstone their slot. Returns
/// `None` when nothing actually changed. The on-disk cache is not
/// rewritten here; the next full scan reconciles from it.
pub fn apply_paths(
    library: &Arc<Library>,
    paths: &[PathBuf],
    roots: &[PathBuf],
) -> Option<Arc<Library>> {
    apply_paths_with(library, paths, roots, &parse_file)
}

fn apply_paths_with(
    library: &Arc<Library>,
    paths: &[PathBuf],
    roots: &[PathBuf],
    parse: &dyn Fn(&FileEntry) -> Option<Parsed>,
) -> Option<Arc<Library>> {
    let mut slots = library.songs.clone();
    let mut albums = library.albums.clone();
    let mut album_index: HashMap<(String, Option<String>), AlbumId> = albums
        .iter()
        .enumerate()
        .map(|(i, a)| ((a.title.clone(), a.artist.clone()), AlbumId::from_index(i)))
        .collect();
    let mut by_path: HashMap<PathBuf, SongId> = library.path_index().clone();
    let mut changed = false;
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for path in paths {
        if !seen.insert(path.clone()) || under_hidden_dir(roots, path) {
            continue;
        }
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_dir() => {
                // reconcile this subtree: entries present upsert,
                // songs under it that vanished tombstone
                let entries = collect_entries(std::slice::from_ref(path));
                let present: std::collections::HashSet<PathBuf> =
                    entries.iter().map(|e| e.path.clone()).collect();
                let doomed: Vec<SongId> = by_path
                    .iter()
                    .filter(|(p, _)| p.starts_with(path) && !present.contains(*p))
                    .map(|(_, id)| *id)
                    .collect();
                for id in doomed {
                    tombstone(id, &mut slots, &mut by_path);
                    changed = true;
                }
                for entry in &entries {
                    changed |= upsert(
                        entry,
                        parse,
                        &mut slots,
                        &mut albums,
                        &mut album_index,
                        &mut by_path,
                    );
                }
            }
            Ok(_) => {
                if let Some(entry) = entry_for_path(path.clone()) {
                    changed |= upsert(
                        &entry,
                        parse,
                        &mut slots,
                        &mut albums,
                        &mut album_index,
                        &mut by_path,
                    );
                }
            }
            Err(_) => {
                // gone: a single file, or a whole directory tree
                let doomed: Vec<SongId> = by_path
                    .iter()
                    .filter(|(p, _)| p.starts_with(path))
                    .map(|(_, id)| *id)
                    .collect();
                for id in doomed {
                    tombstone(id, &mut slots, &mut by_path);
                    changed = true;
                }
            }
        }
    }
    changed.then(|| Arc::new(Library::from_slots(slots, albums)))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interns_albums_and_remembers_cover_sources() {
        let mk = |title: &str| Parsed {
            id: None,
            title: title.into(),
            artist: "A".into(),
            duration: Duration::from_secs(1),
            album_title: "Alb".into(),
            album_artist: None,
            has_cover: true,
            path: PathBuf::from("/x"),
        };
        let (slots, albums) = intern(vec![mk("one"), mk("two"), mk("three")], Vec::new());
        assert_eq!(albums.len(), 1);
        let songs: Vec<Song> = slots.into_iter().flatten().collect();
        assert_eq!(songs[0].album, songs[2].album);
        assert!(songs.iter().all(|s| s.has_cover));
        let album_id = songs[0].album;
        let library = Library::new(songs, albums);
        // on-demand extraction: library keeps a source path
        assert_eq!(library.cover_source(album_id), Some(Path::new("/x")));
    }

    #[test]
    fn walk_is_recursive_skips_hidden_dirs_and_survives_unparseable_files() {
        let root = std::env::temp_dir().join(format!("rmb-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(root.join("a.txt"), b"not audio").unwrap();
        std::fs::write(root.join("sub/b.txt"), b"also not audio").unwrap();
        std::fs::write(root.join(".hidden/c.txt"), b"ignored").unwrap();
        let entries = collect_entries(&[root.clone(), root.join("sub")]);
        assert_eq!(entries.len(), 2);
        let cache_path =
            std::env::temp_dir().join(format!("rmb-test-cache-{}.bin", std::process::id()));
        let _ = std::fs::remove_file(&cache_path);
        let settings = Settings {
            music_directories: vec![root.clone()],
            cache_path: cache_path.clone(),
            lyrics_cache_path: cache_path
                .with_file_name(format!("rmb-test-lyrics-{}.bin", std::process::id())),
            session_path: cache_path
                .with_file_name(format!("rmb-test-session-{}.bin", std::process::id())),
        };
        let library = get_library(&settings);
        assert!(library.is_empty());
        assert!(cache_path.exists());
        // second call takes the cache fast path (fingerprint unchanged;
        // the cache file sits outside the scanned root)
        assert!(get_library(&settings).is_empty());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_file(&cache_path);
    }

    fn stub_parse(entry: &FileEntry) -> Option<Parsed> {
        let stem = entry.path.file_stem()?.to_string_lossy().into_owned();
        Some(Parsed {
            id: None,
            title: stem,
            artist: "A".into(),
            duration: Duration::from_secs(1),
            album_title: "Alb".into(),
            album_artist: None,
            has_cover: false,
            path: entry.path.clone(),
        })
    }

    fn stub_song(title: &str, path: PathBuf) -> Song {
        Song {
            title: title.into(),
            artist: "A".into(),
            duration: Duration::from_secs(1),
            album: AlbumId(0),
            path,
            has_cover: false,
        }
    }

    #[test]
    fn incremental_add_keeps_existing_ids_and_reapply_is_noop() {
        let root = std::env::temp_dir().join(format!("rmb-inc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for name in ["a.mp3", "b.mp3", "c.mp3"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        let library = Arc::new(Library::new(
            vec![
                stub_song("a", root.join("a.mp3")),
                stub_song("b", root.join("b.mp3")),
            ],
            vec![Album {
                title: "Alb".into(),
                artist: None,
            }],
        ));
        let roots = vec![root.clone()];

        // add c: fresh id appended, existing ids untouched
        let updated =
            apply_paths_with(&library, &[root.join("c.mp3")], &roots, &stub_parse).unwrap();
        assert_eq!(updated.len(), 3);
        assert_eq!(updated.song(SongId(0)).unwrap().title, "a");
        assert_eq!(updated.song(SongId(1)).unwrap().title, "b");
        assert_eq!(updated.song(SongId(2)).unwrap().title, "c");
        assert_eq!(
            updated.path_index().get(&root.join("c.mp3")),
            Some(&SongId(2))
        );
        assert_eq!(updated.all_ids(), &[SongId(0), SongId(1), SongId(2)]);

        // re-applying the identical batch changes nothing
        assert!(apply_paths_with(&updated, &[root.join("c.mp3")], &roots, &stub_parse).is_none());

        // a changed file keeps its id and gets the new metadata
        let stale = Arc::new(Library::new(
            vec![stub_song("old title", root.join("a.mp3"))],
            vec![Album {
                title: "Alb".into(),
                artist: None,
            }],
        ));
        let changed = apply_paths_with(&stale, &[root.join("a.mp3")], &roots, &stub_parse).unwrap();
        assert_eq!(changed.song(SongId(0)).unwrap().title, "a");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn incremental_remove_tombstones_and_hidden_dirs_are_ignored() {
        let root = std::env::temp_dir().join(format!("rmb-inc-rm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(root.join("sub/b.mp3"), b"x").unwrap();
        std::fs::write(root.join(".hidden/h.mp3"), b"x").unwrap();
        let library = Arc::new(Library::new(
            vec![stub_song("b", root.join("sub/b.mp3"))],
            vec![Album {
                title: "Alb".into(),
                artist: None,
            }],
        ));
        let roots = vec![root.clone()];

        // hidden-directory files never enter the library
        assert!(
            apply_paths_with(&library, &[root.join(".hidden/h.mp3")], &roots, &stub_parse)
                .is_none()
        );

        // deleting the file tombstones its slot; the id is not reused
        std::fs::remove_file(root.join("sub/b.mp3")).unwrap();
        let updated =
            apply_paths_with(&library, &[root.join("sub/b.mp3")], &roots, &stub_parse).unwrap();
        assert!(updated.is_empty());
        assert!(updated.song(SongId(0)).is_none());
        // the tombstone slot remains, so the next id stays 1
        assert_eq!(updated.songs.len(), 1);

        // deleting a whole directory tombstones everything under it
        std::fs::write(root.join("sub/b.mp3"), b"x").unwrap();
        let with_b =
            apply_paths_with(&updated, &[root.join("sub/b.mp3")], &roots, &stub_parse).unwrap();
        assert_eq!(with_b.song(SongId(1)).unwrap().title, "b");
        std::fs::remove_dir_all(root.join("sub")).unwrap();
        let pruned = apply_paths_with(&with_b, &[root.join("sub")], &roots, &stub_parse).unwrap();
        assert!(pruned.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }
    #[test]
    fn cache_roundtrip_preserves_albums() {
        let cache = CacheFile {
            fingerprint: 7,
            albums: vec![CacheAlbum {
                title: "Alb".into(),
                artist: Some("A".into()),
            }],
            songs: vec![CacheSong {
                id: 0,
                title: "one".into(),
                artist: "A".into(),
                duration_millis: 42_500,
                album: 0,
                path: b"/x/\xffone.flac".to_vec(),
                mtime_secs: 1,
                mtime_nanos: 2,
                size: 3,
                ctime_secs: 4,
                ctime_nanos: 5,
                has_cover: true,
            }],
        };
        let library = from_cache(cache);
        assert_eq!(library.len(), 1);
        assert_eq!(library.albums[0].title, "Alb");
        assert_eq!(
            library.song(SongId(0)).unwrap().duration,
            Duration::from_millis(42_500)
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            assert_eq!(
                library.song(SongId(0)).unwrap().path.as_os_str().as_bytes(),
                b"/x/\xffone.flac".as_slice()
            );
        }
    }
}
