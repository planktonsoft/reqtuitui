#!/usr/bin/env bash
# Finds errors turned into bare strings, which drop the operation and input that
# CODING_STANDARDS.md asks every error to name: `.map_err(|e| e.to_string())` and its
# spellings. Wrap the cause instead: `.map_err(|e| format!("open {path}: {e}"))`.
set -euo pipefail

pattern='map_err\(\|([a-z_]+)\| \1\.to_string\(\)\)|map_err\((ToString|String)::(to_string|from)\)|map_err\(\|([a-z_]+)\| format!\("\{\4?\}"(, \4)?\)\)'
if grep -rnE "$pattern" src; then
  echo "check-error-context: the errors above lose their context; name the operation and input." >&2
  exit 1
fi
