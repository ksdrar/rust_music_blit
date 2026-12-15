use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::domain::state::{PlayerState, State};

const MAGIC: &[u8; 6] = b"RMSES1";

/// persisted playback session: the queue, the player's current song and
/// position, and the user's volume. Queue entries are stored as file
/// paths so they survive library rescans and cache rebuilds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    queue: Vec<Vec<u8>>,
    queue_current: Option<usize>,
    queue_entry: usize,
    player: Option<Vec<u8>>,
    position: Duration,
    volume: f32,
    last_volume: f32,
}

impl Session {
    pub fn capture(state: &State, position: Duration) -> Self {
        let mut queue = Vec::with_capacity(state.queue.songs.len());
        let mut queue_current = None;
        for (index, &id) in state.queue.songs.iter().enumerate() {
            if let Some(song) = state.library.song(id) {
                if state.queue.current == Some(index) {
                    queue_current = Some(queue.len());
                }
                queue.push(path_bytes(&song.path));
            }
        }
        let player = state
            .player_state
            .id()
            .and_then(|id| state.library.song(id))
            .map(|song| path_bytes(&song.path));
        Self {
            queue,
            queue_current,
            queue_entry: state.queue.entry,
            player,
            position,
            volume: state.volume,
            last_volume: state.last_volume,
        }
    }

    /// whether both sessions hold the same queue, current song and
    /// volume settings, ignoring the playback position
    pub fn same_playback(&self, other: &Self) -> bool {
        self.queue == other.queue
            && self.queue_current == other.queue_current
            && self.queue_entry == other.queue_entry
            && self.player == other.player
            && self.volume == other.volume
            && self.last_volume == other.last_volume
    }

    pub fn load(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let body = bytes.strip_prefix(MAGIC)?;
        postcard::from_bytes(body).ok()
    }

    pub fn save(&self, path: &Path) {
        let Ok(mut encoded) = postcard::to_allocvec(self) else {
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

    /// restore the saved queue, volume and paused player into `state`
    /// against its current library. Returns the paused player's file
    /// and position for the audio device to load.
    pub fn restore(self, state: &mut State) -> Option<(PathBuf, Duration)> {
        let library = state.library.clone();
        let by_path = library.path_index();
        let mut queue = Vec::new();
        let mut current = None;
        for (index, raw) in self.queue.iter().enumerate() {
            let path = path_from_bytes(raw);
            if let Some(&id) = by_path.get(&path) {
                if self.queue_current == Some(index) {
                    current = Some(queue.len());
                }
                queue.push(id);
            }
        }
        state.queue.songs = queue;
        state.queue.current = current;
        state.queue.entry = if state.queue.songs.is_empty() {
            0
        } else {
            self.queue_entry.min(state.queue.songs.len() - 1)
        };
        state.volume = clamp_unit(self.volume, 1.0);
        state.last_volume = clamp_unit(self.last_volume, 1.0);

        let player = self
            .player
            .as_deref()
            .map(path_from_bytes)
            .and_then(|path| by_path.get(&path).copied().map(|id| (path, id)));
        let Some((path, id)) = player else {
            state.player_state = PlayerState::Idle;
            state.queue.current = None;
            return None;
        };
        let current_is_player = state
            .queue
            .current
            .and_then(|index| state.queue.songs.get(index))
            .is_some_and(|&song| song == id);
        if !current_is_player {
            state.queue.current = state
                .queue
                .songs
                .iter()
                .position(|&song| song == id)
                .or_else(|| {
                    state.queue.songs.push(id);
                    Some(state.queue.songs.len() - 1)
                });
        }
        state.player_state = PlayerState::Paused(id);
        let position = state
            .library
            .song(id)
            .map(|song| {
                if song.duration.is_zero() {
                    self.position
                } else {
                    self.position.min(song.duration)
                }
            })
            .unwrap_or(self.position);
        Some((path, position))
    }
}

fn clamp_unit(value: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        fallback
    }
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

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use super::*;
    use crate::domain::models::{Album, AlbumId, Library, Song, SongId};

    fn song(title: &str, path: &str) -> Song {
        Song {
            title: title.into(),
            artist: "artist".into(),
            duration: Duration::from_secs(180),
            album: AlbumId(0),
            path: PathBuf::from(path),
            has_cover: false,
        }
    }

    fn library() -> Arc<Library> {
        Arc::new(Library::new(
            vec![song("one", "/music/one.mp3"), song("two", "/music/two.mp3")],
            vec![Album {
                title: "album".into(),
                artist: None,
            }],
        ))
    }

    #[test]
    fn session_round_trips_queue_position_and_volume() {
        let path = std::env::temp_dir().join(format!(
            "rust-music-session-test-{}.bin",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut state = State::new(library());
        state.queue.songs = vec![SongId(1), SongId(0)];
        state.queue.current = Some(1);
        state.queue.entry = 0;
        state.player_state = PlayerState::Playing(SongId(0));
        state.volume = 0.35;
        state.last_volume = 0.8;
        let saved = Session::capture(&state, Duration::from_secs(47));
        saved.save(&path);
        let loaded = Session::load(&path).unwrap();
        assert_eq!(loaded, saved);

        let mut restored = State::new(library());
        let player = loaded.restore(&mut restored).unwrap();
        assert_eq!(restored.queue.songs, vec![SongId(1), SongId(0)]);
        assert_eq!(restored.queue.current, Some(1));
        assert_eq!(restored.player_state, PlayerState::Paused(SongId(0)));
        assert_eq!(restored.volume, 0.35);
        assert_eq!(restored.last_volume, 0.8);
        assert_eq!(player.0, PathBuf::from("/music/one.mp3"));
        assert_eq!(player.1, Duration::from_secs(47));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn restore_drops_missing_songs_and_keeps_current_index() {
        let mut state = State::new(library());
        let session = Session {
            queue: vec![b"/music/gone.mp3".to_vec(), b"/music/two.mp3".to_vec()],
            queue_current: Some(1),
            queue_entry: 9,
            player: Some(b"/music/two.mp3".to_vec()),
            position: Duration::from_secs(500),
            volume: 0.5,
            last_volume: 0.5,
        };
        let player = session.restore(&mut state).unwrap();
        assert_eq!(state.queue.songs, vec![SongId(1)]);
        assert_eq!(state.queue.current, Some(0));
        assert_eq!(state.queue.entry, 0);
        assert_eq!(state.player_state, PlayerState::Paused(SongId(1)));
        // clamped to the song duration
        assert_eq!(player.1, Duration::from_secs(180));
    }
}
