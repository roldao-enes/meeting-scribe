// SPDX-License-Identifier: GPL-3.0-or-later
//! Turns a stream of mono `f32` samples at any rate into 16 kHz 16-bit samples, the format
//! speech-to-text models expect. Pure computation, so it is tested without a microphone.

use meeting_scribe_core::RecorderError;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};

/// The sample rate of every recording we write.
pub const TARGET_RATE: u32 = 16_000;

/// Input chunk size handed to the FFT resampler, in frames. Larger is cheaper per sample but adds
/// latency before the first output; at 48 kHz this is about 21 ms.
const CHUNK: usize = 1024;

/// Anti-aliased conversion from `source_rate` to [`TARGET_RATE`], fed in arbitrary-sized pieces.
pub(crate) struct Mono16k {
    source_rate: u32,
    /// `None` when the source already is 16 kHz.
    resampler: Option<Fft<f32>>,
    /// Input frames waiting for a full chunk.
    pending: Vec<f32>,
    /// Scratch space for resampler output.
    scratch: Vec<f32>,
    /// Start-up delay of the resampler still to be dropped from the output, in frames.
    skip: usize,
    in_frames: u64,
    out_frames: u64,
}

fn failed(error: impl std::fmt::Display) -> RecorderError {
    RecorderError::Failed(format!("resampling: {error}"))
}

impl Mono16k {
    pub(crate) fn new(source_rate: u32) -> Result<Self, RecorderError> {
        if source_rate == 0 {
            return Err(failed("input sample rate is 0"));
        }
        let resampler = if source_rate == TARGET_RATE {
            None
        } else {
            Some(
                Fft::new(
                    source_rate as usize,
                    TARGET_RATE as usize,
                    CHUNK,
                    1,
                    FixedSync::Input,
                )
                .map_err(failed)?,
            )
        };
        let (scratch, skip) = resampler.as_ref().map_or((Vec::new(), 0), |r| {
            (vec![0.0; r.output_frames_max()], r.output_delay())
        });
        Ok(Self {
            source_rate,
            resampler,
            pending: Vec::new(),
            scratch,
            skip,
            in_frames: 0,
            out_frames: 0,
        })
    }

    /// How many 16 kHz frames have been produced so far.
    pub(crate) fn output_frames(&self) -> u64 {
        self.out_frames
    }

    /// Adds input samples; appends whatever output is ready to `out`.
    pub(crate) fn push(
        &mut self,
        samples: &[f32],
        out: &mut Vec<i16>,
    ) -> Result<(), RecorderError> {
        self.in_frames += samples.len() as u64;
        if self.resampler.is_none() {
            self.out_frames += samples.len() as u64;
            out.extend(samples.iter().copied().map(to_i16));
            return Ok(());
        }
        self.pending.extend_from_slice(samples);
        while self.pending.len() >= self.next_chunk() {
            self.process(None, None, out)?;
        }
        Ok(())
    }

    /// Flushes the resampler: processes the leftover partial chunk, then enough silence to push
    /// out the delayed tail. The total output is exactly as long as the input, scaled by the
    /// rate ratio, so nothing is lost at the end and nothing extra is invented.
    pub(crate) fn finish(&mut self, out: &mut Vec<i16>) -> Result<(), RecorderError> {
        if self.resampler.is_none() {
            return Ok(());
        }
        let expected = (self.in_frames * u64::from(TARGET_RATE) + u64::from(self.source_rate) / 2)
            / u64::from(self.source_rate);
        let leftover = self.pending.len();
        if leftover > 0 {
            self.process(Some(leftover), Some(expected), out)?;
        }
        // The delay is far shorter than one chunk, so this normally runs once.
        for _ in 0..4 {
            if self.out_frames >= expected {
                break;
            }
            self.process(Some(0), Some(expected), out)?;
        }
        Ok(())
    }

    fn next_chunk(&self) -> usize {
        self.resampler.as_ref().map_or(0, |r| r.input_frames_next())
    }

    /// Runs one resampler call. `partial` is the number of real frames in a short final chunk
    /// (the rest is treated as silence); `limit` caps total output frames.
    fn process(
        &mut self,
        partial: Option<usize>,
        limit: Option<u64>,
        out: &mut Vec<i16>,
    ) -> Result<(), RecorderError> {
        let Some(resampler) = self.resampler.as_mut() else {
            return Ok(());
        };
        let need = resampler.input_frames_next();
        if self.pending.len() < need {
            self.pending.resize(need, 0.0); // pad a partial chunk with silence
        }
        let input = InterleavedSlice::new(&self.pending[..need], 1, need).map_err(failed)?;
        let capacity = self.scratch.len();
        let mut output =
            InterleavedSlice::new_mut(&mut self.scratch, 1, capacity).map_err(failed)?;
        let indexing = Indexing {
            input_offset: 0,
            output_offset: 0,
            partial_len: partial,
            active_channels_mask: None,
        };
        let (read, written) = resampler
            .process_into_buffer(&input, &mut output, Some(&indexing))
            .map_err(failed)?;
        // A partial chunk consumed everything that was really there.
        let consumed = partial.map_or(read, |real| real.min(self.pending.len()));
        self.pending.drain(..consumed);

        let dropped = self.skip.min(written);
        self.skip -= dropped;
        let mut produced = &self.scratch[dropped..written];
        if let Some(limit) = limit {
            let room = limit.saturating_sub(self.out_frames);
            produced = &produced[..produced
                .len()
                .min(usize::try_from(room).unwrap_or(usize::MAX))];
        }
        self.out_frames += produced.len() as u64;
        out.extend(produced.iter().copied().map(to_i16));
        Ok(())
    }
}

fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, hz: f32, seconds: f32) -> Vec<f32> {
        let n = (rate as f32 * seconds) as usize;
        (0..n)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin())
            .collect()
    }

    /// Whole-signal conversion, feeding awkward piece sizes like a real audio callback would.
    fn convert(rate: u32, input: &[f32], piece: usize) -> Vec<i16> {
        let mut conv = Mono16k::new(rate).unwrap();
        let mut out = Vec::new();
        for part in input.chunks(piece) {
            conv.push(part, &mut out).unwrap();
        }
        conv.finish(&mut out).unwrap();
        assert_eq!(conv.output_frames(), out.len() as u64);
        out
    }

    fn zero_crossings(samples: &[i16]) -> usize {
        samples
            .windows(2)
            .filter(|w| (w[0] < 0) != (w[1] < 0))
            .count()
    }

    #[test]
    fn sixteen_khz_passes_through_unresampled() {
        let input = sine(16_000, 440.0, 0.5);
        let out = convert(16_000, &input, 480);
        assert_eq!(out.len(), input.len());
        assert_eq!(out[100], to_i16(input[100]));
    }

    #[test]
    fn length_is_exact_for_common_device_rates() {
        for rate in [44_100, 48_000, 8_000, 96_000] {
            let input = sine(rate, 300.0, 2.0);
            let out = convert(rate, &input, 333); // deliberately not a divisor of the chunk size
            let expected = (input.len() as u64 * 16_000 + u64::from(rate) / 2) / u64::from(rate);
            assert_eq!(out.len() as u64, expected, "rate {rate}");
        }
    }

    #[test]
    fn tone_keeps_its_pitch_and_level() {
        // 440 Hz for 2 s is 880 cycles, so 1760 zero crossings, whatever the sample rate.
        let out = convert(48_000, &sine(48_000, 440.0, 2.0), 480);
        let crossings = zero_crossings(&out);
        assert!((1758..=1762).contains(&crossings), "got {crossings}");
        let peak = out.iter().map(|s| s.unsigned_abs()).max().unwrap();
        // 0.5 full scale, with a little filter ripple.
        assert!((15_800..=17_000).contains(&peak), "peak {peak}");
    }

    #[test]
    fn tone_above_the_new_nyquist_is_removed_not_aliased() {
        // 12 kHz is above 8 kHz (half of 16 kHz). Without a low-pass it would fold down to 4 kHz.
        let out = convert(48_000, &sine(48_000, 12_000.0, 1.0), 480);
        let steady = &out[2_000..out.len() - 2_000]; // ignore the filter's edges
        let peak = steady.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(peak < 600, "aliased energy leaked through: peak {peak}");
    }

    #[test]
    fn starts_without_a_burst_of_silence() {
        // The resampler's start-up delay must be trimmed, so the tone begins right away.
        let out = convert(48_000, &sine(48_000, 1_000.0, 1.0), 480);
        let early_peak = out[..160].iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(
            early_peak > 4_000,
            "first 10 ms are nearly silent: {early_peak}"
        );
    }

    #[test]
    fn empty_and_tiny_inputs_are_fine() {
        assert!(convert(48_000, &[], 100).is_empty());
        assert_eq!(convert(48_000, &[0.1; 3], 100).len(), 1);
    }

    #[test]
    fn zero_sample_rate_is_rejected() {
        assert!(Mono16k::new(0).is_err());
    }
}
