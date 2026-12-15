use crate::domain::{models::Library, models::SongId};

/// fuzzy search state; matcher + scratch buffer are kept across keystrokes
pub struct SearchState {
    pub entry: usize,
    pub results: Vec<SongId>,
    pub generation: u64,
    matcher: nucleo_matcher::Matcher,
    scratch: Vec<(SongId, u32)>,
}

impl SearchState {
    pub fn new() -> Self {
        Self {
            entry: 0,
            results: Vec::new(),
            generation: 0,
            matcher: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT),
            scratch: Vec::new(),
        }
    }

    pub fn compute(&mut self, library: &Library, query: &str) {
        self.generation = self.generation.wrapping_add(1);
        if query.trim().is_empty() {
            self.results.clear();
            return;
        }
        // bound per-keystroke work: scoring cost grows with query
        // length (the guard avoids a String allocation for short queries)
        let truncated = (query.len() > 256).then(|| query.chars().take(256).collect::<String>());
        let pattern = nucleo_matcher::pattern::Pattern::new(
            truncated.as_deref().unwrap_or(query),
            nucleo_matcher::pattern::CaseMatching::Ignore,
            nucleo_matcher::pattern::Normalization::Never,
            nucleo_matcher::pattern::AtomKind::Fuzzy,
        );
        let mut max_score = 0u32;
        self.scratch.clear();
        for id in library.all_ids() {
            let Some(haystack) = library.haystack(*id) else {
                continue;
            };
            if let Some(score) = pattern.score(haystack.as_utf32(), &mut self.matcher) {
                max_score = max_score.max(score);
                self.scratch.push((*id, score));
            }
        }
        let cutoff = (max_score as f32 * 0.9).ceil() as u32;
        self.scratch.retain(|(_, score)| *score >= cutoff);
        // all_ids is title-sorted, so iteration order (stable sort
        // keeps it) is the title tie-break order
        self.scratch.sort_by_key(|a| std::cmp::Reverse(a.1));
        self.results.clear();
        self.results.extend(self.scratch.iter().map(|(id, _)| *id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::{Album, AlbumId, Song};
    use std::{path::PathBuf, time::Duration};

    fn lib() -> Library {
        let albums = vec![Album {
            title: "Blue".into(),
            artist: None,
        }];
        let mk = |t: &str, a: &str| Song {
            title: t.into(),
            artist: a.into(),
            duration: Duration::from_secs(60),
            album: AlbumId(0),
            path: PathBuf::from("/x"),
            has_cover: false,
        };
        Library::new(
            vec![mk("Blue Sky", "A"), mk("Blue", "B"), mk("Red", "C")],
            albums,
        )
    }
    #[test]
    fn ranks_best_match_first_and_handles_blank() {
        let library = lib();
        let mut s = SearchState::new();
        s.compute(&library, "");
        assert!(s.results.is_empty());
        s.compute(&library, "blue");
        assert!(!s.results.is_empty());
        assert_eq!(library.song(s.results[0]).unwrap().title, "Blue");
    }
}
