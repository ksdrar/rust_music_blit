use std::{path::Path, time::Duration};

/// UI-thread-owned rodio player: this struct touches the device.
/// With no audio device playback is a silent no-op (the UI stays
/// usable; position stays at 0).
pub struct RodioPlayer {
    // kept alive for the app's lifetime: dropping it stops the stream
    _device: Option<rodio::MixerDeviceSink>,
    sink: Option<rodio::Player>,
}

impl RodioPlayer {
    pub fn open() -> Self {
        match rodio::DeviceSinkBuilder::open_default_sink() {
            Ok(mut device) => {
                device.log_on_drop(false);

                let sink = rodio::Player::connect_new(device.mixer());
                Self {
                    _device: Some(device),
                    sink: Some(sink),
                }
            }
            Err(e) => {
                eprintln!("rust_music: no audio device ({e}); playback disabled");
                Self {
                    _device: None,
                    sink: None,
                }
            }
        }
    }
    pub fn play(&mut self, path: &Path, paused: bool) -> Result<(), String> {
        let Some(sink) = &mut self.sink else {
            // silent fallback: pretend to play
            return Ok(());
        };
        // stop first: a failed open/decode then leaves silence
        sink.stop();
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let source = rodio::Decoder::try_from(file).map_err(|e| e.to_string())?;
        if paused {
            sink.pause();
        }
        sink.append(source);
        if !paused {
            sink.play();
        }
        Ok(())
    }
    /// seek the current track to `position` (ignored without a device)
    pub fn seek(&mut self, position: Duration) {
        if let Some(s) = &self.sink {
            let _ = s.try_seek(position);
        }
    }
    pub fn pause(&mut self) {
        if let Some(s) = &self.sink {
            s.pause();
        }
    }
    pub fn resume(&mut self) {
        if let Some(s) = &self.sink {
            s.play();
        }
    }
    pub fn stop(&mut self) {
        if let Some(s) = &self.sink {
            s.stop();
        }
    }
    pub fn set_volume(&mut self, v: f32) {
        if let Some(s) = &self.sink {
            s.set_volume(v);
        }
    }
    pub fn position(&self) -> Duration {
        self.sink.as_ref().map(|s| s.get_pos()).unwrap_or_default()
    }
    pub fn is_finished(&self) -> bool {
        // no device: play() pretends to play, so report finished to let
        // the queue advance/idle instead of wedging on the first track
        self.sink.as_ref().is_none_or(|s| s.empty())
    }
}
