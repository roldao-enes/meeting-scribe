// SPDX-License-Identifier: GPL-3.0-or-later
//! Headless UI tests: run the real window against Slint's testing backend (no display, no
//! microphone needed; recording uses a fake recorder).
#![cfg(not(any(target_os = "android", target_os = "ios")))]

use std::path::Path;
use std::time::Duration;

use std::cell::RefCell;
use std::rc::Rc;

use meeting_scribe_core::{
    AppState, Player, PlayerError, Progress, Recorder, RecorderError, Recording, Store,
    TranscribeError, Transcriber, TranscriptSegment, load_transcript,
};
use slint::{ComponentHandle, Model};

#[test]
fn launches_are_counted_across_restarts() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = tempfile::tempdir().unwrap();

    drop(meeting_scribe_ui::build_window(dir.path().into()).unwrap());
    drop(meeting_scribe_ui::build_window(dir.path().into()).unwrap());
    assert_eq!(Store::open(dir.path()).unwrap().load().unwrap().launches, 2);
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

/// What a [`FakePlayer`] was asked to do, shared with the test.
#[derive(Default)]
struct PlayerLog {
    played: Vec<std::path::PathBuf>,
    playing: bool,
    fail: bool,
}

#[derive(Clone, Default)]
struct FakePlayer(Rc<RefCell<PlayerLog>>);

impl Player for FakePlayer {
    fn play(&mut self, path: &Path) -> Result<(), PlayerError> {
        let mut log = self.0.borrow_mut();
        if log.fail {
            return Err(PlayerError::NoOutputDevice);
        }
        log.played.push(path.to_owned());
        log.playing = true;
        Ok(())
    }
    fn stop(&mut self) {
        self.0.borrow_mut().playing = false;
    }
    fn is_playing(&self) -> bool {
        self.0.borrow().playing
    }
    fn position(&self) -> Duration {
        Duration::from_secs(5)
    }
}

/// Pretends to transcribe: says one line, fails, or keeps going until cancelled.
#[derive(Clone, Copy)]
enum FakeTranscriber {
    Says(&'static str),
    Fails,
    UntilCancelled,
}

impl Transcriber for FakeTranscriber {
    fn transcribe(
        &mut self,
        _audio: &Path,
        progress: &mut dyn FnMut(Progress) -> bool,
    ) -> Result<Vec<TranscriptSegment>, TranscribeError> {
        match *self {
            Self::Says(text) => {
                progress(Progress::Transcribing(0.5));
                Ok(vec![TranscriptSegment {
                    start_ms: 3_000,
                    end_ms: 4_000,
                    text: text.into(),
                }])
            }
            Self::Fails => Err(TranscribeError::Model("no network".into())),
            Self::UntilCancelled => loop {
                if !progress(Progress::PreparingModel(0.25)) {
                    return Err(TranscribeError::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(5));
            },
        }
    }
}

/// Says something different each time, and fails on its second run.
struct Sequence(u32);

impl Transcriber for Sequence {
    fn transcribe(
        &mut self,
        _audio: &Path,
        _progress: &mut dyn FnMut(Progress) -> bool,
    ) -> Result<Vec<TranscriptSegment>, TranscribeError> {
        self.0 += 1;
        if self.0 == 2 {
            return Err(TranscribeError::Model("no network".into()));
        }
        Ok(vec![TranscriptSegment {
            start_ms: 0,
            end_ms: 1_000,
            text: format!("run {}", self.0),
        }])
    }
}

thread_local! {
    /// The testing backend can be installed once per thread, but a test may open several windows.
    static BACKEND: () = i_slint_backend_testing::init_no_event_loop();
}

fn window(dir: &Path, recorder: FakeRecorder) -> (meeting_scribe_ui::MainWindow, Store) {
    let (ui, store, _) = window_with_player(dir, recorder);
    (ui, store)
}

fn window_with_player(
    dir: &Path,
    recorder: FakeRecorder,
) -> (meeting_scribe_ui::MainWindow, Store, FakePlayer) {
    let (ui, store, player) = window_full(dir, recorder, FakeTranscriber::Says("olá"));
    (ui, store, player)
}

fn window_full(
    dir: &Path,
    recorder: FakeRecorder,
    transcriber: impl Transcriber,
) -> (meeting_scribe_ui::MainWindow, Store, FakePlayer) {
    BACKEND.with(|()| {});
    let store = Store::open(dir).unwrap();
    let player = FakePlayer::default();
    let ui = meeting_scribe_ui::build_window_with(
        store.clone(),
        recorder,
        player.clone(),
        transcriber,
        dir.join("recordings"),
    )
    .unwrap();
    (ui, store, player)
}

fn saved_recording(store: &Store, id: &str) {
    // Real recordings create this directory when they start.
    std::fs::create_dir_all(store.path().parent().unwrap().join("recordings")).unwrap();
    store
        .save(&AppState {
            recordings: vec![Recording {
                id: id.into(),
                file_name: format!("{id}.wav"),
                started_at_unix_ms: 1_700_000_000_000,
                duration_ms: 20_000,
            }],
            ..AppState::default()
        })
        .unwrap();
}

#[test]
fn play_starts_the_right_file_and_a_second_press_stops_it() {
    let dir = tempfile::tempdir().unwrap();
    saved_recording(&Store::open(dir.path()).unwrap(), "a");
    let (ui, _, player) = window_with_player(dir.path(), FakeRecorder { start_error: None });

    ui.invoke_toggle_play("a".into());
    let row = ui.get_recordings().row_data(0).unwrap();
    assert!(row.playing);
    assert_eq!(row.detail, "00:05 / 00:20");
    assert_eq!(
        player.0.borrow().played,
        vec![dir.path().join("recordings").join("a.wav")]
    );

    ui.invoke_toggle_play("a".into());
    let row = ui.get_recordings().row_data(0).unwrap();
    assert!(!row.playing);
    assert_eq!(row.detail, "00:20");
    assert!(!player.0.borrow().playing);
}

#[test]
fn a_playback_failure_is_shown_and_nothing_looks_playing() {
    let dir = tempfile::tempdir().unwrap();
    saved_recording(&Store::open(dir.path()).unwrap(), "a");
    let (ui, _, player) = window_with_player(dir.path(), FakeRecorder { start_error: None });
    player.0.borrow_mut().fail = true;

    ui.invoke_toggle_play("a".into());
    assert!(
        ui.get_status().contains("Could not play"),
        "{}",
        ui.get_status()
    );
    assert!(!ui.get_recordings().row_data(0).unwrap().playing);
}

#[test]
fn recording_stops_playback() {
    let dir = tempfile::tempdir().unwrap();
    saved_recording(&Store::open(dir.path()).unwrap(), "a");
    let (ui, _, player) = window_with_player(dir.path(), FakeRecorder { start_error: None });

    ui.invoke_toggle_play("a".into());
    ui.invoke_toggle_recording();
    assert!(!player.0.borrow().playing);
    assert!(!ui.get_recordings().row_data(0).unwrap().playing);
}

#[test]
fn a_new_recording_can_be_played_straight_away() {
    let dir = tempfile::tempdir().unwrap();
    let (ui, _, player) = window_with_player(dir.path(), FakeRecorder { start_error: None });
    ui.invoke_toggle_recording();
    ui.invoke_toggle_recording();

    let id = ui.get_recordings().row_data(0).unwrap().id;
    ui.invoke_toggle_play(id);
    assert_eq!(player.0.borrow().played.len(), 1);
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

/// Lets the UI's timers run until `done` holds, the way a running event loop would.
fn wait_until(mut done: impl FnMut() -> bool) {
    for _ in 0..1000 {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200));
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the UI never reached the expected state");
}

fn first_row(ui: &meeting_scribe_ui::MainWindow) -> meeting_scribe_ui::RecordingRow {
    ui.get_recordings().row_data(0).unwrap()
}

#[test]
fn transcribing_saves_a_transcript_and_shows_it() {
    let dir = tempfile::tempdir().unwrap();
    saved_recording(&Store::open(dir.path()).unwrap(), "a");
    let (ui, _, _) = window_full(
        dir.path(),
        FakeRecorder { start_error: None },
        FakeTranscriber::Says("vamos falar do orçamento"),
    );
    assert_eq!(first_row(&ui).phase, 0);

    ui.invoke_transcribe("a".into());
    assert_eq!(first_row(&ui).phase, 1);
    assert!(!ui.get_can_transcribe());

    wait_until(|| first_row(&ui).phase == 2);
    let row = first_row(&ui);
    assert!(row.expanded);
    assert_eq!(row.transcript, "[00:03] vamos falar do orçamento");
    assert!(ui.get_can_transcribe());
    assert_eq!(ui.get_status(), "Transcript ready.");

    let saved = load_transcript(&dir.path().join("recordings/a.transcript.json")).unwrap();
    assert_eq!(saved.segments[0].text, "vamos falar do orçamento");

    // The transcript can be hidden and shown again.
    ui.invoke_toggle_transcript("a".into());
    assert!(!first_row(&ui).expanded);
    ui.invoke_toggle_transcript("a".into());
    assert!(first_row(&ui).expanded);
}

#[test]
fn an_existing_transcript_is_offered_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    saved_recording(&Store::open(dir.path()).unwrap(), "a");
    {
        let (ui, _) = window(dir.path(), FakeRecorder { start_error: None });
        ui.invoke_transcribe("a".into());
        wait_until(|| first_row(&ui).phase == 2);
    }
    let (ui, _) = window(dir.path(), FakeRecorder { start_error: None });
    let row = first_row(&ui);
    assert_eq!(row.phase, 2);
    assert!(!row.expanded);
}

#[test]
fn a_failed_transcription_says_why_and_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    saved_recording(&Store::open(dir.path()).unwrap(), "a");
    let (ui, _, _) = window_full(
        dir.path(),
        FakeRecorder { start_error: None },
        FakeTranscriber::Fails,
    );
    ui.invoke_transcribe("a".into());
    wait_until(|| first_row(&ui).phase == 0);
    assert!(
        ui.get_status().contains("no network"),
        "{}",
        ui.get_status()
    );
    assert!(ui.get_can_transcribe());
    assert!(!dir.path().join("recordings/a.transcript.json").exists());
}

#[test]
fn cancelling_a_transcription_leaves_the_row_untranscribed() {
    let dir = tempfile::tempdir().unwrap();
    saved_recording(&Store::open(dir.path()).unwrap(), "a");
    let (ui, _, _) = window_full(
        dir.path(),
        FakeRecorder { start_error: None },
        FakeTranscriber::UntilCancelled,
    );
    ui.invoke_transcribe("a".into());
    wait_until(|| first_row(&ui).detail.contains("Downloading"));
    ui.invoke_cancel_transcribe("a".into());
    wait_until(|| first_row(&ui).phase == 0);
    assert_eq!(ui.get_status(), "Transcription cancelled.");
    assert!(ui.get_can_transcribe());
}

#[test]
fn playing_while_transcribing_keeps_both_states() {
    let dir = tempfile::tempdir().unwrap();
    saved_recording(&Store::open(dir.path()).unwrap(), "a");
    let (ui, _, _) = window_full(
        dir.path(),
        FakeRecorder { start_error: None },
        FakeTranscriber::UntilCancelled,
    );
    ui.invoke_transcribe("a".into());
    ui.invoke_toggle_play("a".into());
    let row = first_row(&ui);
    assert!(row.playing);
    assert_eq!(row.phase, 1);
    ui.invoke_toggle_play("a".into());
    assert_eq!(first_row(&ui).phase, 1);
    ui.invoke_cancel_transcribe("a".into());
}

#[test]
fn retrying_replaces_the_transcript_and_a_failed_retry_keeps_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    saved_recording(&Store::open(dir.path()).unwrap(), "a");
    let (ui, _, _) = window_full(dir.path(), FakeRecorder { start_error: None }, Sequence(0));
    let saved = || {
        load_transcript(&dir.path().join("recordings/a.transcript.json"))
            .unwrap()
            .segments[0]
            .text
            .clone()
    };

    ui.invoke_transcribe("a".into());
    wait_until(|| first_row(&ui).phase == 2);
    assert_eq!(first_row(&ui).transcript, "[00:00] run 1");

    // The second run fails: the first transcript is still there, shown and saved.
    ui.invoke_transcribe("a".into());
    assert_eq!(first_row(&ui).phase, 1);
    wait_until(|| first_row(&ui).phase == 2);
    assert!(
        ui.get_status().contains("no network"),
        "{}",
        ui.get_status()
    );
    assert_eq!(saved(), "run 1");
    ui.invoke_toggle_transcript("a".into());
    ui.invoke_toggle_transcript("a".into());
    assert_eq!(first_row(&ui).transcript, "[00:00] run 1");

    // The third succeeds and replaces it.
    ui.invoke_transcribe("a".into());
    wait_until(|| ui.get_status() == "Transcript ready.");
    assert_eq!(saved(), "run 3");
    assert_eq!(first_row(&ui).transcript, "[00:00] run 3");
}

#[test]
fn deleting_a_recording_removes_its_audio_transcript_and_entry() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    saved_recording(&store, "a");
    let recordings = dir.path().join("recordings");
    std::fs::write(recordings.join("a.wav"), b"audio").unwrap();
    std::fs::write(recordings.join("a.transcript.json"), b"{}").unwrap();
    let (ui, store, _) = window_full(
        dir.path(),
        FakeRecorder { start_error: None },
        FakeTranscriber::Says("olá"),
    );

    ui.invoke_delete_recording("a".into());

    assert_eq!(ui.get_recordings().row_count(), 0);
    assert!(!recordings.join("a.wav").exists());
    assert!(!recordings.join("a.transcript.json").exists());
    assert!(store.load().unwrap().recordings.is_empty());
    assert_eq!(ui.get_status(), "Recording deleted.");
}
