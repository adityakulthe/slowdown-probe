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
  if strings -a "$bin" | grep -qF "$HOME"; then echo "$bin contains a local path"; exit 1; fi
  echo "$target: $size bytes"
done
echo "all checks passed"
