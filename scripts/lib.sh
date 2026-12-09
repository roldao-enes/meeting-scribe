# Sourced by the other scripts, from the repository root. Loads the app identity from app.env and
# derives the version, so no script hard-codes a name.
ROOT="$(git rev-parse --show-toplevel 2>/dev/null || (cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd))"
# shellcheck disable=SC1091
source "$ROOT/app.env"
APP_VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/crates/$APP_UI_CRATE/Cargo.toml" | head -1)"
export ROOT APP_NAME APP_DISPLAY_NAME APP_BUNDLE_ID APP_UI_CRATE APP_BIN APP_ORG APP_DESCRIPTION APP_ACCENT APP_VERSION
