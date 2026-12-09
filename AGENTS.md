# Agent guide

Slint app. Everything routine goes through `./dev` (run `./dev help`).

## Layout
- `crates/meeting-scribe-core`: pure logic, no UI, `forbid(unsafe_code)`. Put domain code and its tests here.
- `crates/meeting-scribe-ui`: Slint UI (`ui/*.slint`), the desktop binary (`src/main.rs`) and the other platforms' entry points (`src/lib.rs`).
- `android/`: thin native shell that loads the Rust library. Rarely edited.
- `app.env`: the app's identity (names, bundle id). Scripts read it; never hard-code names.
- `scripts/`, `packaging/`, `.github/workflows/`: build, package and release automation.

## Rules
- Dependencies point one way: `ui -> core`. Never import `slint` in core.
- Run `./dev check` before every commit; CI runs the same thing.
- Commits MUST be Conventional Commits (`feat:`, `fix:`, `docs:`, `chore:` ...). The type decides the release: `fix` = patch, `feat` = minor, `!` or `BREAKING CHANGE:` = major, anything else = no release.
- Never edit versions by hand; the Release workflow does it.
- Slint is pinned exactly in the root `Cargo.toml`; change it deliberately, in its own commit.
- The project is GPL-3.0-or-later FOSS: start every new `.rs`/`.slint` file with `// SPDX-License-Identifier: GPL-3.0-or-later`, and only add dependencies with GPL-compatible licences (`./dev check` enforces both).
- Add widget tests with `i-slint-backend-testing` (see `crates/meeting-scribe-ui/tests/ui.rs`); they run headless.

## Releasing
Merge a `feat:`/`fix:` commit to `main`. CI tags, builds macOS/Linux/Windows packages and publishes a GitHub Release. Every merge also publishes a `-build.N` pre-release. Details: `docs/releasing.md`, `docs/packaging.md`.
