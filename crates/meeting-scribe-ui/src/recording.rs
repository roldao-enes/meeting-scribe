// SPDX-License-Identifier: GPL-3.0-or-later
//! Connects a [`RecordingSession`] to the window: the Record/Stop button, the running timer, the
//! list of past recordings and the messages. The session decides what is allowed; this module
//! only reflects its answers on screen and saves finished recordings.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{Local, TimeZone};
use meeting_scribe_core::{
    Recorder, RecorderError, Recording, RecordingError, RecordingSession, RecordingState, Store,
    StoreError, format_clock,
};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};

use crate::{MainWindow, RecordingRow};

/// How often the on-screen timer refreshes. Four times a second keeps it from visibly lagging.
const TICK: Duration = Duration::from_millis(250);

struct Controller<R> {
    ui: Weak<MainWindow>,
    store: Store,
    session: RefCell<RecordingSession<R>>,
    /// Newest first, so the latest recording is at the top.
    rows: Rc<VecModel<RecordingRow>>,
    timer: Timer,
}

/// Hooks the recording controls of `ui` up to `recorder`, saving audio under `dir` and listing
/// `existing` recordings.
pub(crate) fn wire<R: Recorder + 'static>(
    ui: &MainWindow,
    store: Store,
    recorder: R,
    dir: PathBuf,
    existing: &[Recording],
) {
    let rows = Rc::new(VecModel::from(
        existing.iter().rev().map(row).collect::<Vec<_>>(),
    ));
    ui.set_recordings(ModelRc::from(Rc::clone(&rows)));

    let controller = Rc::new(Controller {
        ui: ui.as_weak(),
        store,
        session: RefCell::new(RecordingSession::new(recorder, dir)),
        rows,
        timer: Timer::default(),
    });

    let this = Rc::clone(&controller);
    ui.on_toggle_recording(move || this.toggle());

    // Closing the window mid-recording keeps what was captured instead of leaving an unlisted file.
    let this = controller;
    ui.window().on_close_requested(move || {
        if this.is_recording() {
            this.stop();
        }
        CloseRequestResponse::HideWindow
    });
}

impl<R: Recorder + 'static> Controller<R> {
    fn is_recording(&self) -> bool {
        matches!(
            self.session.borrow().state(),
            RecordingState::Recording { .. }
        )
    }

    fn toggle(&self) {
        if self.is_recording() {
            self.stop();
        } else {
            self.start();
        }
    }

    fn start(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let started_at = now_unix_ms();
        match self.session.borrow_mut().start(started_at) {
            Ok(()) => {
                ui.set_status("".into());
                ui.set_elapsed(format_clock(0).into());
                ui.set_recording(true);
                let weak = self.ui.clone();
                self.timer.start(TimerMode::Repeated, TICK, move || {
                    if let Some(ui) = weak.upgrade() {
                        let elapsed = now_unix_ms().saturating_sub(started_at);
                        ui.set_elapsed(format_clock(elapsed).into());
                    }
                });
            }
            Err(error) => ui.set_status(describe(&error).into()),
        }
    }

    fn stop(&self) {
        self.timer.stop();
        let result = self.session.borrow_mut().stop();
        let message = match result {
            Ok(recording) => {
                let clock = format_clock(recording.duration_ms);
                self.rows.insert(0, row(&recording));
                match self.save(recording) {
                    Ok(()) => format!("Saved recording ({clock})"),
                    Err(error) => format!(
                        "Recorded {clock}, but the list could not be saved, so it may be missing \
                         next time: {error}"
                    ),
                }
            }
            Err(error) => describe(&error),
        };
        if let Some(ui) = self.ui.upgrade() {
            ui.set_recording(false);
            ui.set_status(message.into());
        }
    }

    fn save(&self, recording: Recording) -> Result<(), StoreError> {
        let mut state = self.store.load()?;
        state.recordings.push(recording);
        self.store.save(&state)
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn row(recording: &Recording) -> RecordingRow {
    let title = i64::try_from(recording.started_at_unix_ms)
        .ok()
        .and_then(|ms| Local.timestamp_millis_opt(ms).single())
        .map_or_else(
            || "Recording".to_owned(),
            |time| time.format("%b %-d, %H:%M").to_string(),
        );
    RecordingRow {
        title: title.into(),
        detail: format_clock(recording.duration_ms).into(),
    }
}

/// What to tell the user. The two failures people can fix themselves get a hint.
fn describe(error: &RecordingError) -> String {
    match error {
        RecordingError::Recorder(RecorderError::PermissionDenied) => {
            "Microphone access was denied. Allow it for Meeting Scribe in your system's privacy \
             settings, then try again."
                .to_owned()
        }
        RecordingError::Recorder(RecorderError::NoInputDevice) => {
            "No microphone found. Connect one and try again.".to_owned()
        }
        other => format!("Recording failed: {other}"),
    }
}
