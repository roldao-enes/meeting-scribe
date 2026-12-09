// SPDX-License-Identifier: GPL-3.0-or-later
//! Playback of finished recordings. Like [`crate::Recorder`], this is only the interface: the
//! audio crate implements it for real speakers and tests use a fake.

use std::path::Path;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum PlayerError {
    #[error("no speakers or headphones found")]
    NoOutputDevice,
    #[error("playback failed: {0}")]
    Failed(String),
}

/// Plays one audio file at a time. Used from a single thread, so it needs no `Send` bound.
pub trait Player {
    /// Starts playing the file at `path` from the beginning, replacing anything already playing.
    fn play(&mut self, path: &Path) -> Result<(), PlayerError>;
    /// Stops playback. Does nothing when idle.
    fn stop(&mut self);
    /// True while audio is still being played; false once it ended, was stopped or never started.
    fn is_playing(&self) -> bool;
    /// How far into the current file playback is.
    fn position(&self) -> Duration;
}
