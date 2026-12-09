// SPDX-License-Identifier: GPL-3.0-or-later
//! Headless UI tests: run the real window against Slint's testing backend (no display, no
//! microphone needed; recording uses a fake recorder).
#![cfg(not(any(target_os = "android", target_os = "ios")))]

use std::path::Path;
use std::time::Duration;

use meeting_scribe_core::{AppState, Recorder, RecorderError, Recording, Store};
use slint::{ComponentHandle, Model};

#[test]
fn saving_a_note_persists_it() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = tempfile::tempdir().unwrap();

    let ui = meeting_scribe_ui::build_window(dir.path().into()).unwrap();
    assert_eq!(ui.get_launches(), 1);
    ui.invoke_save("hello".into());
    assert_eq!(ui.get_status(), "Saved");
    drop(ui);

    let ui = meeting_scribe_ui::build_window(dir.path().into()).unwrap();
    assert_eq!(ui.get_launches(), 2);
    assert_eq!(ui.get_note(), "hello");
}

/// Pretends to record: `start` can be told to fail, `stop` reports a fixed length.
struct FakeRecorder {
    start_error: Option<fn() -> RecorderError>,
}

impl Recorder for FakeRecorder {
    fn start(&mut self, _path: &Path) -> Result<(), RecorderError> {
        self.start_error.map_or(Ok(()), |make| Err(make()))
    }

    fn stop(&mut self) -> Result<Duration, RecorderError> {
        Ok(Duration::from_secs(125))
    }
}

thread_local! {
    /// The testing backend can be installed once per thread, but a test may open several windows.
    static BACKEND: () = i_slint_backend_testing::init_no_event_loop();
}

fn window(dir: &Path, recorder: FakeRecorder) -> (meeting_scribe_ui::MainWindow, Store) {
    BACKEND.with(|()| {});
    let store = Store::open(dir).unwrap();
    let ui = meeting_scribe_ui::build_window_with(store.clone(), recorder, dir.join("recordings"))
        .unwrap();
    (ui, store)
}

#[test]
fn record_then_stop_lists_and_saves_the_recording() {
    let dir = tempfile::tempdir().unwrap();
    let (ui, store) = window(dir.path(), FakeRecorder { start_error: None });
    assert!(!ui.get_recording());
    assert_eq!(ui.get_recordings().row_count(), 0);

    ui.invoke_toggle_recording();
    assert!(ui.get_recording());
    assert_eq!(ui.get_elapsed(), "00:00");

    ui.invoke_toggle_recording();
    assert!(!ui.get_recording());
    assert_eq!(ui.get_status(), "Saved recording (02:05)");
    assert_eq!(ui.get_recordings().row_count(), 1);
    assert_eq!(ui.get_recordings().row_data(0).unwrap().detail, "02:05");

    let saved = store.load().unwrap().recordings;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].duration_ms, 125_000);
}

#[test]
fn newest_recording_is_listed_first_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let old = |id: &str, secs: u64| Recording {
        id: id.into(),
        file_name: format!("{id}.wav"),
        started_at_unix_ms: 1_700_000_000_000,
        duration_ms: secs * 1000,
    };
    store
        .save(&AppState {
            recordings: vec![old("a", 10), old("b", 20)],
            ..AppState::default()
        })
        .unwrap();

    let (ui, _) = window(dir.path(), FakeRecorder { start_error: None });
    let rows = ui.get_recordings();
    assert_eq!(rows.row_count(), 2);
    assert_eq!(rows.row_data(0).unwrap().detail, "00:20"); // "b" is newer, so it is first
    assert_eq!(rows.row_data(1).unwrap().detail, "00:10");

    ui.invoke_toggle_recording();
    ui.invoke_toggle_recording();
    assert_eq!(ui.get_recordings().row_count(), 3);
    assert_eq!(ui.get_recordings().row_data(0).unwrap().detail, "02:05"); // the new one on top
    drop(ui);

    let (ui, _) = window(dir.path(), FakeRecorder { start_error: None });
    assert_eq!(ui.get_recordings().row_count(), 3);
}

#[test]
fn a_failed_start_shows_why_and_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (ui, store) = window(
        dir.path(),
        FakeRecorder {
            start_error: Some(|| RecorderError::PermissionDenied),
        },
    );
    ui.invoke_toggle_recording();
    assert!(!ui.get_recording());
    assert!(ui.get_status().contains("denied"), "{}", ui.get_status());
    assert_eq!(ui.get_recordings().row_count(), 0);
    assert!(store.load().unwrap().recordings.is_empty());

    // Pressing again retries instead of being stuck.
    ui.invoke_toggle_recording();
    assert!(ui.get_status().contains("denied"));
}

#[test]
fn no_microphone_gets_a_helpful_message() {
    let dir = tempfile::tempdir().unwrap();
    let (ui, _) = window(
        dir.path(),
        FakeRecorder {
            start_error: Some(|| RecorderError::NoInputDevice),
        },
    );
    ui.invoke_toggle_recording();
    assert!(ui.get_status().contains("No microphone"));
}

#[test]
fn closing_the_window_while_recording_saves_the_recording() {
    let dir = tempfile::tempdir().unwrap();
    let (ui, store) = window(dir.path(), FakeRecorder { start_error: None });
    ui.invoke_toggle_recording();
    assert!(ui.get_recording());

    ui.window()
        .dispatch_event(slint::platform::WindowEvent::CloseRequested);
    assert_eq!(store.load().unwrap().recordings.len(), 1);
}
