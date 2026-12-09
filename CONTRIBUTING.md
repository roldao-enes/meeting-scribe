# Contributing to Meeting Scribe

Thanks for helping. Contributions are accepted under the project's licence,
[GPL-3.0-or-later](LICENSE): by opening a pull request you confirm you have the right to submit
the work under it. Sign off your commits (`git commit -s`) to say so (Developer Certificate of Origin).

## Quick start
```sh
./dev hooks      # reject non-conventional commit messages locally
./dev check      # fmt + SPDX headers + clippy + tests + licences: what CI runs
./dev run
```

## Pull requests
- One logical change per PR; link the issue it fixes.
- Commits follow [Conventional Commits](docs/contributing.md); the types decide the release.
- New source files start with `// SPDX-License-Identifier: GPL-3.0-or-later`.
- New dependencies must have a GPL-3.0-compatible licence (`./dev check` verifies it).
- Add or update tests; UI tests run headless (see `crates/*-ui/tests`).

Participation is governed by the [Code of Conduct](CODE_OF_CONDUCT.md). Report vulnerabilities
privately, as described in [SECURITY.md](SECURITY.md).
