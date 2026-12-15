use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

/// stable identity of a song within a session: an index into
/// Library's slot table that is never reused, even after the song is
/// removed (its slot becomes a tombstone). New songs always get
/// fresh ids, so queued/playing/search references stay valid across
/// incremental library updates.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SongId(pub u32);
impl SongId {
    pub fn from_index(i: usize) -> Self {
        Self(i as u32)
    }
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct AlbumId(pub u32);
impl AlbumId {
    pub fn from_index(i: usize) -> Self {
        Self(i as u32)
    }
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, PartialEq)]
pub struct Song {
    pub title: String,
    pub artist: String,
    pub duration: Duration,
    pub album: AlbumId,
    pub path: PathBuf,
    /// this file carries embedded art (see ui/cover.rs)
    pub has_cover: bool,
}

#[derive(Clone, PartialEq)]
pub struct Album {
    pub title: String,
    pub artist: Option<String>,
}

/// a pre-encoded search haystack: ASCII stays bytes (nucleo's fast
/// path), anything else is kept as chars; built once at load
enum HaystackInner {
    Ascii(Box<[u8]>),
    Unicode(Box<[char]>),
}
pub struct Haystack(HaystackInner);
impl Haystack {
    fn new(text: &str) -> Self {
        if text.is_ascii() {
            Haystack(HaystackInner::Ascii(text.as_bytes().into()))
        } else {
            Haystack(HaystackInner::Unicode(
                text.chars().collect::<Vec<_>>().into_boxed_slice(),
            ))
        }
    }
    pub fn as_utf32(&self) -> nucleo_matcher::Utf32Str<'_> {
        match &self.0 {
            HaystackInner::Ascii(b) => nucleo_matcher::Utf32Str::Ascii(b),
            HaystackInner::Unicode(c) => nucleo_matcher::Utf32Str::Unicode(c),
        }
    }
}

/// everything derived from a scan, shared immutably (Arc) between the
/// session, search and cover workers. Songs live in a slot table
/// indexed by stable SongId (`None` = removed song, never reused);
/// `all_ids` is the sorted-by-title view over the live slots.
pub struct Library {
    pub songs: Vec<Option<Song>>,
    pub albums: Vec<Album>,
    haystacks: Vec<Option<Haystack>>,
    all_ids: Vec<SongId>,
    active: usize,
    by_path: HashMap<PathBuf, SongId>,
    /// per album: path of a song file that carries embedded art, if any
    cover_sources: Vec<Option<PathBuf>>,
}

impl Library {
    /// dense construction: ids are assigned by position, in the given
    /// order (storage order is NOT sorted; `all_ids` carries the sort)
    pub fn new(songs: Vec<Song>, albums: Vec<Album>) -> Self {
        Self::from_slots(songs.into_iter().map(Some).collect(), albums)
    }

    /// build from a slot table (index = SongId; `None` = removed song).
    /// Album slots are append-only, so AlbumIds are stable too
    /// (orphaned albums are kept).
    pub fn from_slots(songs: Vec<Option<Song>>, albums: Vec<Album>) -> Self {
        let haystacks = songs
            .iter()
            .map(|slot| {
                slot.as_ref().map(|s| {
                    let album = &albums[s.album.index()];
                    Haystack::new(&format!("{} - {} - {}", s.title, s.artist, album.title))
                })
            })
            .collect::<Vec<_>>();
        // stable sort by lowercase title over id-ascending slots, so
        // title ties keep id order
        let mut keyed: Vec<(String, SongId)> = songs
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                slot.as_ref()
                    .map(|s| (s.title.to_lowercase(), SongId::from_index(i)))
            })
            .collect();
        keyed.sort_by(|a, b| a.0.cmp(&b.0));
        let active = keyed.len();
        let all_ids: Vec<SongId> = keyed.into_iter().map(|(_, id)| id).collect();
        let by_path: HashMap<PathBuf, SongId> = songs
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                slot.as_ref()
                    .map(|s| (s.path.clone(), SongId::from_index(i)))
            })
            .collect();
        let mut cover_sources: Vec<Option<PathBuf>> = vec![None; albums.len()];
        for slot in &songs {
            if let Some(song) = slot
                && song.has_cover
                && cover_sources[song.album.index()].is_none()
            {
                cover_sources[song.album.index()] = Some(song.path.clone());
            }
        }
        Self {
            songs,
            albums,
            haystacks,
            all_ids,
            active,
            by_path,
            cover_sources,
        }
    }
    /// number of live songs (removed slots excluded)
    pub fn len(&self) -> usize {
        self.active
    }
    pub fn is_empty(&self) -> bool {
        self.active == 0
    }
    pub fn song(&self, id: SongId) -> Option<&Song> {
        self.songs.get(id.index()).and_then(|slot| slot.as_ref())
    }
    pub fn album_of(&self, song: &Song) -> &Album {
        &self.albums[song.album.index()]
    }
    pub fn haystack(&self, id: SongId) -> Option<&Haystack> {
        self.haystacks
            .get(id.index())
            .and_then(|slot| slot.as_ref())
    }
    /// live songs sorted by (lowercase title, id)
    pub fn all_ids(&self) -> &[SongId] {
        &self.all_ids
    }
    /// position of `id` in the sorted library view
    pub fn position_of(&self, id: SongId) -> Option<usize> {
        self.all_ids.iter().position(|&it| it == id)
    }
    /// path -> id index over live songs (seed for incremental updates)
    pub(crate) fn path_index(&self) -> &HashMap<PathBuf, SongId> {
        &self.by_path
    }
    /// a file to read embedded art from for this album, if it has any
    pub fn cover_source(&self, album: AlbumId) -> Option<&Path> {
        self.cover_sources
            .get(album.index())
            .and_then(|p| p.as_deref())
    }
}
