# Rust house rules for this repository

1. The toolchain is pinned in `rust-toolchain.toml`; `Cargo.lock` is committed and builds use `--locked`.
2. `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` (`all` + `pedantic`) must pass.
3. No `unwrap`, `expect` or `panic!` outside tests. `unsafe` is forbidden.
4. A number that could not be read is a typed `Missing`, never a zero.
5. The classifier is a pure function; a new rule starts with a failing test.
6. No dependencies. Every socket has a timeout.
7. `./scripts/verify.sh` is the only gate.
