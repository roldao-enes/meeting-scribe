# Releasing

## The normal way (no manual steps)

1. Work on a branch; commit with [Conventional Commits](https://www.conventionalcommits.org).
2. Open a PR. CI checks formatting, clippy, tests and licences on Linux, macOS and Windows, and
   attaches installers as downloadable artifacts so you can try them before merging.
3. Merge to `main`. The **Release** workflow computes the next version from the commits:

   | Commits since last release | Version |
   |---|---|
   | `type!:` or `BREAKING CHANGE:` footer | MAJOR |
   | `feat:` | MINOR |
   | `fix:` | PATCH |
   | only `docs`, `chore`, `ci`, `test`, `refactor`, ... | no release |

4. It commits `chore(release): vX.Y.Z`, tags it, and the **Desktop** workflow builds and publishes
   a GitHub Release containing: `.dmg` and `.zip` (macOS, Apple silicon + Intel), `.deb`
   and `SHA256SUMS`.

Every merge to `main` (even one that triggers no release) also publishes a `v<version>-build.<n>`
**pre-release** with the same installers, so there is always something downloadable to try. Those
are marked pre-release and never count as the project's latest release or as a version.

Preview the next version any time: `./dev version`. How the packages are built and tested:
[packaging.md](packaging.md).

## Locally, in a few minutes

| Deliverable | Command | Output |
|---|---|---|
| This OS's installer | `./dev package` | `dist/<platform>/` |
| Ubuntu `.deb` from a Mac | `./dev linux` (Docker) | `dist/linux-*/` |
| Android APK | `./dev android` | `dist/android/` |

`./dev doctor` lists what your machine is missing and the exact command to install each piece.

## One-time repository setup
- Enable GitHub Actions, and *Private vulnerability reporting* (Settings > Security) so SECURITY.md works. That is all the Release workflow needs.
- If `main` has branch protection that blocks the bot, create a deploy key with write access, add it
  to the ruleset bypass list and store the private half as the secret `RELEASE_DEPLOY_KEY`.
- Run `./dev hooks` once per clone to reject non-conventional commit messages locally.

## Not automated yet (needs your accounts)
- **macOS notarisation / Windows signing**: packages are ad-hoc signed / unsigned, so first launch
  shows an OS warning (macOS: right-click > Open). Set `MACOS_SIGN_IDENTITY` for a Developer ID build.
- **Android in CI and store upload**: build locally with `./dev android`. Uploads need a Play Console
  keystore; add it as a repository secret and a workflow when you are ready.
- **In-app updates**: not included. Installers are replaced by installing the new release.
