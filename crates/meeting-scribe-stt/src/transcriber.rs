// SPDX-License-Identifier: GPL-3.0-or-later
//! The [`Transcriber`] the app uses: downloads the model on first use, loads it once, then
//! transcribes any number of recordings with it.

use std::path::{Path, PathBuf};

use meeting_scribe_core::{Progress, TranscribeError, Transcriber, TranscriptSegment};

use crate::{Engine, SttError, ensure_models};

/// Subfolder of the models directory, named for the model so a different one never mixes in.
const MODEL_DIR: &str = "whisper-small";

pub struct SherpaTranscriber {
    models_dir: PathBuf,
    /// Loaded on first use, because it takes about half a second and some memory.
    engine: Option<Engine>,
}

impl SherpaTranscriber {
    /// `models_dir` is where the model files are kept (and downloaded to when missing).
    pub fn new(models_dir: impl Into<PathBuf>) -> Self {
        Self {
            models_dir: models_dir.into(),
            engine: None,
        }
    }

    fn engine(
        &mut self,
        progress: &mut dyn FnMut(Progress) -> bool,
    ) -> Result<&Engine, TranscribeError> {
        if self.engine.is_none() {
            let files = ensure_models(&self.models_dir.join(MODEL_DIR), &mut |f| {
                progress(Progress::PreparingModel(f))
            })
            .map_err(convert)?;
            // Meetings are in Portuguese or English, possibly mixed.
            self.engine = Some(Engine::new(&files, &["pt", "en"], threads()).map_err(convert)?);
        }
        Ok(self.engine.as_ref().expect("just loaded"))
    }
}

impl Transcriber for SherpaTranscriber {
    fn transcribe(
        &mut self,
        audio: &Path,
        progress: &mut dyn FnMut(Progress) -> bool,
    ) -> Result<Vec<TranscriptSegment>, TranscribeError> {
        if !progress(Progress::PreparingModel(0.0)) {
            return Err(TranscribeError::Cancelled);
        }
        let engine = self.engine(progress)?;
        let segments = engine
            .transcribe(audio, &mut |f| progress(Progress::Transcribing(f)))
            .map_err(convert)?;
        Ok(segments
            .into_iter()
            .map(|s| TranscriptSegment {
                start_ms: s.start_ms,
                end_ms: s.end_ms,
                text: s.text,
                lang: s.lang,
            })
            .collect())
    }
}

fn convert(error: SttError) -> TranscribeError {
    match error {
        SttError::Cancelled => TranscribeError::Cancelled,
        SttError::Model | SttError::Download(_) => TranscribeError::Model(error.to_string()),
        SttError::Audio(_) => TranscribeError::Failed(error.to_string()),
    }
}

/// Half the cores, at most four: enough to be quick without making the machine feel slow.
fn threads() -> i32 {
    let cores = std::thread::available_parallelism().map_or(2, usize::from);
    i32::try_from((cores / 2).clamp(1, 4)).unwrap_or(2)
}
