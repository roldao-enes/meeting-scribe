// SPDX-License-Identifier: GPL-3.0-or-later
//! Spike: record N seconds from the default microphone to a mono 16-bit WAV.
//!
//! Usage: `cargo run -p meeting-scribe-audio --example record_spike -- [seconds] [out.wav]`
//!
//! Prints the device and config, and the peak level so a silent microphone is obvious.
//! Throwaway code: the real recorder lives in the library once the spike proves the basics.

use std::sync::mpsc;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let seconds: u64 = args.next().map_or(Ok(5), |s| s.parse())?;
    let path = args.next().unwrap_or_else(|| "spike.wav".into());

    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or("no default input device")?;
    println!("device: {}", device.id()?);

    let config = device.default_input_config()?;
    println!("config: {config:?}");
    let channels = usize::from(config.channels());
    let sample_rate = config.sample_rate();

    // The audio callback only converts to f32 and hands the buffer over; all file I/O happens on
    // the writer thread. (The Vec allocation in the callback is acceptable for a spike only.)
    let (tx, rx) = mpsc::channel::<Vec<f32>>();
    let err_fn = |e| eprintln!("stream error: {e}");
    let stream = match config.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, &config, tx, err_fn)?,
        SampleFormat::I16 => build::<i16>(&device, &config, tx, err_fn)?,
        SampleFormat::I32 => build::<i32>(&device, &config, tx, err_fn)?,
        other => return Err(format!("unsupported sample format {other}").into()),
    };

    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: sample_rate as _,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&path, spec)?;

    stream.play()?;
    println!("recording {seconds}s -> {path}");
    let writer_thread = std::thread::spawn(move || -> Result<f32, hound::Error> {
        let mut peak = 0f32;
        // Ends when the stream is dropped and the sender with it.
        for chunk in rx {
            for frame in chunk.chunks_exact(channels) {
                let mono = frame.iter().sum::<f32>() / channels as f32;
                peak = peak.max(mono.abs());
                writer.write_sample((mono.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16)?;
            }
        }
        writer.finalize()?;
        Ok(peak)
    });

    std::thread::sleep(Duration::from_secs(seconds));
    drop(stream);
    let peak = writer_thread
        .join()
        .map_err(|_| "writer thread panicked")??;
    println!("done. peak level {peak:.3} (0.000 means silence: check mic permission)");
    Ok(())
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    tx: mpsc::Sender<Vec<f32>>,
    err_fn: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    device.build_input_stream(
        (*config).into(),
        move |data: &[T], _: &_| {
            let _ = tx.send(data.iter().map(|s| s.to_sample::<f32>()).collect());
        },
        err_fn,
        None,
    )
}
