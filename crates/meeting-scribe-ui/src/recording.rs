// SPDX-License-Identifier: GPL-3.0-or-later
//! Connects a [`RecordingSession`], a [`Player`] and a [`TranscriptionService`] to the window: the
//! Record/Stop button, the running timer, the list of past recordings with their Play and
//! Transcribe buttons, and the messages. The core types decide what is allowed; this module only
//! reflects their answers on screen and saves finished recordings.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{Local, TimeZone};
use meeting_scribe_core::{
    Player, Progress, Recorder, RecorderError, Recording, RecordingError, RecordingSession,
    RecordingState, Store, StoreError, TranscribeError, Transcriber, TranscriptionEvent,
    TranscriptionService, format_clock, load_transcript, transcript_path,
};
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel, Weak,
};

use crate::{MainWindow, RecordingRow};

/// How often the on-screen timer refreshes. Four times a second keeps it from visibly lagging.
const TICK: Duration = Duration::from_millis(250);
/// How often the playback progress bar refreshes.
const PLAY_TICK: Duration = Duration::from_millis(100);
/// How often the UI asks the transcription worker what it has done.
const WORK_TICK: Duration = Duration::from_millis(150);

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
    /// Runs transcriptions on a worker thread, one at a time.
    service: RefCell<TranscriptionService>,
    /// Ids whose transcript file exists.
    transcribed: RefCell<HashSet<String>>,
    /// The running transcription: id -> (what it is doing, 0..1).
    work: RefCell<HashMap<String, (String, f32)>>,
    /// The recording whose transcript is open.
    expanded: RefCell<Option<String>>,
    timer: Timer,
    play_timer: Timer,
    work_timer: Timer,
}

/// Hooks the recording, playback and transcription controls of `ui` up to `recorder`, `player` and
/// `transcriber`, saving audio and transcripts under `dir` and listing `existing` recordings.
pub(crate) fn wire<R: Recorder + 'static, P: Player + 'static>(
    ui: &MainWindow,
    store: Store,
    recorder: R,
    player: P,
    transcriber: impl Transcriber,
    dir: PathBuf,
    existing: &[Recording],
) {
    let transcribed: HashSet<String> = existing
        .iter()
        .filter(|r| transcript_path(&dir, r).exists())
        .map(|r| r.id.clone())
        .collect();
    let rows = Rc::new(VecModel::from(
        existing
            .iter()
            .rev()
            .map(|r| {
                let mut shown = row(r);
                shown.phase = if transcribed.contains(&r.id) { 2 } else { 0 };
                shown
            })
            .collect::<Vec<_>>(),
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
        service: RefCell::new(TranscriptionService::new(transcriber)),
        transcribed: RefCell::new(transcribed),
        work: RefCell::new(HashMap::new()),
        expanded: RefCell::new(None),
        timer: Timer::default(),
        play_timer: Timer::default(),
        work_timer: Timer::default(),
    });

    let this = Rc::clone(&controller);
    ui.on_toggle_recording(move || this.toggle());
    let this = Rc::clone(&controller);
    ui.on_toggle_play(move |id| this.toggle_play(id.as_str()));
    let this = Rc::clone(&controller);
    ui.on_transcribe(move |id| this.transcribe(id.as_str()));
    let this = Rc::clone(&controller);
    ui.on_cancel_transcribe(move |id| this.cancel_transcribe(id.as_str()));
    let this = Rc::clone(&controller);
    ui.on_toggle_transcript(move |id| this.toggle_transcript(id.as_str()));
    let this = Rc::clone(&controller);
    ui.on_open_transcript(move |id| this.open_transcript(id.as_str()));
    let this = Rc::clone(&controller);
    ui.on_delete_recording(move |id| this.delete(id.as_str()));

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
                self.refresh(id);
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
        self.refresh(&id);
    }

    fn row_index(&self, id: &str) -> Option<usize> {
        (0..self.rows.row_count()).find(|&i| self.rows.row_data(i).is_some_and(|r| r.id == id))
    }

    fn find(&self, id: &str) -> Option<Recording> {
        self.recordings
            .borrow()
            .iter()
            .find(|r| r.id == id)
            .cloned()
    }

    /// Redraws one row from the current playback and transcription state.
    fn refresh(&self, id: &str) {
        if let (Some(recording), Some(index)) = (self.find(id), self.row_index(id)) {
            self.rows.set_row_data(index, self.render(&recording));
        }
    }

    fn render(&self, recording: &Recording) -> RecordingRow {
        let mut shown = row(recording);
        if self.playing.borrow().as_deref() == Some(recording.id.as_str()) {
            let position = u64::try_from(self.player.borrow().position().as_millis())
                .unwrap_or(u64::MAX)
                .min(recording.duration_ms);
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
        }
        if let Some((text, fraction)) = self.work.borrow().get(&recording.id) {
            shown.phase = 1;
            shown.work_progress = *fraction;
            if !shown.playing {
                shown.detail = text.as_str().into();
            }
        } else if self.transcribed.borrow().contains(&recording.id) {
            shown.phase = 2;
            if self.expanded.borrow().as_deref() == Some(recording.id.as_str()) {
                shown.expanded = true;
                shown.transcript = self.transcript_text(recording).into();
            }
        }
        shown
    }

    fn transcript_text(&self, recording: &Recording) -> String {
        match load_transcript(&transcript_path(&self.dir, recording)) {
            Ok(t) if t.segments.is_empty() => "No speech was detected.".to_owned(),
            Ok(t) => t.to_text(),
            Err(error) => format!("Could not read the transcript: {error}"),
        }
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
        self.refresh(&id);
    }

    fn set_status(&self, message: String) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_status(message.into());
        }
    }

    fn transcribe(self: &Rc<Self>, id: &str) {
        let Some(recording) = self.find(id) else {
            return;
        };
        let submitted = self.service.borrow_mut().submit(
            id,
            recording.path(&self.dir),
            transcript_path(&self.dir, &recording),
        );
        if submitted.is_err() {
            self.set_status("Another recording is already being transcribed.".into());
            return;
        }
        self.work
            .borrow_mut()
            .insert(id.to_owned(), ("Preparing…".to_owned(), 0.0));
        self.set_status(String::new());
        if let Some(ui) = self.ui.upgrade() {
            ui.set_can_transcribe(false);
        }
        self.refresh(id);
        let weak = Rc::downgrade(self);
        self.work_timer
            .start(TimerMode::Repeated, WORK_TICK, move || {
                if let Some(controller) = weak.upgrade() {
                    controller.work_tick();
                }
            });
    }

    fn cancel_transcribe(&self, id: &str) {
        self.service.borrow().cancel();
        if let Some(entry) = self.work.borrow_mut().get_mut(id) {
            entry.0 = "Cancelling…".to_owned();
        }
        self.refresh(id);
    }

    fn toggle_transcript(&self, id: &str) {
        let previous = {
            let mut open = self.expanded.borrow_mut();
            let previous = open.take();
            if previous.as_deref() != Some(id) {
                *open = Some(id.to_owned());
            }
            previous
        };
        if let Some(previous) = previous {
            self.refresh(&previous);
        }
        self.refresh(id);
    }

    /// Opens the transcript file with whatever the OS uses for it.
    fn open_transcript(&self, id: &str) {
        let Some(recording) = self.find(id) else {
            return;
        };
        let path = transcript_path(&self.dir, &recording);
        if let Err(error) = open_with_os(&path) {
            self.set_status(format!("Could not open the transcript: {error}"));
        }
    }

    /// Deletes a recording together with its transcript.
    fn delete(&self, id: &str) {
        if self.work.borrow().contains_key(id) {
            self.set_status("Cancel the transcription before deleting this recording.".into());
            return;
        }
        let Some(recording) = self.find(id) else {
            return;
        };
        if self.playing.borrow().as_deref() == Some(id) {
            self.stop_playback();
        }
        // Drop it from the saved list first: a leftover file is harmless, a listed recording whose
        // audio is gone is not.
        let saved = self.store.load().and_then(|mut state| {
            state.recordings.retain(|r| r.id != id);
            self.store.save(&state)
        });
        if let Err(error) = saved {
            self.set_status(format!("Could not delete the recording: {error}"));
            return;
        }
        let mut failed = false;
        for path in [
            recording.path(&self.dir),
            transcript_path(&self.dir, &recording),
        ] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => failed = true,
            }
        }
        self.recordings.borrow_mut().retain(|r| r.id != id);
        self.transcribed.borrow_mut().remove(id);
        if self.expanded.borrow().as_deref() == Some(id) {
            *self.expanded.borrow_mut() = None;
        }
        if let Some(index) = self.row_index(id) {
            self.rows.remove(index);
        }
        self.set_status(if failed {
            "Deleted, but some files could not be removed.".into()
        } else {
            "Recording deleted.".into()
        });
    }

    /// Called by the work timer: show what the worker reported since last time.
    fn work_tick(&self) {
        let events = self.service.borrow_mut().poll();
        for event in events {
            match event {
                TranscriptionEvent::Progress { id, progress } => {
                    let (text, fraction) = describe_progress(progress);
                    // A late event for a job that already ended must not bring its bar back.
                    if let Some(entry) = self.work.borrow_mut().get_mut(&id)
                        && entry.0 != "Cancelling…"
                    {
                        *entry = (text, fraction);
                    }
                    self.refresh(&id);
                }
                TranscriptionEvent::Finished { id, result } => {
                    self.work.borrow_mut().remove(&id);
                    match result {
                        Ok(()) => {
                            self.transcribed.borrow_mut().insert(id.clone());
                            // Show it straight away: that is what the click was for.
                            *self.expanded.borrow_mut() = Some(id.clone());
                            self.set_status("Transcript ready.".into());
                        }
                        Err(TranscribeError::Cancelled) => {
                            self.set_status("Transcription cancelled.".into());
                        }
                        Err(error) => self.set_status(format!("Transcription failed: {error}")),
                    }
                    self.refresh(&id);
                    if let Some(ui) = self.ui.upgrade() {
                        ui.set_can_transcribe(true);
                    }
                }
            }
        }
        if self.service.borrow().active().is_none() {
            self.work_timer.stop();
        }
    }
}

/// Opens `path` in the default application of this OS.
fn open_with_os(path: &std::path::Path) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut command = Command::new("xdg-open");
    command
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}

fn describe_progress(progress: Progress) -> (String, f32) {
    match progress {
        Progress::PreparingModel(f) if f <= 0.0 => ("Preparing…".to_owned(), 0.0),
        Progress::PreparingModel(f) => (
            format!("Downloading the speech model… {:.0}%", f * 100.0),
            f,
        ),
        Progress::Transcribing(f) => (format!("Transcribing… {:.0}%", f * 100.0), f),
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
        phase: 0,
        work_progress: 0.0,
        expanded: false,
        transcript: "".into(),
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
