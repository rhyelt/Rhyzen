#!/usr/bin/env bash
# Profile-guided release build: build instrumented, run typical pages, rebuild.
# Needs a display (the browser renders each page) and `llvm-profdata`.
# The browser ends up at target/pgo/use/release/rhyzen.
set -euo pipefail
cd "$(dirname "$0")/../.."
out="$PWD/target/pgo"
# rustc on Windows does not understand Git Bash paths.
if command -v cygpath >/dev/null; then out="$(cygpath -m "$out")"; fi
profdata="$(command -v llvm-profdata || find "$(rustc --print sysroot)" -name llvm-profdata -type f | head -n1)"
[ -n "$profdata" ] || { echo "llvm-profdata not found" >&2; exit 1; }
# rustcache does not see the profile's contents, so it must not be used here.
export RUSTC_WRAPPER=
# The sandbox would stop the training runs from writing their profiles.
export RHYZEN_NO_SANDBOX=1

RUSTFLAGS="-Cprofile-generate=$out/raw" cargo build --release --target-dir "$out/gen"
rm -rf "$out/raw"
mkdir -p "$out/raw"
# Set to a directory of DLLs to put beside the training build (software OpenGL).
if [ -n "${RHYZEN_TRAIN_DLLS:-}" ]; then cp "$RHYZEN_TRAIN_DLLS"/*.dll "$out/gen/release/"; fi
pages=(
  "tools/pgo/train.html"
  "https://news.ycombinator.com"
  "https://en.wikipedia.org/wiki/Rust_(programming_language)"
  "https://github.com/rust-lang/rust"
  "https://www.bbc.com/news"
  "https://developer.mozilla.org/en-US/docs/Web/JavaScript"
  "https://www.rust-lang.org/"
)
trained=0
for page in "${pages[@]}"; do
  echo "training: $page"
  if timeout 150 "$out/gen/release/rhyzen" "$page" --screenshot "$out/shot.png" >"$out/train.log" 2>&1; then
    trained=$((trained + 1))
  else
    echo "  skipped:"; tail -n 3 "$out/train.log"
  fi
done
[ "$trained" -gt 0 ] || { echo "no training page ran" >&2; exit 1; }
echo "trained on $trained of ${#pages[@]} pages"
"$profdata" merge -o "$out/rz.profdata" "$out/raw"
RUSTFLAGS="-Cprofile-use=$out/rz.profdata" cargo build --release --target-dir "$out/use"
echo "built $out/use/release/rhyzen"
