// SPDX-License-Identifier: GPL-3.0-or-later
//! Manual check: `cargo run --release -p meeting-scribe-stt --example transcribe -- \
//!   <model-dir> <vad.onnx> <file.wav> [pt,en|pt|en|auto] [base|small]`
//! `model-dir` holds `<name>-encoder.int8.onnx`, `<name>-decoder.int8.onnx` and `<name>-tokens.txt`.

use std::path::PathBuf;
use std::time::Instant;

use meeting_scribe_core::format_clock;
use meeting_scribe_stt::{Engine, ModelFiles};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, vad, wav, rest @ ..] = args.as_slice() else {
        eprintln!("usage: transcribe <model-dir> <vad.onnx> <file.wav> [pt,en|pt|en|auto] [name]");
        std::process::exit(2);
    };
    let languages: Vec<&str> = rest
        .first()
        .map_or(vec![], |l| l.split(',').filter(|l| *l != "auto").collect());
    let name = rest.get(1).map_or("base", String::as_str);
    let dir = PathBuf::from(dir);
    let files = ModelFiles {
        encoder: dir.join(format!("{name}-encoder.int8.onnx")),
        decoder: dir.join(format!("{name}-decoder.int8.onnx")),
        tokens: dir.join(format!("{name}-tokens.txt")),
        vad: vad.into(),
    };
    let started = Instant::now();
    let transcriber = Engine::new(&files, &languages, 4).expect("load model");
    eprintln!("model loaded in {:.1?}", started.elapsed());
    let started = Instant::now();
    let segments = transcriber
        .transcribe(&PathBuf::from(wav), &mut |p| {
            eprint!("\r{:3.0}%", p * 100.0);
            true
        })
        .expect("transcribe");
    eprintln!("\ntranscribed in {:.1?}", started.elapsed());
    for s in segments {
        println!("[{} {}] {}", format_clock(s.start_ms), s.lang, s.text);
    }
}
