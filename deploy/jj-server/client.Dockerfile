# Test client image for jj-server's TokenReview auth in kind (docs/s3.md §8,
# "TokenReview and TLS", deploy/jj-server/sandbox.yaml): jj-layer-server and
# the dup-write example of crates/jj-layer-server, for Linux. The host
# binaries do not run in the kind node (macOS on the host, linux/arm64 in
# kind), so the build is in Docker.
#
# Build (`nu scripts/jj-server-env.nu build-client` does this). The context
# is the repo root; client.Dockerfile.dockerignore lets in only the sources
# of the build:
#   docker build -f deploy/jj-server/client.Dockerfile --build-arg CARGO_BUILD_JOBS=2 -t layered-jj-layer-client:local .
#
# Pins. Bump each value together with its note.
# - Base images: the index digest that the upstream registry serves for
#   the tag (`docker buildx imagetools inspect <image>:<tag>`).
# - The crates: Cargo.lock and crates/jj-layer-server/Cargo.lock (--locked).

# rust:1.100.1-bookworm, the same pin as deploy/jj-server/Dockerfile and
# the Rust version of mise.toml.
ARG RUST_IMAGE=docker.io/library/rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d
# gcr.io/distroless/cc-debian12:debug-nonroot: glibc and libgcc as in the
# server image, plus busybox (/busybox/sleep keeps the pod up; the test
# copies files in with /busybox/tee).
ARG RUNTIME_IMAGE=gcr.io/distroless/cc-debian12:debug-nonroot@sha256:923320b891f20d5f4bd43ed3a72eeee2f3323d481d6f4bd8d0b2c96d1c0758bc

FROM ${RUST_IMAGE} AS build
# Parallel rustc jobs. The default 2 keeps the build light on a shared machine.
ARG CARGO_BUILD_JOBS=2
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY crates/jj-layer crates/jj-layer
COPY crates/jj-layer-server crates/jj-layer-server
RUN cargo build --release --locked \
      --manifest-path crates/jj-layer-server/Cargo.toml \
      --bin jj-layer-server --example dup-write \
    && mkdir /out \
    && cp crates/jj-layer-server/target/release/jj-layer-server \
          crates/jj-layer-server/target/release/examples/dup-write /out/

FROM ${RUNTIME_IMAGE}
COPY --from=build /out/jj-layer-server /out/dup-write /usr/local/bin/
USER 65532:65532
