// SPDX-License-Identifier: GPL-3.0-or-later
//! Connects a [`RecordingSession`] and a [`Player`] to the window: the Record/Stop button, the
//! running timer, the list of past recordings with their Play buttons, and the messages. The session decides what is allowed; this module
//! only reflects its answers on screen and saves finished recordings.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{Local, TimeZone};
use meeting_scribe_core::{
    Player, Recorder, RecorderError, Recording, RecordingError, RecordingSession, RecordingState,
    Store, StoreError, format_clock,
};
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel, Weak,
};

use crate::{MainWindow, RecordingRow};

/// How often the on-screen timer refreshes. Four times a second keeps it from visibly lagging.
const TICK: Duration = Duration::from_millis(250);
/// How often the playback progress bar refreshes.
const PLAY_TICK: Duration = Duration::from_millis(100);

struct Controller<R, P> {
    ui: Weak<MainWindow>,
    store: Store,
    session: RefCell<RecordingSession<R>>,
    player: RefCell<P>,
    /// Where the audio files are.
    dir: PathBuf,
    /// Every recording, oldest first, to find the file behind a row.
    recordings: RefCell<Vec<Recording>>,
    /// Newest first, so the latest recording is at the top.
    rows: Rc<VecModel<RecordingRow>>,
    /// The recording being played, if any.
    playing: RefCell<Option<String>>,
    timer: Timer,
    play_timer: Timer,
}

/// Hooks the recording and playback controls of `ui` up to `recorder` and `player`, saving audio
/// under `dir` and listing `existing` recordings.
pub(crate) fn wire<R: Recorder + 'static, P: Player + 'static>(
    ui: &MainWindow,
    store: Store,
    recorder: R,
    player: P,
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
        session: RefCell::new(RecordingSession::new(recorder, dir.clone())),
        player: RefCell::new(player),
        dir,
        recordings: RefCell::new(existing.to_vec()),
        rows,
        playing: RefCell::new(None),
        timer: Timer::default(),
        play_timer: Timer::default(),
    });

    let this = Rc::clone(&controller);
    ui.on_toggle_recording(move || this.toggle());
    let this = Rc::clone(&controller);
    ui.on_toggle_play(move |id| this.toggle_play(id.as_str()));

    // Closing the window mid-recording keeps what was captured instead of leaving an unlisted file.
    let this = controller;
    ui.window().on_close_requested(move || {
        this.stop_playback();
        if this.is_recording() {
            this.stop();
        }
        CloseRequestResponse::HideWindow
    });
}

impl<R: Recorder + 'static, P: Player + 'static> Controller<R, P> {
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
        // The microphone would hear the speakers, and some headsets change mode when it opens.
        self.stop_playback();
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
        state.recordings.push(recording.clone());
        self.recordings.borrow_mut().push(recording);
        self.store.save(&state)
    }

    fn toggle_play(self: &Rc<Self>, id: &str) {
        let was_playing_this = self.playing.borrow().as_deref() == Some(id);
        self.stop_playback();
        if was_playing_this {
            return;
        }
        let Some(recording) = self
            .recordings
            .borrow()
            .iter()
            .find(|r| r.id == id)
            .cloned()
        else {
            return;
        };
        let result = self.player.borrow_mut().play(&recording.path(&self.dir));
        match result {
            Ok(()) => {
                *self.playing.borrow_mut() = Some(id.to_owned());
                self.show_progress(&recording);
                let weak = Rc::downgrade(self);
                self.play_timer
                    .start(TimerMode::Repeated, PLAY_TICK, move || {
                        if let Some(controller) = weak.upgrade() {
                            controller.playback_tick();
                        }
                    });
            }
            Err(error) => {
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_status(format!("Could not play: {error}").into());
                }
            }
        }
    }

    /// Stops playback and puts the row back to its resting look.
    fn stop_playback(&self) {
        self.play_timer.stop();
        self.player.borrow_mut().stop();
        let Some(id) = self.playing.borrow_mut().take() else {
            return;
        };
        let found = self
            .recordings
            .borrow()
            .iter()
            .find(|r| r.id == id)
            .cloned();
        if let (Some(recording), Some(index)) = (found, self.row_index(&id)) {
            self.rows.set_row_data(index, row(&recording));
        }
    }

    fn row_index(&self, id: &str) -> Option<usize> {
        (0..self.rows.row_count()).find(|&i| self.rows.row_data(i).is_some_and(|r| r.id == id))
    }

    /// Shows how far playback of `recording` has got.
    fn show_progress(&self, recording: &Recording) {
        let Some(index) = self.row_index(&recording.id) else {
            return;
        };
        let position = u64::try_from(self.player.borrow().position().as_millis())
            .unwrap_or(u64::MAX)
            .min(recording.duration_ms);
        let mut shown = row(recording);
        shown.playing = true;
        shown.progress = if recording.duration_ms == 0 {
            0.0
        } else {
            position as f32 / recording.duration_ms as f32
        };
        shown.detail = format!(
            "{} / {}",
            format_clock(position),
            format_clock(recording.duration_ms)
        )
        .into();
        self.rows.set_row_data(index, shown);
    }

    /// Called by the playback timer: refresh the progress bar, or reset the row when the audio
    /// has ended.
    fn playback_tick(&self) {
        let Some(id) = self.playing.borrow().clone() else {
            self.play_timer.stop();
            return;
        };
        if !self.player.borrow().is_playing() {
            self.stop_playback();
            return;
        }
        let found = self
            .recordings
            .borrow()
            .iter()
            .find(|r| r.id == id)
            .cloned();
        if let Some(recording) = found {
            self.show_progress(&recording);
        }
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
        id: recording.id.clone().into(),
        title: title.into(),
        detail: format_clock(recording.duration_ms).into(),
        playing: false,
        progress: 0.0,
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
