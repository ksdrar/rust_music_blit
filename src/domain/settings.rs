use std::path::PathBuf;

use saphyr::{LoadableYamlNode, Yaml};

#[derive(Clone)]
pub struct Settings {
    pub music_directories: Vec<PathBuf>,
    pub cache_path: PathBuf,
    pub lyrics_cache_path: PathBuf,
    pub session_path: PathBuf,
}

fn expand_home(path: &str, home: &std::path::Path) -> PathBuf {
    if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(path)
    }
}

fn xdg_cache_dir(home: &std::path::Path) -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cache"))
}

fn default_cache_path(home: &std::path::Path) -> PathBuf {
    xdg_cache_dir(home).join("rust_music_cache.bin")
}

fn default_lyrics_cache_path(home: &std::path::Path) -> PathBuf {
    xdg_cache_dir(home).join("rust_music_lyrics.bin")
}

fn default_session_path(home: &std::path::Path) -> PathBuf {
    xdg_cache_dir(home).join("rust_music_session.bin")
}

fn config_dir(home: &std::path::Path) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
}

impl Settings {
    pub fn parse() -> Self {
        let home = std::env::home_dir().unwrap_or_default();
        let mut s = Settings {
            music_directories: vec![home.join("Music")],
            cache_path: default_cache_path(&home),
            lyrics_cache_path: default_lyrics_cache_path(&home),
            session_path: default_session_path(&home),
        };
        let Ok(text) = std::fs::read_to_string(config_dir(&home).join("rust_music.yaml")) else {
            return s;
        };
        let Ok(yamls) = Yaml::load_from_str(&text) else {
            return s;
        };
        let Some(doc) = yamls.first() else {
            return s;
        };
        if let Some(dirs) = doc
            .as_mapping_get("music_directories")
            .and_then(|v| v.as_vec())
        {
            let dirs: Vec<PathBuf> = dirs
                .iter()
                .filter_map(|v| v.as_str())
                .filter(|p| !p.is_empty())
                .map(|p| expand_home(p, &home))
                .collect();
            if !dirs.is_empty() {
                s.music_directories = dirs;
            }
        }
        if let Some(cache) = doc
            .as_mapping_get("cache_path")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
        {
            s.cache_path = expand_home(cache, &home);
        }
        if let Some(cache) = doc
            .as_mapping_get("lyrics_cache_path")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
        {
            s.lyrics_cache_path = expand_home(cache, &home);
        }
        if let Some(session) = doc
            .as_mapping_get("session_path")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
        {
            s.session_path = expand_home(session, &home);
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expands_only_a_leading_tilde() {
        let home = PathBuf::from("/home/u");
        assert_eq!(
            expand_home("~/Music", &home),
            PathBuf::from("/home/u/Music")
        );
        assert_eq!(expand_home("/a/~b", &home), PathBuf::from("/a/~b"));
        assert_eq!(expand_home("~", &home), home);
    }
}
