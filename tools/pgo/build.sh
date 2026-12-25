#!/usr/bin/env bash
# Profile-guided release build: build instrumented, run typical pages, rebuild.
# Needs a display (the browser renders each page) and `llvm-profdata`.
# The browser ends up at target/pgo/use/release/rhyzen.
set -euo pipefail
cd "$(dirname "$0")/../.."
out="$PWD/target/pgo"
profdata="$(command -v llvm-profdata || find "$(rustc --print sysroot)" -name llvm-profdata -type f | head -n1)"
[ -n "$profdata" ] || { echo "llvm-profdata not found" >&2; exit 1; }
# rustcache does not see the profile's contents, so it must not be used here.
export RUSTC_WRAPPER=

RUSTFLAGS="-Cprofile-generate=$out/raw" cargo build --release --target-dir "$out/gen"
rm -rf "$out/raw"
pages=(
  "tools/pgo/train.html"
  "https://news.ycombinator.com"
  "https://en.wikipedia.org/wiki/Rust_(programming_language)"
  "https://github.com/rust-lang/rust"
  "https://www.bbc.com/news"
  "https://developer.mozilla.org/en-US/docs/Web/JavaScript"
  "https://www.rust-lang.org/"
)
for page in "${pages[@]}"; do
  echo "training: $page"
  timeout 150 "$out/gen/release/rhyzen" "$page" --screenshot "$out/shot.png" >/dev/null 2>&1 || echo "  skipped"
done
"$profdata" merge -o "$out/rz.profdata" "$out/raw"
RUSTFLAGS="-Cprofile-use=$out/rz.profdata" cargo build --release --target-dir "$out/use"
echo "built $out/use/release/rhyzen"
