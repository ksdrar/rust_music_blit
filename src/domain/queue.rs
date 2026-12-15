use rand::seq::SliceRandom;

use crate::domain::models::SongId;

/// ordered playback queue plus the UI cursor (`entry`) and the playing
/// position (`current`); every mutating method keeps the two in bounds
/// and `current` pointing at the song it played
#[derive(Default)]
pub struct Queue {
    pub songs: Vec<SongId>,
    pub current: Option<usize>,
    pub entry: usize,
}

impl Queue {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            songs: Vec::with_capacity(cap),
            current: None,
            entry: 0,
        }
    }
    pub fn len(&self) -> usize {
        self.songs.len()
    }
    pub fn is_empty(&self) -> bool {
        self.songs.is_empty()
    }
    fn next(&self) -> Option<SongId> {
        self.current.and_then(|c| self.songs.get(c + 1).copied())
    }
    fn previous(&self) -> Option<SongId> {
        match self.current {
            Some(c) if c > 0 => self.songs.get(c - 1).copied(),
            _ => None,
        }
    }
    pub fn push(&mut self, id: SongId) {
        self.songs.push(id);
    }

    pub fn insert_next(&mut self, id: SongId) {
        match self.current {
            Some(c) => self.songs.insert(c + 1, id),
            None if self.songs.is_empty() => self.songs.push(id),
            None => self.songs.insert(1, id),
        }
    }

    pub fn clear(&mut self) {
        self.songs.clear();
        self.current = None;
        self.entry = 0;
    }

    pub fn keep_only(&mut self, idx: usize) -> Option<SongId> {
        let song = *self.songs.get(idx)?;
        self.songs.clear();
        self.songs.push(song);
        self.current = Some(0);
        self.entry = 0;
        Some(song)
    }

    /// remove `idx`. If the playing song is removed, `current` moves to
    /// the song that slides into its place (the old "next"); removing a
    /// song before `current` shifts `current` left so it still points at
    /// the playing song. Returns what the caller must do about playback.
    pub fn remove(&mut self, idx: usize) -> RemoveOutcome {
        if idx >= self.songs.len() {
            return RemoveOutcome::Nothing;
        }
        enum Rel {
            Before,
            Current,
            After,
        }
        let rel = match self.current {
            None => Rel::After,
            Some(c) if idx < c => Rel::Before,
            Some(c) if idx == c => Rel::Current,
            _ => Rel::After,
        };
        self.songs.remove(idx);
        if idx < self.entry {
            self.entry -= 1;
        }
        if self.entry >= self.songs.len() {
            self.entry = self.songs.len().saturating_sub(1);
        }
        match rel {
            Rel::Before => {
                self.current = self.current.map(|c| c - 1);
                RemoveOutcome::Nothing
            }
            Rel::After => RemoveOutcome::Nothing,
            Rel::Current => match self.songs.get(idx) {
                Some(&next) => {
                    self.current = Some(idx);
                    RemoveOutcome::PlayNow(next)
                }
                None => {
                    self.current = None;
                    RemoveOutcome::Stop
                }
            },
        }
    }

    // replace the queue with `source` shuffled, `start` first (playing)
    fn finish_shuffle(&mut self, start: SongId) {
        self.songs.shuffle(&mut rand::rng());
        self.songs.insert(0, start);
        self.current = Some(0);
        self.entry = 0;
    }
    fn remove_first(&mut self, start: SongId) {
        if let Some(pos) = self.songs.iter().position(|id| *id == start) {
            self.songs.remove(pos);
        }
    }

    /// replace the queue with `source` shuffled, `start` first (playing);
    /// only the first copy of `start` in the source is consumed
    pub fn shuffle_with(&mut self, start: SongId, source: &[SongId]) {
        self.songs.clear();
        self.songs.extend_from_slice(source);
        self.remove_first(start);
        self.finish_shuffle(start);
    }

    /// shuffle the queue in place around `start`;
    /// duplicate copies of `start` stay in the queue
    pub fn shuffle_in_place(&mut self, start: SongId) {
        self.remove_first(start);
        self.finish_shuffle(start);
    }

    pub fn advance(&mut self) -> Option<SongId> {
        let next = self.next()?;
        self.current = Some(self.current.unwrap() + 1);
        Some(next)
    }
    pub fn retreat(&mut self) -> Option<SongId> {
        let prev = self.previous()?;
        self.current = Some(self.current.unwrap() - 1);
        Some(prev)
    }
}

pub enum RemoveOutcome {
    Nothing,
    PlayNow(SongId),
    Stop,
}
