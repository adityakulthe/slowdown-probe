FROM rust:1.100.0-alpine@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33 AS build
# Use the image's own toolchain; rust-toolchain.toml would download a second one.
ENV RUSTUP_TOOLCHAIN=1.100.0
WORKDIR /src
COPY . .
RUN cargo build --release --locked && cp target/release/slowdown-probe /slowdown-probe

FROM scratch
COPY --from=build /slowdown-probe /slowdown-probe
USER 65532:65532
# The probe keeps no state, and as PID 1 it would ignore SIGTERM. Use `docker run --init` for Ctrl-C.
STOPSIGNAL SIGKILL
ENTRYPOINT ["/slowdown-probe"]
CMD ["--serve", "--listen", "::"]
