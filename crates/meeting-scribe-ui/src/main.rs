// SPDX-License-Identifier: GPL-3.0-or-later
//! Desktop entry point. `--version` and `--self-check [dir]` work without opening a window, so
//! release scripts and CI can prove a packaged executable runs.

#[cfg(target_arch = "wasm32")]
fn main() {} // the web build is the library (src/lib.rs)

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--version") => println!("{}", env!("CARGO_PKG_VERSION")),
        Some("--self-check") => {
            let dir = args
                .next()
                .map_or_else(meeting_scribe_ui::desktop_data_dir, Into::into);
            match meeting_scribe_core::self_check(&dir) {
                Ok(state) => println!(
                    "self-check ok ({} launch(es) in {})",
                    state.launches,
                    dir.display()
                ),
                Err(error) => {
                    eprintln!("self-check failed: {error}");
                    std::process::exit(1);
                }
            }
        }
        _ => {
            if let Err(error) = meeting_scribe_ui::run_desktop() {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
    }
}
