// SPDX-License-Identifier: GPL-3.0-or-later
//! Fetches the speech models on first use instead of bundling about 380 MB in the app. Every file
//! is checked against a pinned SHA-256 before it is used, so a corrupted or tampered download
//! is rejected.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::{ModelFiles, SttError};

struct Remote {
    name: &'static str,
    url: &'static str,
    bytes: u64,
    sha256: &'static str,
}

/// Whisper "small" (multilingual, int8; "base" misread real European Portuguese) in sherpa-onnx's layout, and the Silero voice detector.
const FILES: [Remote; 4] = [
    Remote {
        name: "small-encoder.int8.onnx",
        url: "https://huggingface.co/csukuangfj/sherpa-onnx-whisper-small/resolve/main/small-encoder.int8.onnx",
        bytes: 112_442_483,
        sha256: "4cbe7b22fa9026b843b60a68640c747de05bafb1a11b57edc0e66c232d9f33a9",
    },
    Remote {
        name: "small-decoder.int8.onnx",
        url: "https://huggingface.co/csukuangfj/sherpa-onnx-whisper-small/resolve/main/small-decoder.int8.onnx",
        bytes: 262_226_114,
        sha256: "acad50b5c782696e91b55914cc5ab4f756f1532f76e22aa6fc615f39fb69a8ee",
    },
    Remote {
        name: "small-tokens.txt",
        url: "https://huggingface.co/csukuangfj/sherpa-onnx-whisper-small/resolve/main/small-tokens.txt",
        bytes: 816_730,
        sha256: "b34b360dbb493e781e479794586d661700670d65564001f23024971d1f2fa126",
    },
    Remote {
        name: "silero_vad.onnx",
        url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx",
        bytes: 643_854,
        sha256: "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6",
    },
];

fn files_in(dir: &Path) -> ModelFiles {
    ModelFiles {
        encoder: dir.join(FILES[0].name),
        decoder: dir.join(FILES[1].name),
        tokens: dir.join(FILES[2].name),
        vad: dir.join(FILES[3].name),
    }
}

fn is_present(dir: &Path, file: &Remote) -> bool {
    fs::metadata(dir.join(file.name)).is_ok_and(|m| m.len() == file.bytes)
}

/// True when nothing needs downloading.
pub fn models_present(dir: &Path) -> bool {
    FILES.iter().all(|f| is_present(dir, f))
}

/// Makes sure every model file is in `dir`, downloading what is missing. `progress` gets the
/// fraction of the total download (0..=1) and returns `false` to cancel.
pub fn ensure_models(
    dir: &Path,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<ModelFiles, SttError> {
    fs::create_dir_all(dir).map_err(|e| SttError::Download(format!("{}: {e}", dir.display())))?;
    let total: u64 = FILES.iter().map(|f| f.bytes).sum();
    let mut done: u64 = FILES
        .iter()
        .filter(|f| is_present(dir, f))
        .map(|f| f.bytes)
        .sum();
    for file in FILES.iter().filter(|f| !is_present(dir, f)) {
        let before = done;
        download(dir, file, &mut |received| {
            progress((before + received) as f32 / total as f32)
        })?;
        done += file.bytes;
    }
    Ok(files_in(dir))
}

fn download(
    dir: &Path,
    file: &Remote,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<(), SttError> {
    let fail = |what: String| SttError::Download(format!("{}: {what}", file.name));
    let response = ureq::get(file.url)
        .call()
        .map_err(|e| fail(e.to_string()))?;
    let mut body = response.into_reader();
    let part = dir.join(format!("{}.part", file.name));
    let mut out = File::create(&part).map_err(|e| fail(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut received = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    let result = (|| {
        loop {
            let n = body.read(&mut buf).map_err(|e| fail(e.to_string()))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| fail(e.to_string()))?;
            received += n as u64;
            if !progress(received) {
                return Err(SttError::Cancelled);
            }
        }
        out.flush().map_err(|e| fail(e.to_string()))?;
        let actual = hex(&hasher.finalize());
        if received != file.bytes || actual != file.sha256 {
            return Err(fail("the downloaded file is not the expected one".into()));
        }
        Ok(())
    })();
    drop(out);
    match result {
        Ok(()) => fs::rename(&part, dir.join(file.name)).map_err(|e| fail(e.to_string())),
        Err(error) => {
            let _ = fs::remove_file(&part);
            Err(error)
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_lowercase_and_padded() {
        assert_eq!(hex(&[0, 15, 255]), "000fff");
    }

    #[test]
    fn missing_or_truncated_files_count_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!models_present(dir.path()));
        for f in &FILES {
            fs::write(dir.path().join(f.name), b"short").unwrap();
        }
        assert!(!models_present(dir.path()));
    }

    /// Needs the network (about 380 MB): `cargo test -p meeting-scribe-stt -- --ignored`.
    #[test]
    #[ignore]
    fn downloads_and_verifies_the_real_models() {
        let dir = tempfile::tempdir().unwrap();
        let mut last = 0.0;
        let files = ensure_models(dir.path(), &mut |f| {
            assert!(f >= last);
            last = f;
            true
        })
        .unwrap();
        assert!(files.encoder.exists() && files.vad.exists());
        assert!(models_present(dir.path()));
        // A second call has nothing to fetch.
        ensure_models(dir.path(), &mut |_| panic!("should not download")).unwrap();
    }

    #[test]
    fn cancelling_a_download_leaves_no_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let result = ensure_models(dir.path(), &mut |_| false);
        // Offline CI gets a download error instead; either way nothing usable is left behind.
        assert!(matches!(
            result,
            Err(SttError::Cancelled | SttError::Download(_))
        ));
        assert!(!models_present(dir.path()));
        assert!(
            fs::read_dir(dir.path())
                .unwrap()
                .all(|e| { !e.unwrap().file_name().to_string_lossy().ends_with(".part") })
        );
    }
}
