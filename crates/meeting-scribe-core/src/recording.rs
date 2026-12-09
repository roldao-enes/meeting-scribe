// SPDX-License-Identifier: GPL-3.0-or-later
//! Recording logic with no audio code: the [`Recorder`] trait is what a platform implements, and
//! [`RecordingSession`] is the state machine the UI drives. Both are testable with a fake recorder.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What the app remembers about one finished recording. Times are integers so [`crate::AppState`]
/// can stay `Eq`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Recording {
    /// Unique and stable; also the file stem.
    pub id: String,
    /// The audio file's name inside the recordings directory (not an absolute path, so moving
    /// the data directory does not break saved state).
    pub file_name: String,
    /// When recording started, in milliseconds since the Unix epoch.
    pub started_at_unix_ms: u64,
    /// How long the audio is, in milliseconds.
    pub duration_ms: u64,
}

impl Recording {
    /// Where the audio file lives, given the recordings directory it was made in.
    pub fn path(&self, recordings_dir: &Path) -> PathBuf {
        recordings_dir.join(&self.file_name)
    }
}

/// A duration as a clock reading: `07:05`, or `1:02:05` once it reaches an hour. Fractions of a
/// second are dropped, so a running timer never shows a second that has not finished yet.
pub fn format_clock(ms: u64) -> String {
    let total = ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RecorderError {
    #[error("no microphone found")]
    NoInputDevice,
    #[error("microphone access was denied")]
    PermissionDenied,
    #[error("recording failed: {0}")]
    Failed(String),
}

/// Captures audio to a file. Implemented by the audio crate (and by fakes in tests). One
/// recording at a time; it is used from a single thread, so it needs no `Send` bound.
pub trait Recorder {
    /// Starts capturing into a new file at `path`. Returns once audio is flowing or it failed.
    fn start(&mut self, path: &Path) -> Result<(), RecorderError>;
    /// Stops, makes sure the file is complete and readable, and returns the audio's length.
    fn stop(&mut self) -> Result<Duration, RecorderError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RecordingError {
    #[error("already recording")]
    AlreadyRecording,
    #[error("not recording")]
    NotRecording,
    #[error("cannot create {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Recorder(#[from] RecorderError),
}

/// What the session is doing right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingState {
    Idle,
    Recording { id: String, started_at_unix_ms: u64 },
}

/// Drives a [`Recorder`]: names the files, enforces start/stop order and produces the
/// [`Recording`] to save. It does not touch [`crate::Store`]; the caller adds the result to
/// `AppState::recordings` and saves, so persistence stays in one place.
pub struct RecordingSession<R> {
    recorder: R,
    dir: PathBuf,
    state: RecordingState,
}

impl<R: Recorder> RecordingSession<R> {
    /// `dir` is where audio files go; it is created on the first [`start`](Self::start).
    pub fn new(recorder: R, dir: impl Into<PathBuf>) -> Self {
        Self {
            recorder,
            dir: dir.into(),
            state: RecordingState::Idle,
        }
    }

    pub fn state(&self) -> &RecordingState {
        &self.state
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Starts recording. `now_unix_ms` is passed in (rather than read here) to keep this
    /// deterministic in tests. On failure the session stays idle.
    pub fn start(&mut self, now_unix_ms: u64) -> Result<(), RecordingError> {
        if self.state != RecordingState::Idle {
            return Err(RecordingError::AlreadyRecording);
        }
        fs::create_dir_all(&self.dir).map_err(|source| RecordingError::Io {
            path: self.dir.clone(),
            source,
        })?;
        let id = self.unused_id(now_unix_ms);
        self.recorder.start(&self.dir.join(format!("{id}.wav")))?;
        self.state = RecordingState::Recording {
            id,
            started_at_unix_ms: now_unix_ms,
        };
        Ok(())
    }

    /// Stops recording and returns the finished [`Recording`]. The session goes back to idle even
    /// if the recorder reports a failure, because a recorder that failed to stop cannot be resumed.
    pub fn stop(&mut self) -> Result<Recording, RecordingError> {
        let RecordingState::Recording {
            id,
            started_at_unix_ms,
        } = std::mem::replace(&mut self.state, RecordingState::Idle)
        else {
            return Err(RecordingError::NotRecording);
        };
        let duration = self.recorder.stop()?;
        Ok(Recording {
            file_name: format!("{id}.wav"),
            id,
            started_at_unix_ms,
            duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
        })
    }

    /// The timestamp is the id; if a file with that name exists (two starts in the same
    /// millisecond, or a clock that went back), add a suffix rather than overwrite audio.
    fn unused_id(&self, now_unix_ms: u64) -> String {
        let mut id = now_unix_ms.to_string();
        let mut n = 1;
        while self.dir.join(format!("{id}.wav")).exists() {
            id = format!("{now_unix_ms}-{n}");
            n += 1;
        }
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes a placeholder file on start so file-name collisions can be tested.
    #[derive(Default)]
    struct FakeRecorder {
        fail_start: Option<fn() -> RecorderError>,
        fail_stop: bool,
        started: Option<PathBuf>,
        length: Duration,
    }

    impl Recorder for FakeRecorder {
        fn start(&mut self, path: &Path) -> Result<(), RecorderError> {
            if let Some(error) = self.fail_start {
                return Err(error());
            }
            fs::write(path, b"RIFF").map_err(|e| RecorderError::Failed(e.to_string()))?;
            self.started = Some(path.to_owned());
            Ok(())
        }

        fn stop(&mut self) -> Result<Duration, RecorderError> {
            if self.fail_stop {
                return Err(RecorderError::Failed("disk full".into()));
            }
            self.started
                .take()
                .ok_or(RecorderError::Failed("never started".into()))?;
            Ok(self.length)
        }
    }

    fn session(recorder: FakeRecorder) -> (tempfile::TempDir, RecordingSession<FakeRecorder>) {
        let dir = tempfile::tempdir().unwrap();
        let session = RecordingSession::new(recorder, dir.path().join("recordings"));
        (dir, session)
    }

    #[test]
    fn clock_formatting() {
        assert_eq!(format_clock(0), "00:00");
        assert_eq!(format_clock(7_999), "00:07");
        assert_eq!(format_clock(65_000), "01:05");
        assert_eq!(format_clock(3_599_999), "59:59");
        assert_eq!(format_clock(3_600_000), "1:00:00");
        assert_eq!(format_clock(3_725_000), "1:02:05");
    }

    #[test]
    fn start_then_stop_yields_a_recording() {
        let (_dir, mut s) = session(FakeRecorder {
            length: Duration::from_millis(12_345),
            ..Default::default()
        });
        assert_eq!(s.state(), &RecordingState::Idle);
        s.start(1_000).unwrap();
        assert_eq!(
            s.state(),
            &RecordingState::Recording {
                id: "1000".into(),
                started_at_unix_ms: 1_000
            }
        );
        let rec = s.stop().unwrap();
        assert_eq!(
            rec,
            Recording {
                id: "1000".into(),
                file_name: "1000.wav".into(),
                started_at_unix_ms: 1_000,
                duration_ms: 12_345,
            }
        );
        assert_eq!(s.state(), &RecordingState::Idle);
        assert!(rec.path(s.dir()).exists());
    }

    #[test]
    fn cannot_start_twice_or_stop_when_idle() {
        let (_dir, mut s) = session(FakeRecorder::default());
        assert!(matches!(s.stop(), Err(RecordingError::NotRecording)));
        s.start(1).unwrap();
        assert!(matches!(s.start(2), Err(RecordingError::AlreadyRecording)));
        // The first recording is unaffected by the rejected second start.
        assert_eq!(s.stop().unwrap().id, "1");
    }

    #[test]
    fn failed_start_stays_idle() {
        let (_dir, mut s) = session(FakeRecorder {
            fail_start: Some(|| RecorderError::PermissionDenied),
            ..Default::default()
        });
        assert!(matches!(
            s.start(1),
            Err(RecordingError::Recorder(RecorderError::PermissionDenied))
        ));
        assert_eq!(s.state(), &RecordingState::Idle);
    }

    #[test]
    fn failed_stop_returns_to_idle() {
        let (_dir, mut s) = session(FakeRecorder {
            fail_stop: true,
            ..Default::default()
        });
        s.start(1).unwrap();
        assert!(matches!(s.stop(), Err(RecordingError::Recorder(_))));
        assert_eq!(s.state(), &RecordingState::Idle);
        // And the next recording works.
        s.recorder.fail_stop = false;
        s.start(2).unwrap();
        assert!(s.stop().is_ok());
    }

    #[test]
    fn same_millisecond_does_not_overwrite_audio() {
        let (_dir, mut s) = session(FakeRecorder::default());
        s.start(5).unwrap();
        let first = s.stop().unwrap();
        s.start(5).unwrap();
        let second = s.stop().unwrap();
        assert_eq!(first.file_name, "5.wav");
        assert_eq!(second.file_name, "5-1.wav");
        assert_ne!(first.id, second.id);
    }

    #[test]
    fn unwritable_directory_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        fs::write(&blocker, "x").unwrap();
        // A directory cannot be created underneath a regular file.
        let mut s = RecordingSession::new(FakeRecorder::default(), blocker.join("recordings"));
        assert!(matches!(s.start(1), Err(RecordingError::Io { .. })));
        assert_eq!(s.state(), &RecordingState::Idle);
    }
}
