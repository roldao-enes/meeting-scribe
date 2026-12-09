// SPDX-License-Identifier: GPL-3.0-or-later
//! The Slint UI and the entry points for each platform. Logic belongs in `meeting-scribe-core`;
//! this crate only wires it to widgets.

use meeting_scribe_core::{Player, Recorder, Store, Transcriber};
use slint::ComponentHandle;
use std::path::PathBuf;

mod recording;

slint::include_modules!();

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Store(#[from] meeting_scribe_core::StoreError),
    #[error("UI error: {0}")]
    Ui(String),
}

/// Builds the window, bound to the data stored in `data_dir`, using this platform's microphone.
/// Separate from [`run`] so tests can drive it with a headless backend.
#[cfg(not(target_arch = "wasm32"))]
pub fn build_window(data_dir: PathBuf) -> Result<MainWindow, Error> {
    let recordings = data_dir.join("recordings");
    build_window_with(
        Store::open(&data_dir)?,
        default_recorder(),
        default_player(),
        default_transcriber(data_dir.join("models")),
        recordings,
    )
}

/// Builds the window on any [`Store`], [`Recorder`], [`Player`] and [`Transcriber`], keeping audio
/// files and transcripts in `recordings_dir`: the one place UI and logic are wired together.
pub fn build_window_with(
    store: Store,
    recorder: impl Recorder + 'static,
    player: impl Player + 'static,
    transcriber: impl Transcriber,
    recordings_dir: impl Into<PathBuf>,
) -> Result<MainWindow, Error> {
    let state = store.record_launch()?;
    let ui = MainWindow::new().map_err(|e| Error::Ui(e.to_string()))?;
    recording::wire(
        &ui,
        store,
        recorder,
        player,
        transcriber,
        recordings_dir.into(),
        &state.recordings,
    );
    Ok(ui)
}

/// The microphone recorder for this platform.
#[cfg(not(any(target_os = "android", target_os = "ios", target_arch = "wasm32")))]
fn default_recorder() -> impl Recorder + 'static {
    meeting_scribe_audio::CpalRecorder::new()
}

/// The on-device speech engine; it downloads its model into `models_dir` on first use.
#[cfg(not(any(target_os = "android", target_os = "ios", target_arch = "wasm32")))]
fn default_transcriber(models_dir: PathBuf) -> impl Transcriber {
    meeting_scribe_stt::SherpaTranscriber::new(models_dir)
}

/// Android and iOS have no speech engine wired up yet.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn default_transcriber(_models_dir: PathBuf) -> impl Transcriber {
    use meeting_scribe_core::{Progress, TranscribeError, TranscriptSegment};
    struct Unavailable;
    impl Transcriber for Unavailable {
        fn transcribe(
            &mut self,
            _: &std::path::Path,
            _: &mut dyn FnMut(Progress) -> bool,
        ) -> Result<Vec<TranscriptSegment>, TranscribeError> {
            Err(TranscribeError::Failed(
                "transcription is not available on this platform yet".into(),
            ))
        }
    }
    Unavailable
}

/// The speakers for this platform.
#[cfg(not(any(target_os = "android", target_os = "ios", target_arch = "wasm32")))]
fn default_player() -> impl Player + 'static {
    meeting_scribe_audio::CpalPlayer::new()
}

/// Android and iOS have no audio output plumbing yet either.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn default_player() -> impl Player + 'static {
    struct Unavailable;
    impl Player for Unavailable {
        fn play(&mut self, _: &std::path::Path) -> Result<(), meeting_scribe_core::PlayerError> {
            Err(meeting_scribe_core::PlayerError::Failed(
                "playback is not available on this platform yet".into(),
            ))
        }
        fn stop(&mut self) {}
        fn is_playing(&self) -> bool {
            false
        }
        fn position(&self) -> std::time::Duration {
            std::time::Duration::ZERO
        }
    }
    Unavailable
}

/// Android and iOS need their own permission prompt and audio plumbing, which does not exist yet.
/// Until it does, the window works but pressing Record explains why nothing happens.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn default_recorder() -> impl Recorder + 'static {
    struct Unavailable;
    impl Recorder for Unavailable {
        fn start(&mut self, _: &std::path::Path) -> Result<(), meeting_scribe_core::RecorderError> {
            Err(meeting_scribe_core::RecorderError::Failed(
                "recording is not available on this platform yet".into(),
            ))
        }
        fn stop(&mut self) -> Result<std::time::Duration, meeting_scribe_core::RecorderError> {
            Err(meeting_scribe_core::RecorderError::Failed(
                "not recording".into(),
            ))
        }
    }
    Unavailable
}

#[cfg(not(target_arch = "wasm32"))]
fn run(data_dir: PathBuf) -> Result<(), Error> {
    build_window(data_dir)?
        .run()
        .map_err(|e| Error::Ui(e.to_string()))
}

/// Where the desktop app keeps its data. `MEETING_SCRIBE_DATA_DIR` overrides it (handy for trying a
/// package without touching real data, and for tests).
#[cfg(not(any(target_os = "android", target_os = "ios", target_arch = "wasm32")))]
pub fn desktop_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("MEETING_SCRIBE_DATA_DIR") {
        return dir.into();
    }
    directories::ProjectDirs::from("app", "meetingscribe", "meeting-scribe")
        .map(|dirs| dirs.data_dir().to_owned())
        .unwrap_or_else(|| std::env::temp_dir().join("meeting-scribe"))
}

#[cfg(not(any(target_os = "android", target_os = "ios", target_arch = "wasm32")))]
pub fn run_desktop() -> Result<(), Error> {
    run(desktop_data_dir())
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub fn android_main(app: slint::android::AndroidApp) {
    let dir = app
        .internal_data_path()
        .expect("Android private data directory unavailable");
    slint::android::init(app).expect("Slint Android backend failed");
    run(dir).expect("app failed");
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn meeting_scribe_ios_main() {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .expect("iOS HOME unavailable");
    run(home.join("Documents")).expect("app failed");
}
