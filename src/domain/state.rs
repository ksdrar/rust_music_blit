use std::{sync::Arc, time::Duration};

use crate::domain::{
    models::{Library, Song, SongId},
    queue::{Queue, RemoveOutcome},
    search::SearchState,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Library,
    Queue,
    Search,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PlayerState {
    Idle,
    Playing(SongId),
    Paused(SongId),
}

impl PlayerState {
    pub fn id(self) -> Option<SongId> {
        match self {
            PlayerState::Playing(id) | PlayerState::Paused(id) => Some(id),
            PlayerState::Idle => None,
        }
    }
    pub fn is_paused(self) -> bool {
        matches!(self, PlayerState::Paused(_))
    }
    pub fn is_playing(self) -> bool {
        matches!(self, PlayerState::Playing(_))
    }
}

/// what the UI thread must do to the audio device after a pure state
/// transition; `paused` on Play preserves pause across queue edits
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    Play(SongId, bool),
    Stop,
    Pause,
    Resume,
    SetVolume(f32),
}

/// pure playback/session state. Transitions return Effects for the
/// App to apply to the RodioPlayer, which is what makes every queue
/// rule unit-testable headlessly.
pub struct State {
    pub library: Arc<Library>,
    pub queue: Queue,
    pub section: Section,
    pub library_entry: usize,
    pub search: SearchState,
    pub player_state: PlayerState,
    pub volume: f32,
    pub last_volume: f32,
}

impl State {
    pub fn new(library: Arc<Library>) -> Self {
        let cap = library.len();
        Self {
            library,
            queue: Queue::with_capacity(cap),
            section: Section::Library,
            library_entry: 0,
            search: SearchState::new(),
            player_state: PlayerState::Idle,
            volume: 1.0,
            last_volume: 1.0,
        }
    }

    pub fn compute_search(&mut self, query: &str) {
        self.search.entry = 0;
        // clone the Arc only to satisfy the borrow checker (search is
        // a field of self while compute needs the whole library)
        let library = self.library.clone();
        self.search.compute(&library, query);
    }

    pub fn entry(&self) -> usize {
        match self.section {
            Section::Library => self.library_entry,
            Section::Queue => self.queue.entry,
            Section::Search => self.search.entry,
        }
    }
    pub fn entry_mut(&mut self) -> &mut usize {
        match self.section {
            Section::Library => &mut self.library_entry,
            Section::Queue => &mut self.queue.entry,
            Section::Search => &mut self.search.entry,
        }
    }
    /// the current section's songs as ids: the single view abstraction
    /// behind list_len/song_at/selected_song/play_selected
    pub fn view_ids(&self) -> &[SongId] {
        match self.section {
            Section::Library => self.library.all_ids(),
            Section::Queue => &self.queue.songs,
            Section::Search => &self.search.results,
        }
    }
    pub fn list_len(&self) -> usize {
        self.view_ids().len()
    }
    /// move the section cursor by `delta`, clamped at both ends of
    /// the list
    pub fn move_cursor(&mut self, delta: isize) {
        let len = self.list_len();
        if len == 0 {
            return;
        }
        let next = (*self.entry_mut() as isize + delta).clamp(0, len as isize - 1) as usize;
        *self.entry_mut() = next;
    }
    pub fn page_cursor(&mut self, jump: usize, up: bool) {
        if jump == 0 {
            return;
        }
        self.move_cursor(if up { -(jump as isize) } else { jump as isize });
    }
    pub fn clamped_entry(&self) -> usize {
        let len = self.list_len();
        if len == 0 {
            0
        } else {
            self.entry().min(len - 1)
        }
    }
    pub fn count_label(&self) -> &'static str {
        match self.section {
            Section::Library => "songs",
            Section::Queue => "in queue",
            Section::Search => "results",
        }
    }
    pub fn selected_song(&self) -> Option<SongId> {
        self.song_at(self.clamped_entry()).map(|(id, _)| id)
    }
    pub fn song_at(&self, index: usize) -> Option<(SongId, &Song)> {
        let id = *self.view_ids().get(index)?;
        self.library.song(id).map(|s| (id, s))
    }
    pub fn switch_section(&mut self, section: Section) {
        self.section = section;
    }

    fn start(&mut self, id: SongId, paused: bool) -> Effect {
        self.player_state = if paused {
            PlayerState::Paused(id)
        } else {
            PlayerState::Playing(id)
        };
        Effect::Play(id, paused)
    }

    pub fn toggle_pause(&mut self) -> Option<Effect> {
        match self.player_state {
            PlayerState::Playing(id) => {
                self.player_state = PlayerState::Paused(id);
                Some(Effect::Pause)
            }
            PlayerState::Paused(id) => {
                self.player_state = PlayerState::Playing(id);
                Some(Effect::Resume)
            }
            PlayerState::Idle => None,
        }
    }

    /// play clicked/entered row: queue plays that row in place,
    /// library queues the entire library with the cursor song playing
    /// (so 'h' retreats to the previous library song and 'l'/track-end
    /// advances through the rest), search queues the results suffix
    pub fn play_selected(&mut self) -> Option<Effect> {
        if matches!(self.section, Section::Queue) {
            if self.queue.is_empty() {
                return None;
            }
            let entry = self.clamped_entry();
            let song = self.queue.songs[entry];
            self.queue.entry = entry;
            self.queue.current = Some(entry);
            return Some(self.start(song, false));
        }
        if self.list_len() == 0 {
            return None;
        }
        let entry = self.clamped_entry();
        let song = self.view_ids()[entry];
        self.queue.songs.clear();
        // field-direct borrows (queue vs library/search are disjoint)
        let (current, queue_entry) = match self.section {
            Section::Library => {
                self.queue.songs.extend_from_slice(self.library.all_ids());
                (entry, entry)
            }
            Section::Search => {
                self.queue
                    .songs
                    .extend_from_slice(&self.search.results[entry..]);
                (0, 0)
            }
            Section::Queue => unreachable!(),
        };
        self.queue.current = Some(current);
        self.queue.entry = queue_entry;
        Some(self.start(song, false))
    }

    /// context-menu "Play this only": replace the whole queue with
    /// just this song and play it
    pub fn play_only(&mut self, song: SongId) -> Effect {
        self.queue.songs.clear();
        self.queue.songs.push(song);
        self.queue.current = Some(0);
        self.queue.entry = 0;
        self.start(song, false)
    }

    pub fn play_next(&mut self) -> Option<Effect> {
        let paused = self.player_state.is_paused();
        let next = self.queue.advance()?;
        Some(self.start(next, paused))
    }

    fn advance_or_idle(&mut self) -> Option<Effect> {
        let paused = self.player_state.is_paused();
        match self.queue.advance() {
            Some(next) => Some(self.start(next, paused)),
            None => {
                self.player_state = PlayerState::Idle;
                self.queue.current = None;
                None
            }
        }
    }

    /// audio finished the current song: advance to the next queued
    /// song, or at the end of the queue keep the last song selected
    /// and pause on it instead of clearing the queue
    pub fn on_track_finished(&mut self) -> Option<Effect> {
        if !self.player_state.is_playing() {
            return None;
        }
        match self.queue.advance() {
            Some(next) => Some(self.start(next, false)),
            None => {
                if let Some(id) = self.player_state.id() {
                    self.player_state = PlayerState::Paused(id);
                }
                None
            }
        }
    }

    /// playback stalled with an empty sink while Playing or Paused (a
    /// failed Play chain hit its per-call cap): advance or go idle
    pub fn on_stalled(&mut self) -> Option<Effect> {
        match self.player_state {
            PlayerState::Playing(_) | PlayerState::Paused(_) => self.advance_or_idle(),
            PlayerState::Idle => None,
        }
    }

    /// a Play effect failed (file vanished/unreadable): skip this song;
    /// pause state is preserved
    pub fn on_play_failed(&mut self) -> Option<Effect> {
        self.advance_or_idle()
    }

    pub fn remove_from_queue(&mut self, idx: usize) -> Option<Effect> {
        let was = self.player_state;
        match self.queue.remove(idx) {
            RemoveOutcome::Nothing => None,
            RemoveOutcome::Stop => {
                self.player_state = PlayerState::Idle;
                Some(Effect::Stop)
            }
            RemoveOutcome::PlayNow(next) => Some(self.start(next, was.is_paused())),
        }
    }

    pub fn keep_only(&mut self, idx: usize) -> Option<Effect> {
        let was = self.player_state;
        let song = self.queue.keep_only(idx)?;
        let playing = was.id().is_some();
        if playing && Some(song) != was.id() {
            Some(self.start(song, was.is_paused()))
        } else if playing {
            // same song kept: sink keeps its playing/paused state
            None
        } else {
            self.queue.current = None;
            None
        }
    }

    pub fn clear_queue(&mut self) -> Effect {
        self.queue.clear();
        self.player_state = PlayerState::Idle;
        Effect::Stop
    }

    /// 's' (shuffle the current list from the selected song) and 'S'
    /// (shuffle the whole library): library/search sources are borrowed
    /// and the queue shuffles in place. Shuffling always starts playing,
    /// except when the selected song is already playing, in which case
    /// its progress continues untouched (a paused current song resumes).
    pub fn shuffle_selected(&mut self, whole_library: bool) -> Option<Effect> {
        if self.library.is_empty() {
            return None;
        }
        let current = self.player_state.id();
        let start = match self.selected_song() {
            Some(id) => id,
            None if whole_library => self.library.all_ids().first().copied()?,
            None => return None,
        };
        if whole_library || matches!(self.section, Section::Library) {
            let source = self.library.all_ids();
            self.queue.shuffle_with(start, source);
        } else if matches!(self.section, Section::Queue) {
            if self.queue.len() <= 1 {
                return None;
            }
            self.queue.shuffle_in_place(start);
        } else {
            let source = &self.search.results;
            self.queue.shuffle_with(start, source);
        }
        if current == Some(start) {
            match self.player_state {
                PlayerState::Playing(_) => None,
                PlayerState::Paused(_) => {
                    self.player_state = PlayerState::Playing(start);
                    Some(Effect::Resume)
                }
                PlayerState::Idle => Some(self.start(start, false)),
            }
        } else {
            Some(self.start(start, false))
        }
    }

    pub fn seek_backward(&mut self, position: Duration) -> Option<Effect> {
        let id = self.player_state.id()?;
        let paused = self.player_state.is_paused();
        // within the first 3 seconds 'h' goes to the previous song;
        // after that it restarts the current song
        if position.as_secs_f32() > 3.0 {
            Some(self.start(id, paused))
        } else if let Some(prev) = self.queue.retreat() {
            Some(self.start(prev, paused))
        } else {
            Some(self.start(id, paused))
        }
    }

    pub fn center_on_current(&mut self) {
        let Some(current) = self.player_state.id() else {
            return;
        };
        match self.section {
            Section::Library => {
                if let Some(pos) = self.library.position_of(current) {
                    self.library_entry = pos;
                }
            }
            Section::Queue => {
                // queue.current is already the playing index (duplicates safe)
                if let Some(i) = self.queue.current {
                    self.queue.entry = i;
                }
            }
            Section::Search => {
                if let Some(i) = self.search.results.iter().position(|it| *it == current) {
                    self.search.entry = i;
                }
            }
        }
    }

    /// swap in an incrementally updated library. SongIds are stable,
    /// so live references (queue, player, selections) keep pointing at
    /// the same songs; entries whose song was removed are dropped
    /// from the queue. If the playing/paused song vanished, playback
    /// pauses onto the next surviving queue entry (the previous one
    /// when there is no next), or clears the queue and goes Idle when
    /// it was the only song queued. Cursors follow their selected
    /// song, and search is recomputed from `search_query`. Returns
    /// the audio Effect to apply.
    pub fn swap_library(
        &mut self,
        new_library: Arc<Library>,
        search_query: &str,
    ) -> Option<Effect> {
        let library_sel = self.library.all_ids().get(self.library_entry).copied();
        let search_sel = self.search.results.get(self.search.entry).copied();

        // prune queue entries whose song is gone, remapping positions
        let mut remap: Vec<Option<usize>> = vec![None; self.queue.songs.len()];
        let mut songs = Vec::with_capacity(self.queue.songs.len());
        for (old_idx, &id) in self.queue.songs.iter().enumerate() {
            if new_library.song(id).is_some() {
                remap[old_idx] = Some(songs.len());
                songs.push(id);
            }
        }
        let entry = self.queue.entry;
        let survivors_before = remap
            .iter()
            .take(entry.min(remap.len()))
            .filter(|r| r.is_some())
            .count();
        let new_entry = match remap.get(entry).copied().flatten() {
            Some(pos) => pos,
            None => survivors_before,
        };
        let old_current = self.queue.current;
        self.queue.current = old_current.and_then(|c| remap.get(c).copied().flatten());
        self.queue.songs = songs;
        self.queue.entry = new_entry.min(self.queue.len().saturating_sub(1));

        // a vanished playing/paused song: pause onto the next
        // surviving queue entry after the old current position, else
        // the previous survivor; if it was the only song queued,
        // clear the queue and go Idle (stopping the sink)
        let mut fx = None;
        if let Some(pid) = self.player_state.id()
            && new_library.song(pid).is_none()
        {
            let mut candidate: Option<(usize, SongId)> = None;
            if let Some(c) = old_current {
                for &mapped in remap.iter().skip(c + 1) {
                    if let Some(pos) = mapped {
                        candidate = Some((pos, self.queue.songs[pos]));
                        break;
                    }
                }
                if candidate.is_none() {
                    for &mapped in remap.iter().take(c.min(remap.len())).rev() {
                        if let Some(pos) = mapped {
                            candidate = Some((pos, self.queue.songs[pos]));
                            break;
                        }
                    }
                }
            }
            match candidate {
                Some((pos, next)) => {
                    self.queue.current = Some(pos);
                    fx = Some(self.start(next, true));
                }
                None => {
                    self.queue.clear();
                    self.player_state = PlayerState::Idle;
                    fx = Some(Effect::Stop);
                }
            }
        }

        self.library = new_library;
        self.library_entry = library_sel
            .and_then(|id| self.library.position_of(id))
            .unwrap_or_else(|| self.library_entry.min(self.library.len().saturating_sub(1)));
        self.compute_search(search_query);
        if let Some(sel) = search_sel
            && let Some(pos) = self.search.results.iter().position(|&r| r == sel)
        {
            self.search.entry = pos;
        }
        fx
    }

    pub fn adjust_volume(&mut self, decrease: bool) -> Effect {
        let delta = if decrease { -0.1 } else { 0.1 };
        self.set_volume(self.volume + delta)
    }
    pub fn set_volume(&mut self, v: f32) -> Effect {
        self.volume = v.clamp(0.0, 1.0);
        if self.volume > 0.0 {
            self.last_volume = self.volume;
        }
        Effect::SetVolume(self.volume)
    }
    pub fn toggle_mute(&mut self) -> Effect {
        if self.volume > 0.0 {
            self.last_volume = self.volume;
            self.volume = 0.0;
        } else {
            self.volume = self.last_volume;
        }
        Effect::SetVolume(self.volume)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::{Album, AlbumId, Song};
    use std::path::PathBuf;

    fn state(n: usize) -> State {
        let albums = vec![Album {
            title: "A".into(),
            artist: None,
        }];
        let songs = (0..n)
            .map(|i| Song {
                title: format!("t{i}"),
                artist: "x".into(),
                duration: Duration::from_secs(100),
                album: AlbumId(0),
                path: PathBuf::from(format!("/{i}")),
                has_cover: false,
            })
            .collect();
        State::new(Arc::new(Library::new(songs, albums)))
    }
    fn id(i: u32) -> SongId {
        SongId(i)
    }

    #[test]
    fn removing_playing_song_plays_the_next_not_the_cursor_song() {
        let mut s = state(5);
        s.queue.songs = (0..5).map(id).collect();
        s.queue.current = Some(1);
        s.queue.entry = 3;
        s.player_state = PlayerState::Playing(id(1));
        let fx = s.remove_from_queue(1);
        assert_eq!(fx, Some(Effect::Play(id(2), false)));
        assert_eq!(s.queue.current, Some(1));
        assert_eq!(s.queue.songs[s.queue.current.unwrap()], id(2));
    }
    #[test]
    fn removing_before_current_shifts_current_and_keeps_playing() {
        let mut s = state(5);
        s.queue.songs = (0..5).map(id).collect();
        s.queue.current = Some(3);
        s.player_state = PlayerState::Paused(id(3));
        assert_eq!(s.remove_from_queue(0), None);
        assert_eq!(s.queue.current, Some(2));
        assert_eq!(s.player_state, PlayerState::Paused(id(3)));
    }
    #[test]
    fn removing_paused_current_song_stays_paused_on_next() {
        let mut s = state(3);
        s.queue.songs = (0..3).map(id).collect();
        s.queue.current = Some(0);
        s.player_state = PlayerState::Paused(id(0));
        assert_eq!(s.remove_from_queue(0), Some(Effect::Play(id(1), true)));
    }
    #[test]
    fn removing_last_playing_song_stops() {
        let mut s = state(2);
        s.queue.songs = (0..2).map(id).collect();
        s.queue.current = Some(1);
        s.player_state = PlayerState::Playing(id(1));
        assert_eq!(s.remove_from_queue(1), Some(Effect::Stop));
        assert_eq!(s.player_state, PlayerState::Idle);
    }
    #[test]
    fn seek_backward_goes_previous_within_3s_and_restarts_after() {
        let mut s = state(3);
        s.queue.songs = (0..3).map(id).collect();
        s.queue.current = Some(1);
        s.player_state = PlayerState::Playing(id(1));
        // after 3s: restart the current song
        assert_eq!(
            s.seek_backward(Duration::from_secs(4)),
            Some(Effect::Play(id(1), false))
        );
        assert_eq!(
            s.seek_backward(Duration::from_secs(50)),
            Some(Effect::Play(id(1), false))
        );
        // within the first 3s: go to the previous song
        assert_eq!(
            s.seek_backward(Duration::from_secs(3)),
            Some(Effect::Play(id(0), false))
        );
        s.queue.current = Some(1);
        s.player_state = PlayerState::Playing(id(1));
        assert_eq!(
            s.seek_backward(Duration::ZERO),
            Some(Effect::Play(id(0), false))
        );
        // no previous song in the queue: restart even within 3s
        s.queue.current = Some(0);
        s.player_state = PlayerState::Playing(id(0));
        assert_eq!(
            s.seek_backward(Duration::from_secs(2)),
            Some(Effect::Play(id(0), false))
        );
    }

    #[test]
    fn shuffle_puts_start_first_and_is_a_permutation() {
        let mut s = state(6);
        s.player_state = PlayerState::Idle;
        let source: Vec<SongId> = (0..6).map(id).collect();
        s.library_entry = 4;
        assert_eq!(s.shuffle_selected(false), Some(Effect::Play(id(4), false)));
        assert_eq!(s.player_state, PlayerState::Playing(id(4)));
        assert_eq!(s.queue.songs[0], id(4));
        assert_eq!(s.queue.current, Some(0));
        let mut sorted = s.queue.songs.clone();
        sorted.sort_by_key(|x| x.0);
        assert_eq!(sorted, source);
    }

    #[test]
    fn shuffle_preserves_progress_when_current_song_stays_first_and_always_plays() {
        let mut s = state(4);
        s.library_entry = 2;
        s.queue.songs = (0..4).map(id).collect();
        s.queue.current = Some(2);
        s.player_state = PlayerState::Playing(id(2));

        // selected song is already playing: no restart half-way through
        assert_eq!(s.shuffle_selected(true), None);
        assert_eq!(s.player_state, PlayerState::Playing(id(2)));
        assert_eq!(s.queue.songs[0], id(2));
        assert_eq!(s.queue.current, Some(0));

        // same song paused mid-track resumes instead of restarting
        s.player_state = PlayerState::Paused(id(2));
        assert_eq!(s.shuffle_selected(true), Some(Effect::Resume));
        assert_eq!(s.player_state, PlayerState::Playing(id(2)));

        // a different selected song starts playing even if the old one was paused
        s.library_entry = 1;
        s.player_state = PlayerState::Paused(id(2));
        assert_eq!(s.shuffle_selected(false), Some(Effect::Play(id(1), false)));
        assert_eq!(s.player_state, PlayerState::Playing(id(1)));
    }
    #[test]
    fn track_finish_advances_then_pauses_at_queue_end() {
        let mut s = state(2);
        s.queue.songs = (0..2).map(id).collect();
        s.queue.current = Some(0);
        s.player_state = PlayerState::Playing(id(0));
        assert_eq!(s.on_track_finished(), Some(Effect::Play(id(1), false)));
        assert_eq!(s.on_track_finished(), None);
        // end of the queue: last song stays selected and paused
        assert_eq!(s.player_state, PlayerState::Paused(id(1)));
        assert_eq!(s.queue.current, Some(1));
        assert_eq!(s.queue.songs.len(), 2);
        assert_eq!(s.on_track_finished(), None);
    }
    #[test]
    fn play_selected_from_library_queues_the_entire_library_at_the_cursor() {
        let mut s = state(4);
        s.library_entry = 2;
        assert_eq!(s.play_selected(), Some(Effect::Play(id(2), false)));
        assert_eq!(s.queue.songs, vec![id(0), id(1), id(2), id(3)]);
        assert_eq!(s.queue.current, Some(2));
        assert_eq!(s.queue.entry, 2);
        // 'h' early in the song retreats to the previous library song,
        // and 'l' from there advances back to the selected one
        assert_eq!(
            s.seek_backward(Duration::from_secs(2)),
            Some(Effect::Play(id(1), false))
        );
        assert_eq!(s.play_next(), Some(Effect::Play(id(2), false)));
    }
    #[test]
    fn play_selected_resets_stale_queue_entry() {
        // stale entry past the end must be reset
        let mut s = state(4);
        s.queue.entry = 99;
        s.library_entry = 2;
        s.play_selected();
        assert_eq!(s.queue.entry, 2);
    }
    #[test]
    fn failed_play_preserves_pause_state() {
        let mut s = state(3);
        s.queue.songs = (0..3).map(id).collect();
        s.queue.current = Some(0);
        s.player_state = PlayerState::Paused(id(0));
        assert_eq!(s.on_play_failed(), Some(Effect::Play(id(1), true)));
    }
    #[test]
    fn keep_only_playing_song_is_a_no_op_for_playback() {
        let mut s = state(3);
        s.queue.songs = (0..3).map(id).collect();
        s.queue.current = Some(1);
        s.player_state = PlayerState::Playing(id(1));
        assert_eq!(s.keep_only(1), None);
        assert_eq!(s.queue.songs, vec![id(1)]);
        assert_eq!(s.player_state, PlayerState::Playing(id(1)));
    }
    #[test]
    fn swap_library_keeps_stable_ids_and_follows_selection() {
        fn mk(title: &str) -> Song {
            Song {
                title: title.into(),
                artist: "x".into(),
                duration: Duration::from_secs(100),
                album: AlbumId(0),
                path: PathBuf::from(format!("/{title}")),
                has_cover: false,
            }
        }
        let albums = || {
            vec![Album {
                title: "A".into(),
                artist: None,
            }]
        };
        let mut s = state(3);
        s.library_entry = 2;
        s.queue.songs = (0..3).map(id).collect();
        s.queue.current = Some(0);
        s.player_state = PlayerState::Playing(id(0));

        // append "aaa" (sorts first) at a fresh stable id
        let new_library = Arc::new(Library::from_slots(
            vec![
                Some(mk("t0")),
                Some(mk("t1")),
                Some(mk("t2")),
                Some(mk("aaa")),
            ],
            albums(),
        ));
        assert_eq!(s.swap_library(new_library, ""), None);
        // playing/queued ids still point at the same songs
        assert_eq!(s.player_state.id(), Some(id(0)));
        assert_eq!(s.library.song(id(0)).unwrap().title, "t0");
        assert_eq!(s.queue.songs, vec![id(0), id(1), id(2)]);
        // cursor followed t2 to its new sorted position
        assert_eq!(s.selected_song(), Some(id(2)));
        assert_eq!(s.library_entry, 3);
    }

    fn swap_mk(title: &str) -> Song {
        Song {
            title: title.into(),
            artist: "x".into(),
            duration: Duration::from_secs(100),
            album: AlbumId(0),
            path: PathBuf::from(format!("/{title}")),
            has_cover: false,
        }
    }

    fn swap_lib(slots: Vec<Option<Song>>) -> Arc<Library> {
        Arc::new(Library::from_slots(
            slots,
            vec![Album {
                title: "A".into(),
                artist: None,
            }],
        ))
    }

    #[test]
    fn swap_library_pauses_onto_next_when_playing_song_vanishes() {
        let mut s = state(3);
        s.queue.songs = (0..3).map(id).collect();
        s.queue.current = Some(1);
        s.queue.entry = 1;
        s.player_state = PlayerState::Playing(id(1));

        // id 1 tombstoned, ids 0 and 2 keep their slots
        let new_library = swap_lib(vec![Some(swap_mk("t0")), None, Some(swap_mk("t2"))]);
        assert_eq!(
            s.swap_library(new_library, ""),
            Some(Effect::Play(id(2), true))
        );
        assert_eq!(s.player_state, PlayerState::Paused(id(2)));
        assert_eq!(s.queue.songs, vec![id(0), id(2)]);
        assert_eq!(s.queue.current, Some(1));
    }

    #[test]
    fn swap_library_pauses_onto_previous_when_no_next_survives() {
        let mut s = state(3);
        s.queue.songs = (0..3).map(id).collect();
        s.queue.current = Some(2);
        s.queue.entry = 2;
        // paused counts the same as playing here
        s.player_state = PlayerState::Paused(id(2));

        let new_library = swap_lib(vec![Some(swap_mk("t0")), Some(swap_mk("t1")), None]);
        assert_eq!(
            s.swap_library(new_library, ""),
            Some(Effect::Play(id(1), true))
        );
        assert_eq!(s.player_state, PlayerState::Paused(id(1)));
        assert_eq!(s.queue.songs, vec![id(0), id(1)]);
        assert_eq!(s.queue.current, Some(1));
    }

    #[test]
    fn swap_library_clears_queue_and_idles_when_only_song_vanishes() {
        let mut s = state(3);
        s.queue.songs = vec![id(1)];
        s.queue.current = Some(0);
        s.queue.entry = 0;
        s.player_state = PlayerState::Playing(id(1));

        let new_library = swap_lib(vec![Some(swap_mk("t0")), None, Some(swap_mk("t2"))]);
        assert_eq!(s.swap_library(new_library, ""), Some(Effect::Stop));
        assert_eq!(s.player_state, PlayerState::Idle);
        assert!(s.queue.is_empty());
        assert_eq!(s.queue.current, None);
    }
    #[test]
    fn play_only_replaces_queue_with_single_song() {
        let mut s = state(3);
        s.queue.songs = (0..3).map(id).collect();
        s.queue.current = Some(0);
        s.queue.entry = 2;
        s.player_state = PlayerState::Paused(id(0));
        let fx = s.play_only(id(2));
        assert_eq!(fx, Effect::Play(id(2), false));
        assert_eq!(s.queue.songs, vec![id(2)]);
        assert_eq!(s.queue.current, Some(0));
        assert_eq!(s.queue.entry, 0);
        assert_eq!(s.player_state, PlayerState::Playing(id(2)));
    }

    #[test]
    fn volume_mute_remembers_last_level() {
        let mut s = state(1);
        s.set_volume(0.4);
        assert_eq!(s.toggle_mute(), Effect::SetVolume(0.0));
        assert_eq!(s.toggle_mute(), Effect::SetVolume(0.4));
        let v = s.adjust_volume(true);
        assert!(matches!(v, Effect::SetVolume(x) if (x - 0.3).abs() < 1e-6));
    }
}
