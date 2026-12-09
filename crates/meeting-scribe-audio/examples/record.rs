// SPDX-License-Identifier: GPL-3.0-or-later
//! Manual check of the real recorder: records N seconds from the default microphone.
//!
//! Usage: `cargo run -p meeting-scribe-audio --example record -- [seconds] [out.wav]`

use std::path::PathBuf;
use std::time::Duration;

use meeting_scribe_audio::CpalRecorder;
use meeting_scribe_core::Recorder;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let seconds: u64 = args.next().map_or(Ok(5), |s| s.parse())?;
    let path = PathBuf::from(args.next().unwrap_or_else(|| "recording.wav".into()));

    let mut recorder = CpalRecorder::new();
    recorder.start(&path)?;
    println!("recording {seconds}s -> {}", path.display());
    std::thread::sleep(Duration::from_secs(seconds));
    let length = recorder.stop()?;
    println!("saved {:.2}s of audio", length.as_secs_f64());
    println!("report: {:?}", recorder.last_report());
    Ok(())
}
