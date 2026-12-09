// SPDX-License-Identifier: GPL-3.0-or-later
//! The Slint UI and the entry points for each platform. Logic belongs in `meeting-scribe-core`;
//! this crate only wires it to widgets.

use meeting_scribe_core::{AppState, Store};
use slint::ComponentHandle;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

slint::include_modules!();

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Store(#[from] meeting_scribe_core::StoreError),
    #[error("UI error: {0}")]
    Ui(String),
}

/// Builds the window, bound to the data stored in `data_dir`. Separate from [`run`] so tests can
/// drive it with a headless backend.
#[cfg(not(target_arch = "wasm32"))]
pub fn build_window(data_dir: PathBuf) -> Result<MainWindow, Error> {
    build_window_with(Store::open(data_dir)?)
}

/// Builds the window on any [`Store`]: the one place UI and logic are wired together.
pub fn build_window_with(store: Store) -> Result<MainWindow, Error> {
    let state = store.record_launch()?;
    let ui = MainWindow::new().map_err(|e| Error::Ui(e.to_string()))?;
    ui.set_launches(i32::try_from(state.launches).unwrap_or(i32::MAX));
    ui.set_note(state.note.clone().into());

    let weak = ui.as_weak();
    ui.on_save(move |note| {
        let result = store.save(&AppState {
            note: note.to_string(),
            ..store.load().unwrap_or_default()
        });
        if let Some(ui) = weak.upgrade() {
            ui.set_status(match result {
                Ok(()) => "Saved".into(),
                Err(error) => format!("Could not save: {error}").into(),
            });
        }
    });
    Ok(ui)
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
