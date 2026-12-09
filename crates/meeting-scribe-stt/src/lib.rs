// SPDX-License-Identifier: GPL-3.0-or-later
//! On-device transcription. Silero VAD cuts the recording into speech segments, and NVIDIA's
//! Parakeet TDT v3 model (run by sherpa-onnx; 25 European languages including Portuguese and
//! English, detected by the model itself) turns each segment into text. The file is streamed in
//! chunks, so memory stays flat however long the meeting is.

mod models;
mod transcriber;

pub use models::{ensure_models, models_present};
pub use transcriber::SherpaTranscriber;

use std::path::{Path, PathBuf};

use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig, SileroVadModelConfig,
    VadModelConfig, VoiceActivityDetector,
};

const SAMPLE_RATE: i32 = 16_000;
/// Silence fed to the VAD before the audio. A recording that opens straight into speech goes
/// unnoticed by the VAD without it (it needs a moment to warm up): with 0.5 s a 24 s test clip
/// lost its first words, with 1 s most came back, with 2 s all did.
const LEAD_IN_SAMPLES: usize = SAMPLE_RATE as usize * 2;
/// The VAD starts a segment a little after speech begins and ends it a little before it fades, which
/// clips the first and last words. Each segment is decoded with this much audio around it (0.5 s
/// before, 0.3 s after; the VAD only ends a segment after 0.5 s of silence, so it is quiet there).
const PRE_ROLL: usize = SAMPLE_RATE as usize / 2;
const POST_ROLL: usize = SAMPLE_RATE as usize * 3 / 10;
/// How much of the most recent audio is kept to take that context from.
const HISTORY: usize = 60 * SAMPLE_RATE as usize;
/// The VAD can emit segments of 28 s or more. The model's cost grows quickly with the length it
/// reads at once, so anything longer than this is cut at its quietest moment.
const MAX_CHUNK: usize = 25 * SAMPLE_RATE as usize;
/// Where in a long segment a cut may go: not so early that pieces are tiny.
const CUT_FROM: usize = 10 * SAMPLE_RATE as usize;
const CUT_TO: usize = 25 * SAMPLE_RATE as usize;
/// The quietness of a cut point is judged over this much audio (0.8 s), so a brief gap between
/// words never beats a real pause.
const CUT_FRAME: usize = SAMPLE_RATE as usize * 4 / 5;
/// Loudness is measured in blocks of 0.1 s.
const BLOCK: usize = SAMPLE_RATE as usize / 10;
/// A pause this many blocks long (1 s) separates two pieces of speech.
const PAUSE_BLOCKS: usize = 10;

/// The model files in sherpa-onnx's layout, plus the VAD model.
#[derive(Debug, Clone)]
pub struct ModelFiles {
    pub encoder: PathBuf,
    pub decoder: PathBuf,
    pub joiner: PathBuf,
    pub tokens: PathBuf,
    pub vad: PathBuf,
}

/// One transcribed stretch of speech.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SttError {
    #[error("cannot load the speech model (are the files complete?)")]
    Model,
    #[error("cannot read audio: {0}")]
    Audio(String),
    #[error("cannot download the speech model: {0}")]
    Download(String),
    #[error("cancelled")]
    Cancelled,
}

/// The most recent audio, addressed by its position since the start of the stream.
struct History {
    samples: Vec<f32>,
    /// Stream position of `samples[0]`.
    start: usize,
}

impl History {
    fn push(&mut self, chunk: &[f32]) {
        self.samples.extend_from_slice(chunk);
        if self.samples.len() > 2 * HISTORY {
            let drop = self.samples.len() - HISTORY;
            self.samples.drain(..drop);
            self.start += drop;
        }
    }

    /// The audio between two stream positions, as far as it is still kept.
    fn get(&self, from: usize, to: usize) -> (usize, &[f32]) {
        let from = from.max(self.start);
        let end = self.start + self.samples.len();
        let to = to.clamp(from, end);
        (from, &self.samples[from - self.start..to - self.start])
    }
}

pub struct Engine {
    recognizer: OfflineRecognizer,
    vad: PathBuf,
}

impl Engine {
    pub fn new(files: &ModelFiles, threads: i32) -> Result<Self, SttError> {
        let mut config = OfflineRecognizerConfig::default();
        config.model_config.transducer = OfflineTransducerModelConfig {
            encoder: Some(path_str(&files.encoder)),
            decoder: Some(path_str(&files.decoder)),
            joiner: Some(path_str(&files.joiner)),
        };
        config.model_config.tokens = Some(path_str(&files.tokens));
        config.model_config.model_type = Some("nemo_transducer".into());
        config.model_config.num_threads = threads;
        let recognizer = OfflineRecognizer::create(&config).ok_or(SttError::Model)?;
        Ok(Self {
            recognizer,
            vad: files.vad.clone(),
        })
    }

    /// Transcribes a 16 kHz mono 16-bit WAV. `progress` gets the fraction done (0..=1) after every
    /// segment and returns `false` to cancel.
    pub fn transcribe(
        &self,
        wav: &Path,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<Vec<Segment>, SttError> {
        let mut reader = hound::WavReader::open(wav).map_err(|e| SttError::Audio(e.to_string()))?;
        let spec = reader.spec();
        if spec.sample_rate != SAMPLE_RATE as u32
            || spec.channels != 1
            || spec.bits_per_sample != 16
        {
            return Err(SttError::Audio(format!(
                "expected 16 kHz mono 16-bit, got {spec:?}"
            )));
        }
        let total = reader.duration().max(1) as f32;

        let vad = self.new_vad()?;
        let mut segments = Vec::new();
        let mut done = 0u32;
        // Speech that starts at the very first sample is clipped by the VAD, so give it a lead-in.
        vad.accept_waveform(&[0.0; LEAD_IN_SAMPLES]);
        let mut history = History {
            samples: vec![0.0; LEAD_IN_SAMPLES],
            start: 0,
        };
        let mut chunk = Vec::with_capacity(SAMPLE_RATE as usize);
        let mut samples = reader.samples::<i16>();
        loop {
            chunk.clear();
            chunk.extend(
                samples
                    .by_ref()
                    .take(SAMPLE_RATE as usize)
                    .map_while(Result::ok)
                    .map(|s| f32::from(s) / 32768.0),
            );
            if chunk.is_empty() {
                break;
            }
            done += chunk.len() as u32;
            vad.accept_waveform(&chunk);
            history.push(&chunk);
            self.drain(&vad, &history, &mut segments, &mut || {
                progress(done as f32 / total)
            })?;
        }
        vad.flush();
        self.drain(&vad, &history, &mut segments, &mut || progress(1.0))?;
        Ok(segments)
    }

    fn drain(
        &self,
        vad: &VoiceActivityDetector,
        history: &History,
        out: &mut Vec<Segment>,
        progress: &mut dyn FnMut() -> bool,
    ) -> Result<(), SttError> {
        while let Some(segment) = vad.front() {
            let begin = usize::try_from(segment.start()).unwrap_or(0);
            let end = begin + usize::try_from(segment.n()).unwrap_or(0);
            let (from, audio) = history.get(begin.saturating_sub(PRE_ROLL), end + POST_ROLL);
            // Positions in the stream include the lead-in; times in the recording do not.
            let origin = from.saturating_sub(LEAD_IN_SAMPLES) as u64;
            for (offset, chunk) in split_at_pauses(audio) {
                // A piece that is only the silence around a pause has nothing to transcribe.
                if is_silent(chunk) {
                    continue;
                }
                let start_ms = (origin + offset as u64) * 1000 / SAMPLE_RATE as u64;
                let len_ms = chunk.len() as u64 * 1000 / SAMPLE_RATE as u64;
                let stream = self.recognizer.create_stream();
                stream.accept_waveform(SAMPLE_RATE, chunk);
                self.recognizer.decode(&stream);
                if let Some(result) = stream.get_result() {
                    let text = result.text.trim();
                    if !text.is_empty() {
                        out.push(Segment {
                            start_ms,
                            end_ms: start_ms + len_ms,
                            text: text.to_owned(),
                        });
                    }
                }
                if !progress() {
                    return Err(SttError::Cancelled);
                }
            }
            drop(segment);
            vad.pop();
        }
        Ok(())
    }

    fn new_vad(&self) -> Result<VoiceActivityDetector, SttError> {
        let config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: Some(path_str(&self.vad)),
                // More sensitive than the 0.5 default, which missed soft word onsets.
                threshold: 0.35,
                min_silence_duration: 0.5,
                min_speech_duration: 0.25,
                window_size: 512,
                max_speech_duration: 25.0,
            },
            sample_rate: SAMPLE_RATE,
            num_threads: 1,
            ..Default::default()
        };
        VoiceActivityDetector::create(&config, 60.0).ok_or(SttError::Model)
    }
}

/// True for digital silence or close to it (a muted microphone, the gap left by a cut).
fn is_silent(samples: &[f32]) -> bool {
    let energy = samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32;
    energy.sqrt() < 1e-3
}

/// Cuts a segment into pieces of one thought each: at every real pause (a second or more of near
/// silence, which the VAD sometimes fuses over), then anything still longer than [`MAX_CHUNK`] at its
/// quietest moment. Short pieces keep memory low and give the transcript finer timestamps.
/// Returns each piece with its offset in samples; together the pieces are exactly the input.
fn split_at_pauses(samples: &[f32]) -> Vec<(usize, &[f32])> {
    let mut bounds = vec![0];
    bounds.extend(pause_cuts(samples));
    bounds.push(samples.len());
    let mut pieces = Vec::new();
    for pair in bounds.windows(2) {
        split_long(&samples[pair[0]..pair[1]], pair[0], &mut pieces);
    }
    pieces
}

/// Sample positions in the middle of each pause of [`PAUSE_BLOCKS`] blocks or more that has speech
/// on both sides. "Near silence" is relative to the segment's own loudness, so it works for a quiet
/// room and a noisy one alike.
fn pause_cuts(samples: &[f32]) -> Vec<usize> {
    let blocks = samples.len() / BLOCK;
    let rms: Vec<f32> = samples
        .as_chunks::<BLOCK>()
        .0
        .iter()
        .map(|b| (b.iter().map(|s| s * s).sum::<f32>() / BLOCK as f32).sqrt())
        .collect();
    let mean = rms.iter().sum::<f32>() / blocks.max(1) as f32;
    let quiet = |b: usize| rms[b] < 0.1 * mean;
    let mut cuts = Vec::new();
    let mut b = 0;
    while b < blocks {
        if !quiet(b) {
            b += 1;
            continue;
        }
        let start = b;
        while b < blocks && quiet(b) {
            b += 1;
        }
        if start > 0 && b < blocks && b - start >= PAUSE_BLOCKS {
            cuts.push((start + b) / 2 * BLOCK);
        }
    }
    cuts
}

/// Cuts `samples` (which begin at `base` in the segment) at their quietest points until no piece
/// is longer than [`MAX_CHUNK`].
fn split_long<'a>(samples: &'a [f32], base: usize, out: &mut Vec<(usize, &'a [f32])>) {
    let mut start = 0;
    while samples.len() - start > MAX_CHUNK {
        let rest = &samples[start..];
        let last = CUT_TO.min(rest.len()) - CUT_FRAME;
        let energy = |at: usize| rest[at..at + CUT_FRAME].iter().map(|s| s * s).sum::<f32>();
        let quietest = (CUT_FROM..=last)
            .step_by(BLOCK)
            .min_by(|&a, &b| energy(a).total_cmp(&energy(b)))
            .expect("the range is not empty");
        let cut = quietest + CUT_FRAME / 2;
        out.push((base + start, &rest[..cut]));
        start += cut;
    }
    out.push((base + start, &samples[start..]));
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: usize = SAMPLE_RATE as usize;

    /// Loud everywhere except `quiet`, in samples.
    fn speech(seconds: f32, quiet: std::ops::Range<usize>) -> Vec<f32> {
        (0..(seconds * SR as f32) as usize)
            .map(|i| {
                if quiet.contains(&i) {
                    0.0
                } else {
                    ((i % 40) as f32 - 20.0) / 40.0
                }
            })
            .collect()
    }

    #[test]
    fn short_audio_is_left_whole() {
        let audio = speech(19.0, 0..0);
        let pieces = split_at_pauses(&audio);
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0].0, 0);
        assert_eq!(pieces[0].1.len(), audio.len());
    }

    #[test]
    fn a_long_segment_is_cut_in_its_pause() {
        // Two sentences with a 2 s pause, the kind the VAD sometimes fuses into one segment.
        let audio = speech(28.2, 20 * SR..22 * SR);
        let pieces = split_at_pauses(&audio);
        assert_eq!(pieces.len(), 2);
        let cut = pieces[1].0;
        assert!((20 * SR..22 * SR).contains(&cut), "cut at sample {cut}");
    }

    #[test]
    fn a_pause_splits_even_a_short_segment() {
        let audio = speech(14.0, 6 * SR..8 * SR);
        let pieces = split_at_pauses(&audio);
        assert_eq!(pieces.len(), 2);
        assert!((6 * SR..8 * SR).contains(&pieces[1].0));
    }

    #[test]
    fn brief_gaps_and_edge_silence_do_not_split() {
        // A 0.4 s gap between words, and silence at the very start and end.
        let mut audio = speech(10.0, 3 * SR..3 * SR + SR * 2 / 5);
        audio[..2 * SR].fill(0.0);
        let len = audio.len();
        audio[len - 2 * SR..].fill(0.0);
        assert_eq!(split_at_pauses(&audio).len(), 1);
    }

    #[test]
    fn pieces_cover_the_input_exactly_and_stay_short() {
        let audio = speech(95.0, 30 * SR..32 * SR);
        let pieces = split_at_pauses(&audio);
        let mut expected_start = 0;
        for (offset, piece) in &pieces {
            assert_eq!(*offset, expected_start);
            assert!(piece.len() <= MAX_CHUNK);
            expected_start += piece.len();
        }
        assert_eq!(expected_start, audio.len());
        assert!(pieces.len() >= 4);
    }
}
