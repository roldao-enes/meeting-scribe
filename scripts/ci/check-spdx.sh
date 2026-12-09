#!/usr/bin/env bash
# Every Rust and Slint source file must start with an SPDX licence line, so the licence travels
# with a file that is copied out of the repository.
set -euo pipefail
cd "$(dirname "$0")/../.."
bad=0
while IFS= read -r f; do
  head -3 "$f" | grep -q 'SPDX-License-Identifier:' || { echo "missing SPDX header: $f" >&2; bad=1; }
done < <(find crates \( -name '*.rs' -o -name '*.slint' \) -not -path '*/target/*')
[ $bad -eq 0 ] && echo "All source files carry an SPDX header."
exit $bad
