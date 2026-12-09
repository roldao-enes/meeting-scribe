// SPDX-License-Identifier: GPL-3.0-or-later
//! Application logic with no UI and no platform code, so it is trivially testable and shared by
//! the desktop, Android, iOS and web builds. Put your domain here; keep Slint out of this crate.

mod playback;
mod recording;
mod transcription;

pub use playback::{Player, PlayerError};

pub use recording::{
    Recorder, RecorderError, Recording, RecordingError, RecordingSession, RecordingState,
    format_clock,
};

pub use transcription::{
    Busy, Progress, TranscribeError, Transcriber, Transcript, TranscriptSegment,
    TranscriptionEvent, TranscriptionService, load_transcript, save_transcript, transcript_path,
};

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Everything the app persists. Add fields with `#[serde(default)]` so old files keep loading.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AppState {
    /// How many times the app has started on this device.
    #[serde(default)]
    pub launches: u32,
    /// A free-text note, to demonstrate saving what the user typed.
    #[serde(default)]
    pub note: String,
    /// Finished recordings, oldest first.
    #[serde(default)]
    pub recordings: Vec<Recording>,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("cannot access {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("{path} is not valid app data: {source}")]
    Corrupt {
        path: PathBuf,
        source: serde_json::Error,
    },
}

/// Where the bytes of the saved state live. The app ships a file backend (desktop, Android, iOS)
/// and the web build supplies one on the browser's `localStorage`; implement it for anything else
/// (a database, a cloud API).
pub trait Persist {
    /// The stored bytes, or `None` when nothing has been saved yet.
    fn read(&self) -> io::Result<Option<Vec<u8>>>;
    /// Replaces the stored bytes. Must be all-or-nothing: a crash never leaves half a state.
    fn write(&self, bytes: &[u8]) -> io::Result<()>;
}

/// One JSON file, written atomically.
#[derive(Debug, Clone)]
pub struct FileBackend {
    path: PathBuf,
}

impl Persist for FileBackend {
    fn read(&self) -> io::Result<Option<Vec<u8>>> {
        match fs::read(&self.path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &self.path)
    }
}

/// Keeps the state in memory only: for tests and for platforms with nothing to persist to.
#[derive(Debug, Default)]
pub struct MemoryBackend(std::cell::RefCell<Option<Vec<u8>>>);

impl Persist for MemoryBackend {
    fn read(&self) -> io::Result<Option<Vec<u8>>> {
        Ok(self.0.borrow().clone())
    }

    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        *self.0.borrow_mut() = Some(bytes.to_vec());
        Ok(())
    }
}

/// The app's saved state, on whichever [`Persist`] backend it was opened with.
#[derive(Clone)]
pub struct Store {
    backend: Rc<dyn Persist>,
    /// Names the storage in error messages (a file path, or e.g. `browser localStorage`).
    label: PathBuf,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("label", &self.label).finish()
    }
}

impl Store {
    const FILE: &'static str = "state.json";

    /// A JSON file in `dir`, creating the directory when missing.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        let dir = dir.as_ref();
        fs::create_dir_all(dir).map_err(|source| StoreError::Io {
            path: dir.into(),
            source,
        })?;
        let path = dir.join(Self::FILE);
        Ok(Self::with_backend(FileBackend { path: path.clone() }, path))
    }

    /// Any storage. `label` only names it in error messages.
    pub fn with_backend(backend: impl Persist + 'static, label: impl Into<PathBuf>) -> Self {
        Self {
            backend: Rc::new(backend),
            label: label.into(),
        }
    }

    /// Where the state lives (a file path for the file backend).
    pub fn path(&self) -> &Path {
        &self.label
    }

    /// The saved state, or the default on first run.
    pub fn load(&self) -> Result<AppState, StoreError> {
        match self.backend.read().map_err(|source| StoreError::Io {
            path: self.label.clone(),
            source,
        })? {
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|source| StoreError::Corrupt {
                path: self.label.clone(),
                source,
            }),
            None => Ok(AppState::default()),
        }
    }

    pub fn save(&self, state: &AppState) -> Result<(), StoreError> {
        let json = serde_json::to_vec_pretty(state).expect("AppState always serializes");
        self.backend.write(&json).map_err(|source| StoreError::Io {
            path: self.label.clone(),
            source,
        })
    }

    /// Counts this start-up and returns the state to show.
    pub fn record_launch(&self) -> Result<AppState, StoreError> {
        let mut state = self.load()?;
        state.launches += 1;
        self.save(&state)?;
        Ok(state)
    }
}

/// Proves the build works end to end without opening a window: opens the store, writes, reads back.
/// Release scripts run this on the packaged executable (`<bin> --self-check <dir>`).
pub fn self_check(dir: impl AsRef<Path>) -> Result<AppState, StoreError> {
    let store = Store::open(dir)?;
    let state = store.record_launch()?;
    assert_eq!(store.load()?, state, "state did not round-trip");
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_run_is_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            Store::open(dir.path()).unwrap().load().unwrap(),
            AppState::default()
        );
    }

    #[test]
    fn state_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let state = AppState {
            launches: 3,
            note: "olá".into(),
            recordings: vec![Recording {
                id: "1000".into(),
                file_name: "1000.wav".into(),
                started_at_unix_ms: 1_000,
                duration_ms: 2_500,
            }],
        };
        store.save(&state).unwrap();
        assert_eq!(store.load().unwrap(), state);
    }

    #[test]
    fn state_saved_before_recordings_existed_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        fs::write(store.path(), r#"{"launches": 4, "note": "old"}"#).unwrap();
        let state = store.load().unwrap();
        assert_eq!(state.launches, 4);
        assert!(state.recordings.is_empty());
    }

    #[test]
    fn launches_accumulate() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.record_launch().unwrap();
        assert_eq!(store.record_launch().unwrap().launches, 2);
    }

    #[test]
    fn corrupt_file_is_reported_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        fs::write(store.path(), "{nope").unwrap();
        assert!(matches!(store.load(), Err(StoreError::Corrupt { .. })));
    }

    #[test]
    fn memory_backend_round_trips() {
        let store = Store::with_backend(MemoryBackend::default(), "memory");
        assert_eq!(store.record_launch().unwrap().launches, 1);
        assert_eq!(store.record_launch().unwrap().launches, 2);
    }

    #[test]
    fn self_check_passes() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(self_check(dir.path()).unwrap().launches, 1);
    }
}
