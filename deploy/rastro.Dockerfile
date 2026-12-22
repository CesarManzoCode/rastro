# rastro image (contract §8): builds `rastro` in release with the locked dependencies and runs
# `rastro serve` as PID 1 on a slim Debian with nothing but the binary. Build context: the
# repository root (`docker build -f deploy/rastro.Dockerfile -t rastro:local .`).

FROM rust:1.98.1-slim-trixie AS build

# librdkafka is compiled by rdkafka-sys with its configure script and make (C and C++), and
# links zlib (feature `libz`), found through pkg-config.
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential pkg-config zlib1g-dev \
 && rm -rf /var/lib/apt/lists/*

# The image's toolchain is the one of rust-toolchain.toml; naming it skips the extra components
# (rustfmt, clippy) that the release build does not need.
ENV RUSTUP_TOOLCHAIN=1.98.1

WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p rastro --bin rastro \
 && install -D -m 0755 target/release/rastro /out/rastro

FROM debian:trixie-20261123-slim
COPY --from=build /out/rastro /usr/local/bin/rastro
ENTRYPOINT ["/usr/local/bin/rastro", "serve"]
