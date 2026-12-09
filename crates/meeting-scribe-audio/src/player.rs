// SPDX-License-Identifier: GPL-3.0-or-later
//! Playback: the whole WAV is loaded into memory, then an output stream reads it at the device's
//! own rate (linear interpolation, which is plenty for speech). The audio callback only reads
//! shared memory and two atomics; it never allocates, locks or touches the disk.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample};
use meeting_scribe_core::{Player, PlayerError};

/// Plays recordings on the default output device.
#[derive(Default)]
pub struct CpalPlayer {
    active: Option<Active>,
}

struct Active {
    /// Dropping the stream stops playback.
    _stream: cpal::Stream,
    shared: Arc<Shared>,
    source_rate: u32,
}

/// What the audio callback shares with the UI thread.
struct Shared {
    /// Playback position, in source samples.
    position: AtomicU64,
    finished: AtomicBool,
}

impl CpalPlayer {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Player for CpalPlayer {
    fn play(&mut self, path: &Path) -> Result<(), PlayerError> {
        self.stop();
        let (samples, source_rate) = load(path)?;
        let device = cpal::default_host()
            .default_output_device()
            .ok_or(PlayerError::NoOutputDevice)?;
        let config = device.default_output_config().map_err(map_cpal)?;
        let shared = Arc::new(Shared {
            position: AtomicU64::new(0),
            finished: AtomicBool::new(false),
        });
        let cursor = Cursor {
            samples: samples.into(),
            step: f64::from(source_rate) / f64::from(config.sample_rate()),
            channels: usize::from(config.channels()),
            at: 0.0,
            shared: Arc::clone(&shared),
        };
        let stream = match config.sample_format() {
            SampleFormat::F32 => build::<f32>(&device, &config, cursor),
            SampleFormat::I16 => build::<i16>(&device, &config, cursor),
            SampleFormat::I32 => build::<i32>(&device, &config, cursor),
            SampleFormat::U16 => build::<u16>(&device, &config, cursor),
            SampleFormat::F64 => build::<f64>(&device, &config, cursor),
            other => {
                return Err(PlayerError::Failed(format!(
                    "unsupported speaker sample format {other}"
                )));
            }
        }
        .map_err(map_cpal)?;
        stream.play().map_err(map_cpal)?;
        self.active = Some(Active {
            _stream: stream,
            shared,
            source_rate,
        });
        Ok(())
    }

    fn stop(&mut self) {
        self.active = None;
    }

    fn is_playing(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| !a.shared.finished.load(Ordering::Acquire))
    }

    fn position(&self) -> Duration {
        self.active.as_ref().map_or(Duration::ZERO, |a| {
            let samples = a.shared.position.load(Ordering::Relaxed);
            Duration::from_secs_f64(samples as f64 / f64::from(a.source_rate))
        })
    }
}

fn map_cpal(error: cpal::Error) -> PlayerError {
    match error.kind() {
        ErrorKind::DeviceNotAvailable => PlayerError::NoOutputDevice,
        _ => PlayerError::Failed(error.to_string()),
    }
}

/// Reads a mono or multi-channel 16-bit WAV into mono samples.
fn load(path: &Path) -> Result<(Vec<f32>, u32), PlayerError> {
    let fail =
        |e: hound::Error| PlayerError::Failed(format!("cannot read {}: {e}", path.display()));
    let mut reader = hound::WavReader::open(path).map_err(fail)?;
    let spec = reader.spec();
    let channels = usize::from(spec.channels.max(1));
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()
        }
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>(),
    }
    .map_err(fail)?;
    let mono = if channels == 1 {
        raw
    } else {
        raw.chunks_exact(channels)
            .map(|f| f.iter().sum::<f32>() / channels as f32)
            .collect()
    };
    Ok((mono, spec.sample_rate))
}

/// Walks through the samples at the device rate and fills output buffers. Hardware-free, so the
/// interpolation and end-of-file handling are unit tested.
struct Cursor {
    samples: Arc<[f32]>,
    /// Source samples advanced per output frame.
    step: f64,
    channels: usize,
    /// Fractional index of the next frame to play.
    at: f64,
    shared: Arc<Shared>,
}

impl Cursor {
    fn fill<T: SizedSample + FromSample<f32>>(&mut self, out: &mut [T]) {
        for frame in out.chunks_mut(self.channels) {
            let value = self.next();
            for slot in frame {
                *slot = T::from_sample_(value);
            }
        }
        self.shared.position.store(
            self.at.min(self.samples.len() as f64) as u64,
            Ordering::Relaxed,
        );
    }

    fn next(&mut self) -> f32 {
        let index = self.at as usize;
        if index >= self.samples.len() {
            self.shared.finished.store(true, Ordering::Release);
            return 0.0;
        }
        let a = self.samples[index];
        let b = self.samples.get(index + 1).copied().unwrap_or(a);
        let fraction = (self.at - index as f64) as f32;
        self.at += self.step;
        a + (b - a) * fraction
    }
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    mut cursor: Cursor,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    device.build_output_stream(
        (*config).into(),
        move |data: &mut [T], _: &_| cursor.fill(data),
        |_error: cpal::Error| {}, // a stream that dies simply stops; the UI sees it finish
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor(samples: Vec<f32>, step: f64, channels: usize) -> Cursor {
        Cursor {
            samples: samples.into(),
            step,
            channels,
            at: 0.0,
            shared: Arc::new(Shared {
                position: AtomicU64::new(0),
                finished: AtomicBool::new(false),
            }),
        }
    }

    #[test]
    fn same_rate_copies_samples_to_every_channel_then_goes_silent() {
        let mut c = cursor(vec![0.1, 0.2], 1.0, 2);
        let mut out = [9.0f32; 8];
        c.fill(&mut out);
        assert_eq!(out, [0.1, 0.1, 0.2, 0.2, 0.0, 0.0, 0.0, 0.0]);
        assert!(c.shared.finished.load(Ordering::Acquire));
        assert_eq!(c.shared.position.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn upsampling_interpolates_between_samples() {
        let mut c = cursor(vec![0.0, 1.0], 0.5, 1);
        let mut out = [0.0f32; 3];
        c.fill(&mut out);
        assert_eq!(out, [0.0, 0.5, 1.0]);
    }

    #[test]
    fn not_finished_until_the_end_is_reached() {
        let mut c = cursor(vec![0.5; 10], 1.0, 1);
        let mut out = [0.0f32; 4];
        c.fill(&mut out);
        assert!(!c.shared.finished.load(Ordering::Acquire));
        assert_eq!(c.shared.position.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn loads_a_wav_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for s in [0i16, 16384, -16384] {
            w.write_sample(s).unwrap();
        }
        w.finalize().unwrap();
        let (samples, rate) = load(&path).unwrap();
        assert_eq!(rate, 16_000);
        assert_eq!(samples, vec![0.0, 0.5, -0.5]);
    }

    #[test]
    fn a_missing_file_is_an_error_not_a_panic() {
        assert!(load(Path::new("/nonexistent/x.wav")).is_err());
    }
}
