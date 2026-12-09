// SPDX-License-Identifier: GPL-3.0-or-later
//! Manual check: `cargo run --release -p meeting-scribe-stt --example transcribe -- \
//!   <model-dir> <file.wav>`
//! `model-dir` is the app's `models/parakeet-tdt-v3` folder (the app downloads it on first use).

use std::path::PathBuf;
use std::time::Instant;

use meeting_scribe_core::format_clock;
use meeting_scribe_stt::{Engine, ModelFiles};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, wav] = args.as_slice() else {
        eprintln!("usage: transcribe <model-dir> <file.wav>");
        std::process::exit(2);
    };
    let dir = PathBuf::from(dir);
    let files = ModelFiles {
        encoder: dir.join("encoder.int8.onnx"),
        decoder: dir.join("decoder.int8.onnx"),
        joiner: dir.join("joiner.int8.onnx"),
        tokens: dir.join("tokens.txt"),
        vad: dir.join("silero_vad.onnx"),
    };
    let started = Instant::now();
    let engine = Engine::new(&files, 4).expect("load model");
    eprintln!("model loaded in {:.1?}", started.elapsed());
    let started = Instant::now();
    let segments = engine
        .transcribe(&PathBuf::from(wav), &mut |p| {
            eprint!("\r{:3.0}%", p * 100.0);
            true
        })
        .expect("transcribe");
    eprintln!("\ntranscribed in {:.1?}", started.elapsed());
    for s in segments {
        println!("[{}] {}", format_clock(s.start_ms), s.text);
    }
}
