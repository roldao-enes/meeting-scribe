// SPDX-License-Identifier: GPL-3.0-or-later
//! Transcription logic with no speech code: the [`Transcriber`] trait is what an engine implements,
//! and [`TranscriptionService`] runs it on a worker thread so the UI never waits. Both are
//! testable with a fake engine.
//!
//! Whether a recording has a transcript is decided by the transcript file existing next to the
//! audio, not by a flag in the saved state, so a crash mid-job can never leave a stale "working".

use std::fs;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};

use crate::recording::{Recording, format_clock};

/// One transcribed stretch of speech.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TranscriptSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// The text of a whole recording.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Transcript {
    pub segments: Vec<TranscriptSegment>,
}

impl Transcript {
    /// Readable text, one `[mm:ss] sentence` line per segment.
    pub fn to_text(&self) -> String {
        self.segments
            .iter()
            .map(|s| format!("[{}] {}", format_clock(s.start_ms), s.text))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Where the transcript of `recording` lives, given the recordings directory.
pub fn transcript_path(recordings_dir: &Path, recording: &Recording) -> PathBuf {
    recordings_dir.join(format!("{}.transcript.json", recording.id))
}

/// Writes the transcript all-or-nothing.
pub fn save_transcript(path: &Path, transcript: &Transcript) -> io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(transcript)?)?;
    fs::rename(&tmp, path)
}

pub fn load_transcript(path: &Path) -> io::Result<Transcript> {
    serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)
}

/// How far a job has got.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Progress {
    /// Downloading or loading the speech model (first use only), 0..=1.
    PreparingModel(f32),
    /// Turning the audio into text, 0..=1.
    Transcribing(f32),
}

#[derive(Debug, thiserror::Error)]
pub enum TranscribeError {
    #[error("the speech model is not available: {0}")]
    Model(String),
    #[error("{0}")]
    Failed(String),
    #[error("cancelled")]
    Cancelled,
}

/// Turns an audio file into text. Implemented by the stt crate (and by fakes in tests). It is moved
/// to the worker thread, so it must be `Send`; it may load its model lazily on first use.
pub trait Transcriber: Send + 'static {
    /// `progress` is called as work advances and returns `false` to ask for a stop, which the
    /// engine answers with [`TranscribeError::Cancelled`].
    fn transcribe(
        &mut self,
        audio: &Path,
        progress: &mut dyn FnMut(Progress) -> bool,
    ) -> Result<Vec<TranscriptSegment>, TranscribeError>;
}

/// What happened to a job, in order, for the UI to show.
#[derive(Debug)]
pub enum TranscriptionEvent {
    Progress {
        id: String,
        progress: Progress,
    },
    /// The transcript file was written (`Ok`) or the job ended without one.
    Finished {
        id: String,
        result: Result<(), TranscribeError>,
    },
}

#[derive(Debug, thiserror::Error)]
#[error("another recording is already being transcribed")]
pub struct Busy;

struct Job {
    id: String,
    audio: PathBuf,
    transcript: PathBuf,
}

/// Runs transcriptions one at a time on a background thread. The owner polls for events from its
/// own thread (a UI timer), so nothing here needs the UI's event loop.
pub struct TranscriptionService {
    jobs: Option<mpsc::Sender<Job>>,
    events: mpsc::Receiver<TranscriptionEvent>,
    cancel: Arc<AtomicBool>,
    active: Option<String>,
    worker: Option<JoinHandle<()>>,
}

impl TranscriptionService {
    pub fn new(mut transcriber: impl Transcriber) -> Self {
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (event_tx, events) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let worker = thread::Builder::new()
            .name("transcriber".into())
            .spawn(move || {
                for job in job_rx {
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        run_job(&mut transcriber, &job, &flag, &event_tx)
                    }))
                    .unwrap_or_else(|_| {
                        Err(TranscribeError::Failed("the speech engine crashed".into()))
                    });
                    let _ = event_tx.send(TranscriptionEvent::Finished { id: job.id, result });
                }
            })
            .expect("can start a thread");
        Self {
            jobs: Some(job_tx),
            events,
            cancel,
            active: None,
            worker: Some(worker),
        }
    }

    /// The recording being worked on, from submission until its `Finished` event is polled.
    pub fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    /// Queues `audio` for transcription into `transcript`. One job at a time.
    pub fn submit(&mut self, id: &str, audio: PathBuf, transcript: PathBuf) -> Result<(), Busy> {
        if self.active.is_some() {
            return Err(Busy);
        }
        self.cancel.store(false, Ordering::SeqCst);
        let job = Job {
            id: id.to_owned(),
            audio,
            transcript,
        };
        if self.jobs.as_ref().is_some_and(|tx| tx.send(job).is_ok()) {
            self.active = Some(id.to_owned());
        }
        Ok(())
    }

    /// Asks the running job to stop. It ends with [`TranscribeError::Cancelled`] soon after.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Everything that happened since the last call.
    pub fn poll(&mut self) -> Vec<TranscriptionEvent> {
        let events: Vec<_> = self.events.try_iter().collect();
        if events
            .iter()
            .any(|e| matches!(e, TranscriptionEvent::Finished { .. }))
        {
            self.active = None;
        }
        events
    }
}

impl Drop for TranscriptionService {
    /// Stops the running job and waits for the thread, so the engine is torn down cleanly.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        self.jobs = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run_job(
    transcriber: &mut impl Transcriber,
    job: &Job,
    cancel: &AtomicBool,
    events: &mpsc::Sender<TranscriptionEvent>,
) -> Result<(), TranscribeError> {
    let mut report = |progress| {
        let _ = events.send(TranscriptionEvent::Progress {
            id: job.id.clone(),
            progress,
        });
        !cancel.load(Ordering::SeqCst)
    };
    let segments = transcriber.transcribe(&job.audio, &mut report)?;
    save_transcript(&job.transcript, &Transcript { segments })
        .map_err(|e| TranscribeError::Failed(format!("cannot save the transcript: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    enum Behaviour {
        Text(&'static str),
        Fail,
        Panic,
        /// Reports progress until asked to stop.
        UntilCancelled,
    }

    struct Fake(Behaviour);

    impl Transcriber for Fake {
        fn transcribe(
            &mut self,
            _audio: &Path,
            progress: &mut dyn FnMut(Progress) -> bool,
        ) -> Result<Vec<TranscriptSegment>, TranscribeError> {
            match self.0 {
                Behaviour::Text(text) => {
                    progress(Progress::Transcribing(0.5));
                    Ok(vec![TranscriptSegment {
                        start_ms: 65_000,
                        end_ms: 70_000,
                        text: text.into(),
                    }])
                }
                Behaviour::Fail => Err(TranscribeError::Model("offline".into())),
                Behaviour::Panic => panic!("engine bug"),
                Behaviour::UntilCancelled => loop {
                    if !progress(Progress::PreparingModel(0.1)) {
                        return Err(TranscribeError::Cancelled);
                    }
                    thread::sleep(Duration::from_millis(5));
                },
            }
        }
    }

    /// Polls until the job finishes (or fails the test after 5 s).
    fn finish(service: &mut TranscriptionService) -> (Vec<Progress>, Result<(), TranscribeError>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            for event in service.poll() {
                match event {
                    TranscriptionEvent::Progress { progress, .. } => seen.push(progress),
                    TranscriptionEvent::Finished { result, .. } => return (seen, result),
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("job did not finish");
    }

    fn paths(dir: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        (
            dir.path().join("a.wav"),
            dir.path().join("a.transcript.json"),
        )
    }

    #[test]
    fn a_job_saves_its_transcript_and_reports_progress() {
        let dir = tempfile::tempdir().unwrap();
        let (audio, out) = paths(&dir);
        let mut service = TranscriptionService::new(Fake(Behaviour::Text("olá a todos")));
        service.submit("a", audio, out.clone()).unwrap();
        assert_eq!(service.active(), Some("a"));
        let (progress, result) = finish(&mut service);
        result.unwrap();
        assert_eq!(progress, vec![Progress::Transcribing(0.5)]);
        assert_eq!(service.active(), None);
        let transcript = load_transcript(&out).unwrap();
        assert_eq!(transcript.to_text(), "[01:05] olá a todos");
    }

    #[test]
    fn only_one_job_at_a_time_and_the_next_can_follow() {
        let dir = tempfile::tempdir().unwrap();
        let (audio, out) = paths(&dir);
        let mut service = TranscriptionService::new(Fake(Behaviour::Text("x")));
        service.submit("a", audio.clone(), out.clone()).unwrap();
        assert!(service.submit("b", audio.clone(), out.clone()).is_err());
        finish(&mut service).1.unwrap();
        service.submit("b", audio, out).unwrap();
        finish(&mut service).1.unwrap();
    }

    #[test]
    fn a_failure_is_reported_and_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let (audio, out) = paths(&dir);
        let mut service = TranscriptionService::new(Fake(Behaviour::Fail));
        service.submit("a", audio, out.clone()).unwrap();
        assert!(matches!(
            finish(&mut service).1,
            Err(TranscribeError::Model(_))
        ));
        assert!(!out.exists());
        assert_eq!(service.active(), None);
    }

    #[test]
    fn a_crashing_engine_does_not_take_the_service_down() {
        let dir = tempfile::tempdir().unwrap();
        let (audio, out) = paths(&dir);
        let mut service = TranscriptionService::new(Fake(Behaviour::Panic));
        service.submit("a", audio.clone(), out.clone()).unwrap();
        assert!(matches!(
            finish(&mut service).1,
            Err(TranscribeError::Failed(_))
        ));
        // The worker is still alive for the next job.
        service.submit("b", audio, out).unwrap();
        assert!(matches!(
            finish(&mut service).1,
            Err(TranscribeError::Failed(_))
        ));
    }

    #[test]
    fn cancelling_stops_the_job_and_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let (audio, out) = paths(&dir);
        let mut service = TranscriptionService::new(Fake(Behaviour::UntilCancelled));
        service.submit("a", audio, out.clone()).unwrap();
        service.cancel();
        assert!(matches!(
            finish(&mut service).1,
            Err(TranscribeError::Cancelled)
        ));
        assert!(!out.exists());
    }

    #[test]
    fn dropping_the_service_stops_a_running_job() {
        let dir = tempfile::tempdir().unwrap();
        let (audio, out) = paths(&dir);
        let mut service = TranscriptionService::new(Fake(Behaviour::UntilCancelled));
        service.submit("a", audio, out).unwrap();
        drop(service); // would hang forever if the job were not cancelled
    }

    #[test]
    fn transcript_files_round_trip_and_bad_ones_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.json");
        let transcript = Transcript {
            segments: vec![TranscriptSegment {
                start_ms: 0,
                end_ms: 1,
                text: "a".into(),
            }],
        };
        save_transcript(&path, &transcript).unwrap();
        assert_eq!(load_transcript(&path).unwrap(), transcript);
        fs::write(&path, "{nope").unwrap();
        assert!(load_transcript(&path).is_err());
    }

    #[test]
    fn transcripts_saved_with_a_language_field_still_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.json");
        fs::write(
            &path,
            r#"{"segments":[{"start_ms":0,"end_ms":5,"text":"olá","lang":"pt"}]}"#,
        )
        .unwrap();
        assert_eq!(load_transcript(&path).unwrap().to_text(), "[00:00] olá");
    }

    #[test]
    fn transcript_path_sits_next_to_the_audio() {
        let rec = Recording {
            id: "42".into(),
            file_name: "42.wav".into(),
            started_at_unix_ms: 42,
            duration_ms: 1,
        };
        assert_eq!(
            transcript_path(Path::new("/r"), &rec),
            Path::new("/r/42.transcript.json")
        );
    }
}
