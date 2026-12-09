// SPDX-License-Identifier: GPL-3.0-or-later
//! Microphone capture for Meeting Scribe. Native audio dependencies live here, so the core crate
//! stays pure: it only knows the `Recorder` trait that [`CpalRecorder`] implements.

mod recorder;
mod resample;

pub use recorder::{CpalRecorder, RecordingReport};
pub use resample::TARGET_RATE;
