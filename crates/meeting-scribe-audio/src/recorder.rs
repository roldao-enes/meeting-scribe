// SPDX-License-Identifier: GPL-3.0-or-later
//! Microphone capture: cpal callback -> lock-free ring buffer -> writer thread -> 16 kHz mono WAV.
//!
//! The audio callback does the minimum (downmix to mono, push into the ring) and never allocates,
//! locks or touches the disk. Everything else happens on a writer thread, so a slow disk can at
//! worst overflow the ring (counted in [`RecordingReport::dropped_samples`]), never stall audio.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample};
use meeting_scribe_core::{Recorder, RecorderError};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::resample::{Mono16k, TARGET_RATE};

/// How much audio the ring can hold if the writer thread falls behind.
const RING_SECONDS: usize = 10;
/// How long the writer thread sleeps when the ring is empty.
const POLL: Duration = Duration::from_millis(10);

/// What happened during the last recording that is worth telling the user about.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecordingReport {
    /// Samples lost because the writer could not keep up. Zero in normal use.
    pub dropped_samples: u64,
    /// A fatal stream problem such as the microphone being unplugged. The audio captured before
    /// it is still saved, so this is a warning rather than a failure.
    pub stream_error: Option<String>,
}

/// Records the default input device to a 16 kHz mono 16-bit WAV file.
#[derive(Default)]
pub struct CpalRecorder {
    active: Option<Active>,
    report: RecordingReport,
}

struct Active {
    stream: cpal::Stream,
    pipeline: Pipeline,
}

impl CpalRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Notes about the most recent finished recording.
    pub fn last_report(&self) -> &RecordingReport {
        &self.report
    }
}

impl Recorder for CpalRecorder {
    fn start(&mut self, path: &Path) -> Result<(), RecorderError> {
        if self.active.is_some() {
            return Err(RecorderError::Failed("already recording".into()));
        }
        let device = cpal::default_host()
            .default_input_device()
            .ok_or(RecorderError::NoInputDevice)?;
        let config = device.default_input_config().map_err(map_cpal)?;
        let channels = usize::from(config.channels());

        let (pipeline, producer) = Pipeline::spawn(path, config.sample_rate())?;
        let shared = Arc::clone(&pipeline.shared);
        let stream = match config.sample_format() {
            SampleFormat::F32 => build::<f32>(&device, &config, channels, producer, shared),
            SampleFormat::I16 => build::<i16>(&device, &config, channels, producer, shared),
            SampleFormat::I32 => build::<i32>(&device, &config, channels, producer, shared),
            SampleFormat::U16 => build::<u16>(&device, &config, channels, producer, shared),
            SampleFormat::F64 => build::<f64>(&device, &config, channels, producer, shared),
            other => {
                let _ = pipeline.finish(); // nothing was recorded; the error below is what matters
                return Err(RecorderError::Failed(format!(
                    "unsupported microphone sample format {other}"
                )));
            }
        };
        let started = stream.and_then(|stream| {
            stream.play()?;
            Ok(stream)
        });
        match started {
            Ok(stream) => {
                self.active = Some(Active { stream, pipeline });
                Ok(())
            }
            Err(error) => {
                let _ = pipeline.finish(); // nothing was recorded; the error below is what matters
                Err(map_cpal(error))
            }
        }
    }

    fn stop(&mut self) -> Result<Duration, RecorderError> {
        let active = self
            .active
            .take()
            .ok_or_else(|| RecorderError::Failed("not recording".into()))?;
        // Dropping the stream first guarantees nothing is pushed after the stop signal.
        drop(active.stream);
        let (result, report) = active.pipeline.finish();
        self.report = report;
        result
    }
}

impl Drop for CpalRecorder {
    /// Closing the app mid-recording still leaves a complete, playable file.
    fn drop(&mut self) {
        if self.active.is_some() {
            let _ = self.stop();
        }
    }
}

fn map_cpal(error: cpal::Error) -> RecorderError {
    match error.kind() {
        ErrorKind::PermissionDenied => RecorderError::PermissionDenied,
        ErrorKind::DeviceNotAvailable => RecorderError::NoInputDevice,
        _ => RecorderError::Failed(error.to_string()),
    }
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    channels: usize,
    mut producer: Producer<f32>,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let on_error = {
        let shared = Arc::clone(&shared);
        move |error: cpal::Error| shared.note_stream_error(&error)
    };
    device.build_input_stream(
        (*config).into(),
        move |data: &[T], _: &_| {
            let mut lost = 0u64;
            for frame in data.chunks_exact(channels) {
                let sum: f32 = frame.iter().map(|s| s.to_sample::<f32>()).sum();
                if producer.push(sum / channels as f32).is_err() {
                    lost += 1;
                }
            }
            if lost > 0 {
                // Rare path; an atomic add is allowed in the callback.
                shared.dropped.fetch_add(lost, Ordering::Relaxed);
            }
        },
        on_error,
        None,
    )
}

/// State shared between the recorder, the stream's error callback and the writer thread.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// Samples the callback could not push because the ring was full.
    dropped: AtomicU64,
    stream_error: Mutex<Option<String>>,
}

impl Shared {
    fn note_stream_error(&self, error: &cpal::Error) {
        // Glitches the stream recovers from are not worth reporting.
        if matches!(error.kind(), ErrorKind::Xrun | ErrorKind::RealtimeDenied) {
            return;
        }
        if let Ok(mut slot) = self.stream_error.lock() {
            slot.get_or_insert_with(|| error.to_string());
        }
    }
}

/// The hardware-free half of recording: ring buffer consumer, resampler and WAV writer thread.
struct Pipeline {
    shared: Arc<Shared>,
    worker: JoinHandle<Result<Duration, RecorderError>>,
}

impl Pipeline {
    /// Creates the WAV file at `path` (so a bad path fails here, not later) and starts the writer
    /// thread. The returned producer is where captured mono samples at `source_rate` go.
    fn spawn(path: &Path, source_rate: u32) -> Result<(Self, Producer<f32>), RecorderError> {
        let converter = Mono16k::new(source_rate)?;
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: TARGET_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let writer = hound::WavWriter::create(path, spec)
            .map_err(|e| RecorderError::Failed(format!("cannot create {}: {e}", path.display())))?;
        let (producer, consumer) = RingBuffer::new(source_rate as usize * RING_SECONDS);

        let shared = Arc::new(Shared::default());
        let worker = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("meeting-scribe-writer".into())
                .spawn(move || write_loop(consumer, &shared, writer, converter))
                .map_err(|e| RecorderError::Failed(format!("cannot start writer thread: {e}")))?
        };
        Ok((Self { shared, worker }, producer))
    }

    /// Signals the end, waits for the writer to flush and finalize the file, and reports.
    /// The producer side must already be silent (the stream dropped).
    fn finish(self) -> (Result<Duration, RecorderError>, RecordingReport) {
        self.shared.stop.store(true, Ordering::Release);
        let result = self
            .worker
            .join()
            .unwrap_or_else(|_| Err(RecorderError::Failed("audio writer thread panicked".into())));
        let report = RecordingReport {
            dropped_samples: self.shared.dropped.load(Ordering::Relaxed),
            stream_error: self
                .shared
                .stream_error
                .lock()
                .ok()
                .and_then(|mut e| e.take()),
        };
        (result, report)
    }
}

fn write_loop(
    mut consumer: Consumer<f32>,
    shared: &Shared,
    mut writer: hound::WavWriter<BufWriter<File>>,
    mut converter: Mono16k,
) -> Result<Duration, RecorderError> {
    let mut input: Vec<f32> = Vec::with_capacity(16 * 1024);
    let mut output: Vec<i16> = Vec::with_capacity(16 * 1024);
    let write = |writer: &mut hound::WavWriter<_>, samples: &mut Vec<i16>| {
        for sample in samples.drain(..) {
            writer
                .write_sample(sample)
                .map_err(|e| RecorderError::Failed(format!("writing audio file: {e}")))?;
        }
        Ok::<(), RecorderError>(())
    };

    loop {
        // Read the flag *before* draining: if it was already set, the producer is gone, so an
        // empty ring really is the end of the audio.
        let stopping = shared.stop.load(Ordering::Acquire);
        let available = consumer.slots();
        if available > 0 {
            if let Ok(chunk) = consumer.read_chunk(available) {
                let (first, second) = chunk.as_slices();
                input.extend_from_slice(first);
                input.extend_from_slice(second);
                chunk.commit_all();
            }
            converter.push(&input, &mut output)?;
            input.clear();
            write(&mut writer, &mut output)?;
        } else if stopping {
            break;
        } else {
            thread::sleep(POLL);
        }
    }
    converter.finish(&mut output)?;
    write(&mut writer, &mut output)?;
    writer
        .finalize()
        .map_err(|e| RecorderError::Failed(format!("finishing audio file: {e}")))?;
    Ok(Duration::from_nanos(
        converter.output_frames() * 1_000_000_000 / u64::from(TARGET_RATE),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, hz: f32, seconds: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin())
            .collect()
    }

    /// Feeds `audio` through a real pipeline the way the callback would (small odd-sized pushes
    /// from another thread), then stops it.
    fn run(
        rate: u32,
        audio: Vec<f32>,
        path: &Path,
    ) -> (Result<Duration, RecorderError>, RecordingReport) {
        let (pipeline, mut producer) = Pipeline::spawn(path, rate).unwrap();
        let feeder = thread::spawn(move || {
            for piece in audio.chunks(441) {
                for &s in piece {
                    while producer.push(s).is_err() {
                        thread::yield_now(); // test only: never drop, so lengths are exact
                    }
                }
            }
            // `producer` drops here, like the stream being dropped before stop.
        });
        feeder.join().unwrap();
        pipeline.finish()
    }

    #[test]
    fn pipeline_writes_a_complete_16k_mono_wav() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        let (result, report) = run(48_000, sine(48_000, 440.0, 3.0), &path);

        assert_eq!(result.unwrap(), Duration::from_secs(3));
        assert_eq!(report, RecordingReport::default());
        let reader = hound::WavReader::open(&path).unwrap();
        let spec = reader.spec();
        assert_eq!(
            (spec.channels, spec.sample_rate, spec.bits_per_sample),
            (1, 16_000, 16)
        );
        assert_eq!(reader.duration(), 3 * 16_000);
    }

    #[test]
    fn stopping_immediately_still_gives_a_valid_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.wav");
        let (result, _) = run(44_100, Vec::new(), &path);
        assert_eq!(result.unwrap(), Duration::ZERO);
        assert_eq!(hound::WavReader::open(&path).unwrap().duration(), 0);
    }

    #[test]
    fn no_resampling_path_at_16k() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native.wav");
        let (result, _) = run(16_000, sine(16_000, 300.0, 1.0), &path);
        assert_eq!(result.unwrap(), Duration::from_secs(1));
        assert_eq!(hound::WavReader::open(&path).unwrap().duration(), 16_000);
    }

    #[test]
    fn unwritable_path_fails_at_start_not_later() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing-dir").join("a.wav");
        let error = Pipeline::spawn(&path, 48_000).err().unwrap();
        assert!(matches!(error, RecorderError::Failed(m) if m.contains("cannot create")));
    }

    /// Needs a microphone and permission, so it is opt-in: `cargo test -- --ignored`.
    #[test]
    #[ignore = "needs a real microphone"]
    fn records_from_the_default_microphone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mic.wav");
        let mut recorder = CpalRecorder::new();
        recorder.start(&path).unwrap();
        assert!(
            recorder.start(&path).is_err(),
            "second start must be refused"
        );
        thread::sleep(Duration::from_secs(2));
        let length = recorder.stop().unwrap();
        assert!((1.8..=2.2).contains(&length.as_secs_f64()), "{length:?}");
        assert!(recorder.stop().is_err(), "second stop must be refused");
        assert!(hound::WavReader::open(&path).unwrap().duration() > 0);
    }
}
