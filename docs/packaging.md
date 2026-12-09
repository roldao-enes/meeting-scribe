# Packaging the desktop app

Everything here runs locally; nothing is published anywhere. Packages land in `dist/` (git-ignored).
Each script builds the release executable, checks that it starts (`--self-check`, `--version`), then
packages it. CI runs the very same scripts, so a package that builds here builds there.

| For | Run it on | Command | Result |
|---|---|---|---|
| **macOS** | a Mac | `./dev package` (`scripts/package-macos.sh`) | `dist/macos/Meeting Scribe.app`, `.zip`, `.dmg` |
| **Ubuntu / Debian** | Ubuntu/Debian | `./dev package` (`scripts/package-linux.sh`) | `dist/linux-<cpu>/meeting-scribe_<version>_<arch>.deb` |
| **Ubuntu / Debian** | anything with Docker (e.g. a Mac) | `./dev linux` | same `.deb`, plus an install-and-launch test |
| Windows | Windows (Git Bash) | `./dev package` (`scripts/build-release.sh`) | `dist/windows-x64/meeting-scribe.exe` (one file) |

Needs Rust (>= 1.90, see `rust-toolchain.toml`). Linux also needs the build packages:
`./scripts/ci/linux-deps.sh`. `./dev doctor` lists whatever your machine is missing.

## macOS

`package-macos.sh` makes an app bundle with the icon, signs it ad hoc (no Apple developer account;
Apple silicon refuses unsigned code), runs the executable inside the bundle, then makes the zip and a
disk image holding the app and an Applications shortcut.

* Built on your Mac, so it targets your CPU. `UNIVERSAL=1 ./scripts/package-macos.sh` produces one
  app for Apple silicon **and** Intel; it needs both Rust targets
  (`rustup target add aarch64-apple-darwin x86_64-apple-darwin`). CI always builds universal.
* **Not notarised.** Opened on the Mac that built it, it just runs. A copy that arrives by browser,
  AirDrop or chat gets the quarantine flag: the first time, right-click the app > Open > Open (or
  `xattr -dr com.apple.quarantine "Meeting Scribe.app"`). Set `MACOS_SIGN_IDENTITY` to sign with a
  Developer ID instead of ad hoc.

## Ubuntu / Debian

`package-linux.sh` makes the `.deb` (the executable, an application-menu entry and the icon).
Install with `sudo apt install ./meeting-scribe_<version>_amd64.deb`; remove with
`sudo apt remove meeting-scribe`. Its dependencies are read from the executable itself plus the
display/graphics libraries it loads at run time.

`./dev linux` (`package-linux-docker.sh`) does the same inside a clean Ubuntu 22.04 container and
then **tests the result**: installs the `.deb` the way a user would, runs the self-check, and opens
the real window under a virtual display. Docker is only the build bench; the app is not
containerised. It builds for the CPU Docker runs on: on Apple silicon that is **arm64**, which will
not install on an ordinary x86-64 PC. For an x86-64 package from a Mac, run with
`PLATFORM=linux/amd64 ./scripts/package-linux-docker.sh` (emulated: expect 30+ minutes), or run the
plain script on an x86-64 machine. Built on Ubuntu 22.04, so it also runs on 22.04 and newer.

## Windows

`build-release.sh` produces a single `.exe`; the C runtime is linked statically (`.cargo/config.toml`),
so no Visual C++ Redistributable is needed. It is not code-signed: SmartScreen may warn on first run
("More info" > "Run anyway").

## Options

`meeting-scribe --version` and `meeting-scribe --self-check [folder]` work without opening a window.

## CI

`.github/workflows/desktop.yml`:

1. **Check** on Ubuntu 22.04, Windows and macOS: SPDX headers, `cargo fmt`, clippy `-D warnings`
   (also for the WebAssembly target) and tests (failures are also shown as an annotation on the run). A separate job checks dependency
   licences with `cargo-deny`.
2. **Package** on each OS with the scripts above; the results are kept as downloadable artifacts of
   the run (14 days), including for pull requests, so you can try an installer before merging.
3. **Publish**, only if everything passed:
   * a push to `main` (a merge) publishes a `v<version>-build.<n>` **pre-release** with all the
     packages and `SHA256SUMS`: a snapshot to try, never shown as the project's latest release;
   * a pushed `v*` tag (made by the Release workflow, see `docs/releasing.md`) publishes the real
     GitHub Release.

Not done: notarisation / Windows signing, Windows installer, Linux AppImage/Flatpak, `.rpm`.
