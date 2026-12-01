# The Nexus server as a small image: one static program, its two folders, and nothing else.
# Build from the top of the repository (it links the shared library in core/):
#   docker build -f server/Dockerfile -t nexus-music-server .
# The same Rust version as docker/dev.Dockerfile and the relay.
ARG RUST_VERSION=1.100.0
FROM rust:${RUST_VERSION}-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY core core
COPY server server
# The build's own folder and Cargo's downloads are caches that every build of this image
# shares (BuildKit, Docker's builder since 23), so no image build leaves a whole release
# build behind it in Docker's build cache. A cache is not part of the layer: the program is
# copied out of it in the same step. One build at a time uses each (`sharing=locked`).
# `docker builder prune` empties them; the next build then starts from nothing, as before.
# Cargo takes a crate of this repository as built when its files are no newer than the build
# kept, and an archive's files carry their commit's time: an older commit built after a newer
# one would be given the newer program. So what was built of core and the server is removed
# first, whatever any clock says, and both are always compiled again; only what crates.io
# gave is kept.
RUN --mount=type=cache,id=nexus-music-server-target,sharing=locked,target=/src/server/target \
    --mount=type=cache,id=nexus-music-server-cargo-registry,sharing=locked,target=/usr/local/cargo/registry \
    --mount=type=cache,id=nexus-music-server-cargo-git,sharing=locked,target=/usr/local/cargo/git \
    cargo clean --release --locked --manifest-path server/Cargo.toml -p nexus-music-server -p nexus-core \
    && cargo build --release --locked --manifest-path server/Cargo.toml \
    && mkdir -p /out/data /out/state /out/tmp && chmod 700 /out/tmp \
    && cp server/target/release/nexus-music-server /out/nexus-music-server

FROM scratch
COPY --from=build /out/nexus-music-server /nexus-music-server
# The data and the store kept apart (design 13.2): mount a folder of the machine's own disk
# on each. They are made here only so that the program finds them if none is mounted.
COPY --from=build --chown=65532:65532 /out/data /data
COPY --from=build --chown=65532:65532 /out/state /state
# A temporary folder of its own (S22), the server's user's alone. The program needs none:
# SQLite keeps its temporary storage in memory (`store::data::connect`). It is here so that
# nothing in the program, or in a library it uses, ever finds the machine without one.
COPY --from=build --chown=65532:65532 /out/tmp /tmp
# Runs as nobody in particular, owning only its two folders.
USER 65532:65532
EXPOSE 8080
# The container's own check: hello on this machine's loopback, and the id it keeps.
HEALTHCHECK --interval=30s --timeout=10s --start-period=10s --retries=3 CMD ["/nexus-music-server", "health"]
# At this slice it holds nothing worth a tidy shutdown, so stopping it is immediate. (When
# it keeps data, it is stopped with a signal it answers by finishing what it is writing.)
STOPSIGNAL SIGKILL
ENTRYPOINT ["/nexus-music-server"]
