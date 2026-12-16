# rust_music_blit

<img width="1872" height="2026" alt="image" src="https://github.com/user-attachments/assets/11bcff16-ba3a-48c2-8ed1-70b0dc426b5f" />

## Configuration

Config file: `$XDG_CONFIG_HOME/rust_music.yaml`, or
`~/.config/rust_music.yaml` when `XDG_CONFIG_HOME` is unset.

```yaml
music_directories:
  - ~/Music
cache_path: ~/.cache/rust_music_cache.bin
lyrics_cache_path: ~/.cache/rust_music_lyrics.bin
session_path: ~/.cache/rust_music_session.bin
```

The values above are the defaults: `music_directories` defaults to
`$HOME/Music`, `cache_path` defaults to
`$XDG_CACHE_HOME/rust_music_cache.bin`, `lyrics_cache_path` defaults to
`$XDG_CACHE_HOME/rust_music_lyrics.bin`, and `session_path` defaults to
`$XDG_CACHE_HOME/rust_music_session.bin` (or under `~/.cache` when
`XDG_CACHE_HOME` is unset). A leading `~/` in any path expands to `$HOME`.
Fetched lyrics are persisted there, so they load without a network lookup
on later launches. The queue, current song position, and volume are saved
to `session_path` and restored (paused) on launch.

## Build

This app is built against the forked blit project at
<https://github.com/ksdrar/blit>. Clone it next to this repository (or update
the `blit-*` dependency paths in `Cargo.toml` to point at your checkout):

```sh
git clone https://github.com/ksdrar/blit ../blit
```

The build also requires `curl` and network access the first time: `build.rs`
downloads the Material Symbols subset listed in `material_symbols.txt` from
Google Fonts (FILL@0, TTF) and embeds it in the binary. The downloaded font is
cached in `target/` and regenerated when the symbol list changes.

## Run

```sh
cargo run --release
```

Requires a Wayland or X11 session. For hot reload during development:

```sh
dx serve --hotpatch
```

## Controls

### Keyboard

- `j`/`k` or Up/Down: move the selection in the current list (Library, Queue, or Search results)
- `g`/`G` or Home/End: first/last row
- `K`/`J` or PgUp/PgDn: page up/down
- `c`: center the selection on the currently playing song
- Enter: play the selected song (when the search field is focused, Enter leaves the field instead)
- Space: pause/resume; when paused at the end of the queue, Space replays the current song from the start
- `/`: open and focus Search
- Esc: close the row context menu if one is open; otherwise leave the search field if it is focused; otherwise return to Library from Queue or Search
- `p`: toggle Library/Queue (from Search this jumps to Queue)
- `a`/`A`: add the selected song to the end of the queue / insert it after the current song
- `s`/`S`: shuffle the current list from the selected song / shuffle the whole library from the selected song
- `d`/`D`/`C` (Queue only): remove the selected song / keep only it / clear the queue
- `h`/`l`: previous track (restarts the current track when more than 3 seconds in) / next track
- `-`/`_` and `+`/`=`: volume down and up
- `L`: toggle the lyrics panel below the player. Lyrics are fetched from
  [lrclib.net](https://lrclib.net) and cached on disk; with synced lyrics the
  current line stays centered, clicking a line seeks to it and resumes playback
  if paused, and scrolling pauses auto-follow until a line is clicked or the
  current one is centered again
- `Q`: quit

### Mouse and context menu

- Wheel scrolls the current list; click selects a row; double-click plays it
- Right-click a row opens its context menu: Play this only, Play next, Add to queue, Shuffle from here, Shuffle with library, Keep only, Remove from queue, and Clear queue (the available actions depend on the section and queue size)
- Header tabs switch Library/Queue/Search; click the search bar to focus it
- Player-bar buttons seek back, pause/resume, and skip forward; click the Lyrics button to toggle lyrics; click a synced lyric line to seek (and play if paused); drag the volume slider or click the speaker icon to mute/unmute

## Licenses

The embedded Material Symbols Outlined icon font is licensed under
Apache-2.0. The full license text is in [LICENSE-APACHE](LICENSE-APACHE).

### Material Symbols Outlined

Copyright 2026 Google LLC. All Rights Reserved.

Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    https://www.apache.org/licenses/LICENSE-2.0

Source: https://github.com/google/material-design-icons

Modifications: the application embeds a subset of Material Symbols
Outlined (FILL=0) downloaded from Google Fonts by build.rs.
