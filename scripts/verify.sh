#!/bin/sh
# The only gate. Needs the pinned toolchain; no network.
set -eu
cd "$(dirname "$0")/.."
export CARGO_NET_OFFLINE=true
export RUSTFLAGS="--remap-path-prefix=$HOME=/home --remap-path-prefix=$(pwd)=/src"

cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked --quiet
[ "$(cargo tree --locked --edges all --prefix none | wc -l)" -eq 1 ] || { echo "a dependency was added"; exit 1; }

for target in aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
  cargo build --release --locked --quiet --target "$target"
  bin=target/$target/release/slowdown-probe
  size=$(wc -c < "$bin")
  [ "$size" -le 1572864 ] || { echo "$bin is too large: $size bytes"; exit 1; }
  # grep says 1 for "not found". Any other answer, also that it could not look, is a failure.
  found=0; LC_ALL=C grep -qaF -- "$HOME" "$bin" || found=$?
  [ "$found" -eq 1 ] || { echo "$bin contains a local path, or it could not be checked"; exit 1; }
  echo "$target: $size bytes"
done
echo "all checks passed"
