// SPDX-License-Identifier: GPL-3.0-or-later
//! On-device transcription: Silero VAD cuts the recording into speech segments, and a multilingual
//! Whisper model (run by sherpa-onnx) turns each segment into text. The file is streamed in
//! chunks, so memory stays flat however long the meeting is.

mod models;
mod transcriber;

pub use models::{ensure_models, models_present};
pub use transcriber::SherpaTranscriber;

use std::path::{Path, PathBuf};

use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineRecognizerResult, SileroVadModelConfig,
    VadModelConfig, VoiceActivityDetector,
};

const SAMPLE_RATE: i32 = 16_000;
/// Silence fed to the VAD before the audio, so a recording that starts mid-word is not clipped.
/// Whisper tends to transcribe only the first sentences of a long window, silently dropping the
/// rest, and the VAD can emit segments of 28 s or more. Anything longer than this is cut at a pause.
const MAX_CHUNK: usize = 25 * SAMPLE_RATE as usize;
/// Where in a long segment a cut may go: not so early that pieces are tiny, not past Whisper's window.
const CUT_FROM: usize = 10 * SAMPLE_RATE as usize;
const CUT_TO: usize = 25 * SAMPLE_RATE as usize;
/// The quietness of a cut point is judged over this much audio (0.8 s), so a brief gap between
/// words never beats a real pause.
const CUT_FRAME: usize = SAMPLE_RATE as usize * 4 / 5;
/// Whisper caps the words it may write at a few per second of audio, which cuts a short real
/// word ("Sim") off. Pieces shorter than this (1 s) are padded with silence before decoding.
const MIN_DECODE: usize = SAMPLE_RATE as usize;
/// Loudness is measured in blocks of 0.1 s.
const BLOCK: usize = SAMPLE_RATE as usize / 10;
/// A pause this many blocks long (1 s) separates two pieces of speech.
const PAUSE_BLOCKS: usize = 10;
const LEAD_IN_SAMPLES: usize = SAMPLE_RATE as usize / 2;

/// Files that make up a Whisper model in sherpa-onnx's layout, plus the VAD model.
#[derive(Debug, Clone)]
pub struct ModelFiles {
    pub encoder: PathBuf,
    pub decoder: PathBuf,
    pub tokens: PathBuf,
    pub vad: PathBuf,
}

/// One transcribed stretch of speech.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    /// Language the engine reports for this segment.
    pub lang: String,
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

pub struct Engine {
    recognizer: OfflineRecognizer,
    vad: PathBuf,
    /// The languages meetings are held in. Whisper's guess can land on anything (a short noisy
    /// segment was once read as Russian), so a guess outside this list is redone in one of them.
    languages: Vec<String>,
}

/// If the best allowed language is less likely than this, trust the language of the speech before.
const WEAK_GUESS: f32 = 0.2;

impl Engine {
    /// `languages`: the language codes to expect, e.g. `["pt", "en"]`. One code forces it; several
    /// let Whisper pick between them per segment; empty means anything.
    pub fn new(files: &ModelFiles, languages: &[&str], threads: i32) -> Result<Self, SttError> {
        let mut config = OfflineRecognizerConfig::default();
        config.model_config.whisper.encoder = Some(path_str(&files.encoder));
        config.model_config.whisper.decoder = Some(path_str(&files.decoder));
        config.model_config.whisper.language = Some(String::new());
        config.model_config.whisper.task = Some("transcribe".into());
        config.model_config.tokens = Some(path_str(&files.tokens));
        config.model_config.num_threads = threads;
        let recognizer = OfflineRecognizer::create(&config).ok_or(SttError::Model)?;
        Ok(Self {
            recognizer,
            vad: files.vad.clone(),
            languages: languages.iter().map(|l| (*l).to_owned()).collect(),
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
        let mut prior: Option<String> = None;
        // Speech that starts at the very first sample is clipped by the VAD, so give it a lead-in.
        vad.accept_waveform(&[0.0; LEAD_IN_SAMPLES]);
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
            self.drain(&vad, &mut segments, &mut prior, &mut || {
                progress(done as f32 / total)
            })?;
        }
        vad.flush();
        self.drain(&vad, &mut segments, &mut prior, &mut || progress(1.0))?;
        Ok(segments)
    }

    fn drain(
        &self,
        vad: &VoiceActivityDetector,
        out: &mut Vec<Segment>,
        prior: &mut Option<String>,
        progress: &mut dyn FnMut() -> bool,
    ) -> Result<(), SttError> {
        while let Some(segment) = vad.front() {
            let origin = (segment.start() - LEAD_IN_SAMPLES as i64).max(0) as u64;
            for (offset, chunk) in split_at_pauses(segment.samples()) {
                let start_ms = (origin + offset as u64) * 1000 / SAMPLE_RATE as u64;
                let len_ms = chunk.len() as u64 * 1000 / SAMPLE_RATE as u64;
                // A piece that is only the silence around a pause would just invite hallucinations.
                let Some(result) = (!is_silent(chunk))
                    .then(|| self.recognize(chunk, prior))
                    .flatten()
                else {
                    continue;
                };
                let text = result.text.trim();
                if !text.is_empty() && !is_sound_annotation(text) {
                    out.push(Segment {
                        start_ms,
                        end_ms: start_ms + len_ms,
                        text: text.to_owned(),
                        lang: result.lang,
                    });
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

    /// Decodes one segment in one of the expected languages.
    fn recognize(
        &self,
        samples: &[f32],
        prior: &mut Option<String>,
    ) -> Option<OfflineRecognizerResult> {
        let padded;
        let samples = if samples.len() < MIN_DECODE {
            padded = [samples, &vec![0.0; MIN_DECODE - samples.len()]].concat();
            &padded
        } else {
            samples
        };
        let decode = |language: Option<&str>| {
            let stream = self.recognizer.create_stream();
            // Ask for every language's probability, so the expected ones can be compared.
            stream.set_option("top_k_langs", "99");
            if let Some(language) = language {
                stream.set_option("language", language);
            }
            stream.accept_waveform(SAMPLE_RATE, samples);
            self.recognizer.decode(&stream);
            stream.get_result()
        };
        let forced = match self.languages.as_slice() {
            [] => return decode(None),
            [only] => return decode(Some(only)),
            _ => None,
        };
        let first = decode(forced)?;
        let chosen = choose_language(&self.languages, &first, prior.as_deref());
        *prior = Some(chosen.clone());
        if chosen == first.lang {
            Some(first)
        } else {
            decode(Some(&chosen))
        }
    }

    fn new_vad(&self) -> Result<VoiceActivityDetector, SttError> {
        let config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: Some(path_str(&self.vad)),
                threshold: 0.5,
                min_silence_duration: 0.5,
                min_speech_duration: 0.25,
                window_size: 512,
                // Whisper reads 30 s windows; stay under it.
                max_speech_duration: 25.0,
            },
            sample_rate: SAMPLE_RATE,
            num_threads: 1,
            ..Default::default()
        };
        VoiceActivityDetector::create(&config, 60.0).ok_or(SttError::Model)
    }
}

/// True when the text is only a sound description such as `(static`, `[Music]` or `[Aplausos]`:
/// what Whisper writes for clicks, breaths and noise. Nothing outside brackets means nothing said.
fn is_sound_annotation(text: &str) -> bool {
    let mut inside = false;
    let mut words = 0;
    for c in text.chars() {
        match c {
            '(' | '[' => inside = true,
            ')' | ']' => inside = false,
            c if !inside && c.is_alphanumeric() => words += 1,
            _ => {}
        }
    }
    words == 0
}

/// True for digital silence or close to it (a muted microphone, the gap left by a cut).
fn is_silent(samples: &[f32]) -> bool {
    let energy = samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32;
    energy.sqrt() < 1e-3
}

/// Cuts a segment into pieces Whisper will transcribe completely. It tends to transcribe only the
/// first sentences of a window and silently drop the rest, which happens when the VAD fuses speech
/// across a pause, or emits a segment of 28 s or more. So: cut at every real pause (a second or
/// more of near silence), then cut anything still longer than [`MAX_CHUNK`] at its quietest moment.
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

/// Keeps Whisper's guess when it is an expected language; otherwise the most likely expected one,
/// or the previous segment's when even that is a weak guess (noise, music, a cough).
fn choose_language(
    allowed: &[String],
    result: &OfflineRecognizerResult,
    prior: Option<&str>,
) -> String {
    if allowed.contains(&result.lang) {
        return result.lang.clone();
    }
    let probability = |l: &str| {
        result
            .lang_probs
            .iter()
            .find(|p| p.lang == l)
            .map_or(0.0, |p| p.prob)
    };
    let best = allowed
        .iter()
        .max_by(|a, b| probability(a).total_cmp(&probability(b)))
        .expect("allowed has at least two entries here");
    match prior {
        Some(prior) if probability(best) < WEAK_GUESS => prior.to_owned(),
        _ => best.clone(),
    }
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
    fn sound_annotations_are_not_speech() {
        for text in [
            "(static",
            "[Music]",
            "[Aplausos]",
            "(risos) [música]",
            "...",
        ] {
            assert!(is_sound_annotation(text), "{text}");
        }
        for text in ["Sim.", "Ok (risos) vamos", "[Music] hello", "50"] {
            assert!(!is_sound_annotation(text), "{text}");
        }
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
        // Two sentences with a 2 s pause, like the one Whisper half-transcribed.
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
