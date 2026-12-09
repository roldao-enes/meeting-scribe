# Meeting Scribe

Record meetings and transcribe them on-device

A [Slint](https://slint.dev) app for desktop (macOS, Linux, Windows), Android, written in Rust.

```sh
./dev doctor     # what can this machine build?
./dev run        # open the app
./dev check      # fmt + clippy + tests (what CI runs)
./dev package    # installer for this OS, in dist/
```

Releases are automatic: merge a `feat:` or `fix:` commit to `main`. See [docs/releasing.md](docs/releasing.md).
Working with an AI agent or a new teammate? Start with [AGENTS.md](AGENTS.md).

## Layout
- `crates/meeting-scribe-core`: pure logic, no UI
- `crates/meeting-scribe-audio`: microphone recording and playback
- `crates/meeting-scribe-stt`: on-device speech-to-text
- `crates/meeting-scribe-ui`: Slint UI, desktop binary, platform entry points
- `android/`: native shell
- `app.env`: app identity read by every script

## Speech recognition
Transcription runs entirely on the device with [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx)
(Apache-2.0). The first time you transcribe, the app downloads about 670 MB into its data directory
(`models/parakeet-tdt-v3`), checking every file against a pinned SHA-256:

- NVIDIA [Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3), in the int8
  conversion by the sherpa-onnx project, licensed [CC-BY-4.0](https://creativecommons.org/licenses/by/4.0/).
  It understands 25 European languages, including Portuguese and English, and detects the language
  itself. Needs about 1.7 GB of memory while transcribing.
- [Silero VAD](https://github.com/snakers4/silero-vad) (MIT), which finds the speech in a recording.

## Licensing
Free software under [GPL-3.0-or-later](LICENSE). See [CONTRIBUTING.md](CONTRIBUTING.md) to help.
