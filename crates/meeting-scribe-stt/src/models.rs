// SPDX-License-Identifier: GPL-3.0-or-later
//! Fetches the speech models on first use instead of bundling about 670 MB in the app. Every file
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

/// NVIDIA Parakeet TDT 0.6B v3 (CC-BY-4.0, int8) in sherpa-onnx's layout, and the Silero voice
/// detector. Whisper small was tried first but misheard and clipped real European Portuguese.
const FILES: [Remote; 5] = [
    Remote {
        name: "encoder.int8.onnx",
        url: concat!(
            "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/main/",
            "encoder.int8.onnx"
        ),
        bytes: 652_282_294,
        sha256: "1afbe69c1ffdabee94755f42e4daf1d93549131a3da11356bda84fcef0f2c479",
    },
    Remote {
        name: "decoder.int8.onnx",
        url: concat!(
            "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/main/",
            "decoder.int8.onnx"
        ),
        bytes: 11_845_274,
        sha256: "0222a86147299d4dee90edf95b6d13827edb42ad8b7c9cf0b2582f030937c0b5",
    },
    Remote {
        name: "joiner.int8.onnx",
        url: concat!(
            "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/main/",
            "joiner.int8.onnx"
        ),
        bytes: 6_355_277,
        sha256: "cbd02f3696e9944970111fb439d9c3fd365a80374565f13f2b9c7007d253fc98",
    },
    Remote {
        name: "tokens.txt",
        url: concat!(
            "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/main/",
            "tokens.txt"
        ),
        bytes: 93_939,
        sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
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
        joiner: dir.join(FILES[2].name),
        tokens: dir.join(FILES[3].name),
        vad: dir.join(FILES[4].name),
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

    /// Needs the network (about 670 MB): `cargo test -p meeting-scribe-stt -- --ignored`.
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
