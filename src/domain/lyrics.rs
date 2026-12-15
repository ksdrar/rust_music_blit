use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

use serde::{Deserialize, Serialize};

const USER_AGENT: &str = "rust_music_blit/0.1.0 (local music player)";
const TIMEOUT: Duration = Duration::from_secs(8);

/// one lyric paragraph; `time` is set for synced (LRC) lyrics
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LyricLine {
    pub time: Option<Duration>,
    pub text: String,
}

/// lyrics for a song: synced (timestamped) or plain paragraphs
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lyrics {
    pub lines: Vec<LyricLine>,
    pub synced: bool,
}

/// identity of a lyrics lookup on disk: the metadata lrclib is queried
/// with, so a cache hit survives library rescans and slot changes
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LyricsKey {
    title: String,
    artist: String,
    album: String,
    duration_secs: u64,
}

impl LyricsKey {
    pub fn new(title: &str, artist: &str, album: &str, duration: Duration) -> Self {
        Self {
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            // mirrors the seconds passed to the lrclib API call
            duration_secs: duration.as_secs().clamp(1, 3600),
        }
    }
}

const LYRICS_CACHE_MAGIC: &[u8; 6] = b"RMLYR1";

/// on-disk cache of fetched lyrics, keyed by lookup metadata. Only
/// successful lookups are stored: misses stay session-only so a
/// transient failure or absent entry is retried on the next launch
pub struct LyricsDiskCache {
    path: PathBuf,
    entries: BTreeMap<LyricsKey, Lyrics>,
}

impl LyricsDiskCache {
    pub fn load(path: PathBuf) -> Self {
        let entries = std::fs::read(&path)
            .ok()
            .and_then(|bytes| {
                let body = bytes.strip_prefix(LYRICS_CACHE_MAGIC)?;
                postcard::from_bytes(body).ok()
            })
            .unwrap_or_default();
        Self { path, entries }
    }

    pub fn get(&self, key: &LyricsKey) -> Option<&Lyrics> {
        self.entries.get(key)
    }

    pub fn insert(&mut self, key: LyricsKey, lyrics: Lyrics) {
        if self.entries.get(&key) == Some(&lyrics) {
            return;
        }
        self.entries.insert(key, lyrics);
        self.store();
    }

    fn store(&self) {
        let Ok(mut encoded) = postcard::to_allocvec(&self.entries) else {
            return;
        };
        let mut bytes = LYRICS_CACHE_MAGIC.to_vec();
        bytes.append(&mut encoded);
        // atomic replace via a create_new temp file
        let tmp = self
            .path
            .with_extension(format!("bin.tmp{}", std::process::id()));
        if let Some(parent) = self.path.parent() {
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
        let _ = std::fs::rename(&tmp, &self.path);
    }
}

#[derive(Deserialize)]
struct Record {
    duration: Option<f64>,
    #[serde(default)]
    instrumental: bool,
    #[serde(rename = "plainLyrics")]
    plain: Option<String>,
    #[serde(rename = "syncedLyrics")]
    synced: Option<String>,
}

fn client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: OnceLock<Option<reqwest::blocking::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .user_agent(USER_AGENT)
                .timeout(TIMEOUT)
                .build()
                .ok()
        })
        .as_ref()
}

/// fetch lyrics from lrclib.net: exact signature lookup first, then a
/// title/artist search falling back to the closest-duration record
/// (synced preferred over plain). Blocking; call from a worker thread.
pub fn fetch(title: &str, artist: &str, album: &str, duration: Duration) -> Option<Lyrics> {
    let client = client()?;
    let secs = duration.as_secs().clamp(1, 3600);
    // library credits may list several artists separated by ';'
    let artist = artist.split(';').next().unwrap_or(artist).trim();
    if title.trim().is_empty() || artist.is_empty() {
        return None;
    }
    let get = client
        .get("https://lrclib.net/api/get")
        .query(&[
            ("track_name", title),
            ("artist_name", artist),
            ("album_name", album),
            ("duration", &secs.to_string()),
        ])
        .send()
        .ok()?;
    if get.status().is_success()
        && let Ok(record) = get.json::<Record>()
        && let Some(lyrics) = lyrics_from_record(record)
    {
        return Some(lyrics);
    }
    // credit tags can disagree with lrclib's primary artist (e.g. a
    // compilation listing track composers), so fall back from artist to
    // album and finally to title-only searches
    let album = album.trim();
    let mut queries: Vec<Vec<(&str, &str)>> =
        vec![vec![("track_name", title), ("artist_name", artist)]];
    if !album.is_empty() {
        queries.push(vec![("track_name", title), ("album_name", album)]);
    }
    queries.push(vec![("track_name", title)]);
    for query in queries {
        let Ok(search) = client
            .get("https://lrclib.net/api/search")
            .query(&query)
            .send()
        else {
            continue;
        };
        if !search.status().is_success() {
            continue;
        }
        let Ok(records) = search.json::<Vec<Record>>() else {
            continue;
        };
        let best = records
            .into_iter()
            .filter_map(|record| {
                let diff = record
                    .duration
                    .map_or(f64::MAX, |d| (d - secs as f64).abs());
                let lyrics = lyrics_from_record(record)?;
                // synced wins over plain; duration proximity breaks ties
                let synced_rank: f64 = if lyrics.synced { 0.0 } else { 1.0 };
                Some(((synced_rank, diff), lyrics))
            })
            .min_by(|a, b| a.0.0.total_cmp(&b.0.0).then(a.0.1.total_cmp(&b.0.1)))
            .map(|(_, lyrics)| lyrics);
        if best.is_some() {
            return best;
        }
    }
    None
}

fn lyrics_from_record(record: Record) -> Option<Lyrics> {
    if record.instrumental {
        return None;
    }
    if let Some(synced) = record.synced.as_deref() {
        let lines = parse_lrc(synced);
        if !lines.is_empty() {
            return Some(Lyrics {
                lines,
                synced: true,
            });
        }
    }
    let plain = record.plain.as_deref()?;
    let lines: Vec<LyricLine> = plain
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|text| LyricLine {
            time: None,
            text: text.to_string(),
        })
        .collect();
    (!lines.is_empty()).then_some(Lyrics {
        lines,
        synced: false,
    })
}

/// parse LRC text into timestamped lines: a line may carry several
/// [mm:ss.xx] tags (one entry per timestamp); enhanced <mm:ss.xx>
/// word timings are stripped; metadata tags and empty lines drop
pub fn parse_lrc(text: &str) -> Vec<LyricLine> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            let Some(time) = parse_timestamp(&stripped[..end]) else {
                break;
            };
            times.push(time);
            rest = stripped[end + 1..].trim_start();
        }
        if times.is_empty() {
            continue;
        }
        let text = strip_word_timestamps(rest).trim().to_string();
        if text.is_empty() {
            continue;
        }
        for time in times {
            out.push(LyricLine {
                time: Some(time),
                text: text.clone(),
            });
        }
    }
    out.sort_by_key(|line| line.time);
    out
}

/// time from `position` until the next timestamped line, clamped to a
/// small minimum so sub-frame rounding cannot cause a wake storm
pub fn next_line_delay(lines: &[LyricLine], position: Duration) -> Option<Duration> {
    const MIN_DELAY: Duration = Duration::from_millis(10);
    lines
        .iter()
        .filter_map(|line| line.time)
        .find(|&time| time > position)
        .map(|time| (time - position).max(MIN_DELAY))
}

fn parse_timestamp(tag: &str) -> Option<Duration> {
    let (minutes, rest) = tag.split_once(':')?;
    let minutes: u64 = minutes.trim().parse().ok()?;
    let (seconds, fraction) = match rest.split_once('.') {
        Some((seconds, fraction)) => (seconds, Some(fraction)),
        None => (rest, None),
    };
    let seconds: u64 = seconds.trim().parse().ok()?;
    let millis = match fraction {
        None => 0,
        Some(fraction) if !fraction.is_empty() && fraction.chars().all(|c| c.is_ascii_digit()) => {
            let digits: String = fraction.chars().take(3).collect();
            let scale = 10u64.pow(3 - digits.len() as u32);
            digits.parse::<u64>().ok()? * scale
        }
        Some(_) => return None,
    };
    Some(Duration::new(
        minutes * 60 + seconds,
        (millis * 1_000_000) as u32,
    ))
}

/// remove enhanced-LRC word timestamps such as `<00:12.34>`
fn strip_word_timestamps(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < text.len() {
        if bytes[i] == b'<'
            && let Some(rel) = text[i + 1..].find('>')
            && parse_timestamp(&text[i + 1..i + 1 + rel]).is_some()
        {
            i += rel + 2;
            continue;
        }
        if bytes[i] == b'<' {
            out.push('<');
            i += 1;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synced_lines_with_multiple_tags_and_word_timings() {
        let lrc = "\
[ar:Artist]\n\
[ti:Title]\n\
[offset:0]\n\
[00:05.12] first line\n\
[00:10.5][01:20.000] repeat\n\
[00:15.00] <00:15.00>word <00:15.50>timed\n\
[00:20.00]\n";
        let lines = parse_lrc(lrc);
        assert_eq!(
            lines,
            vec![
                LyricLine {
                    time: Some(Duration::from_millis(5_120)),
                    text: "first line".into()
                },
                LyricLine {
                    time: Some(Duration::from_millis(10_500)),
                    text: "repeat".into()
                },
                LyricLine {
                    time: Some(Duration::from_millis(15_000)),
                    text: "word timed".into()
                },
                LyricLine {
                    time: Some(Duration::from_millis(80_000)),
                    text: "repeat".into()
                },
            ]
        );
    }

    #[test]
    fn plain_lyrics_become_paragraphs() {
        let record = Record {
            duration: None,
            instrumental: false,
            plain: Some("line one\n\n  line two  \n".into()),
            synced: None,
        };
        let lyrics = lyrics_from_record(record).unwrap();
        assert!(!lyrics.synced);
        assert_eq!(
            lyrics
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>(),
            vec!["line one", "line two"]
        );
        assert!(lyrics.lines.iter().all(|l| l.time.is_none()));
    }

    #[test]
    fn next_line_delay_finds_the_upcoming_line() {
        let lines = parse_lrc("[00:05.00] a\n[00:10.00] b\n");
        assert_eq!(
            next_line_delay(&lines, Duration::ZERO),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            next_line_delay(&lines, Duration::from_secs(6)),
            Some(Duration::from_secs(4))
        );
        assert_eq!(next_line_delay(&lines, Duration::from_secs(10)), None);
        let plain = vec![LyricLine {
            time: None,
            text: "x".into(),
        }];
        assert_eq!(next_line_delay(&plain, Duration::ZERO), None);
    }

    #[test]
    fn instrumental_records_have_no_lyrics() {
        let record = Record {
            duration: Some(120.0),
            instrumental: true,
            plain: Some("ignored".into()),
            synced: Some("[00:01.00] ignored".into()),
        };
        assert!(lyrics_from_record(record).is_none());
    }

    #[test]
    fn disk_cache_round_trips_lyrics() {
        let path =
            std::env::temp_dir().join(format!("rust-music-lyrics-test-{}.bin", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let key = LyricsKey::new("Say What", "Artist", "Album", Duration::from_secs(203));
        let other = LyricsKey::new("Say What", "Artist", "Album", Duration::from_secs(204));
        let mut cache = LyricsDiskCache::load(path.clone());
        assert!(cache.get(&key).is_none());
        let lyrics = Lyrics {
            lines: parse_lrc("[00:01.00] hi\n"),
            synced: true,
        };
        cache.insert(key.clone(), lyrics.clone());
        assert_eq!(cache.get(&key), Some(&lyrics));
        let reloaded = LyricsDiskCache::load(path.clone());
        assert_eq!(reloaded.get(&key), Some(&lyrics));
        assert!(reloaded.get(&other).is_none());
        let _ = std::fs::remove_file(&path);
    }
}
