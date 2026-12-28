# jj-server with Litestream, for the kind test cluster (docs/s3.md §7, §9).
# SQLite mode: one image serves three containers of the StatefulSet: the
# restore init container, the Litestream sidecar and the jj-server container.
# PostgreSQL mode: the Deployment runs only the jj-server binary.
#
# Build (`nu scripts/jj-server-env.nu build` does this):
#   docker build --build-arg CARGO_BUILD_JOBS=2 -t layered-jj-server:44ce9be deploy/jj-server
# The build uses no file of the context: the source comes from Git.
# The image has the platform of the Docker host (linux/arm64 on an Apple
# machine). For amd64, add `--platform linux/amd64`.
#
# Pins. Bump each value together with its note.
# - Base images: the index digest that the upstream registry serves for
#   the tag (`docker buildx imagetools inspect <image>:<tag>`).
# - jj-server: the commit that crates/jj-layer-server/Cargo.toml pins.
# - Litestream: the version in mise.toml. Each SHA-256 is the value in
#   checksums.txt of the GitHub release v0.5.21. It equals the asset
#   digest of the GitHub API and the value in mise.lock.

# rust:1.100.1-bookworm. Rust 1.100.1 is the version in jj-server's
# rust-toolchain.toml at JJ_SERVER_REV.
ARG RUST_IMAGE=docker.io/library/rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d
# gcr.io/distroless/cc-debian12:nonroot (glibc, libgcc, CA certificates).
ARG RUNTIME_IMAGE=gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
ARG JJ_SERVER_REV=44ce9be3a2942893346a251dad0661abb235ab9b

FROM scratch AS litestream-arm64
ADD --checksum=sha256:9633042e7586712b44412c8e4326175cb27ffd23f44696a2cea82100685be066 \
    https://github.com/benbjohnson/litestream/releases/download/v0.5.21/litestream-0.5.21-linux-arm64.tar.gz \
    /litestream.tar.gz

FROM scratch AS litestream-amd64
ADD --checksum=sha256:c6bf22d41d4d33a1b7bdcab72babba74f412d20b3404ac4079dd32902c914cb6 \
    https://github.com/benbjohnson/litestream/releases/download/v0.5.21/litestream-0.5.21-linux-x86_64.tar.gz \
    /litestream.tar.gz

# BuildKit builds only the stage of the target architecture.
FROM litestream-${TARGETARCH} AS litestream-archive

FROM ${RUST_IMAGE} AS build
ARG JJ_SERVER_REPO=https://github.com/jj-vcs/jj-server
ARG JJ_SERVER_REV
# Parallel rustc jobs. The default 2 keeps the build light on a shared machine.
ARG CARGO_BUILD_JOBS=2
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
# --locked uses jj-server's Cargo.lock at that commit. jj-server reports
# the commit from Admin.GetServerInfo.
RUN JJ_SERVER_BUILD_COMMIT="${JJ_SERVER_REV}" cargo install --locked \
      --git "${JJ_SERVER_REPO}" --rev "${JJ_SERVER_REV}" --root /out jj-server
COPY --from=litestream-archive /litestream.tar.gz /tmp/litestream.tar.gz
RUN tar -xzf /tmp/litestream.tar.gz -C /out/bin litestream \
    && /out/bin/litestream version \
    && mkdir -m 0700 /out/data

FROM ${RUNTIME_IMAGE}
ARG JJ_SERVER_REV
LABEL org.opencontainers.image.revision="${JJ_SERVER_REV}"
COPY --from=build /out/bin/jj-server /out/bin/litestream /usr/local/bin/
COPY --from=build --chown=65532:65532 /out/data /data
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/jj-server"]
