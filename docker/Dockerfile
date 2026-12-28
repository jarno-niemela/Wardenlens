# Wardenlens image (#69, ADR 0003/0004/0005/0006). Build from the repository root:
#   docker build -f docker/Dockerfile -t wardenlens:local .
# Every base image is pinned by digest (scripts/tests/docker.test.sh checks it). To update a pin, resolve the new
# tag with `docker buildx imagetools inspect <image:tag>`, review the change, and edit the digest below.
# scripts/tests/fixtures/dockerfile-stages.txt has every FROM line and every instruction of builder, ffmpeg-build, base, selftest and runtime: change it together with them.

# Builder: Rust toolchain of rust-toolchain.toml (1.100.0; rustup honours the copied file), a C compiler for
# rusqlite `bundled` and for the vendored AWS-LC of aws-lc-sys (gcc and libc headers come with the slim image; the
# `cc` builder needs no CMake, NASM or Go, ADR 0016 measurement M6).
FROM rust:1.100.0-slim-bookworm@sha256:bb875b0f8ce726053e259034848c471840e96bfe591fd52556178ae9a05e6126 AS builder
WORKDIR /src
# ADR 0016 section 7: always build the vendored AWS-LC, never a system library that build-script detection might find.
# Both names are set because the target-suffixed one wins over the plain one inside aws-lc-sys. .cargo/config.toml
# forces the same values, but cargo does not read it from outside the repository and a cargo `links` override bypasses
# it; this ENV is what covers the release build (scripts/tests/tls-build-pins.test.sh checks all three files).
ENV AWS_LC_SYS_USE_SYSTEM=0 \
    AWS_LC_SYS_USE_SYSTEM_x86_64_unknown_linux_gnu=0
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY crates ./crates
# The vendored, patched retina of [patch.crates-io] (ADR 0002 section 13, #155); the build fails without it.
COPY third_party ./third_party
# The camera catalogue is embedded in the CLI with include_str! (#67).
COPY cameras ./cameras
# wardenlens-tls is built here explicitly (ADR 0016, #497): aws-lc-sys must compile in this image (Debian's gcc) even
# before the CLI depends on the TLS crate (#295). No CI job builds this Dockerfile: the builder-stage build is run by
# the controller and recorded in PR #510.
RUN cargo build --release --locked -p wardenlens-cli -p wardenlens-tls

# UI bundle (#289, ADR 0010 sections 2 and 6): the wasm target and the pinned wasm-bindgen-cli, `cargo fetch --locked` (all
# targets; the network is available during an image build, the gate is not an image build) and then scripts/ui-build,
# which writes target/ui/dist (index.html, hashed assets and manifest.json). The same workspace inputs as the builder stage
# (the root Cargo.toml patches retina from third_party/, so every cargo command needs it) plus the two files that
# .dockerignore admits. The WORKDIR is distinctive on purpose: scripts/ui-build refuses a bundle that contains the
# build directory's path, and /src would match container paths that are harmless.
# UNTESTED in this repository's gate: building it needs the network and scripts/ui-build from task #283.
FROM rust:1.100.0-slim-bookworm@sha256:bb875b0f8ce726053e259034848c471840e96bfe591fd52556178ae9a05e6126 AS ui-build
WORKDIR /wardenlens-ui-build
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY third_party ./third_party
COPY cameras ./cameras
COPY scripts/ui-build ./scripts/ui-build
COPY docs/openapi.json ./docs/openapi.json
RUN rustup target add --toolchain 1.100.0 wasm32-unknown-unknown \
 && cargo install --locked wasm-bindgen-cli --version 0.2.130 \
 && cargo fetch --locked \
 && scripts/ui-build \
 && test -f target/ui/dist/manifest.json

# The video decoder (#817, ADR 0017 section 2 and Owner action 1): one static ffmpeg with the H.264 decoder, the MP4 reader, scaling and the pipe
# protocol, nothing else. LGPL-2.1-or-later. `make`, `nasm` and `xz-utils` stay in this stage. The archive is checked before it is unpacked. ENV and not
# ARG, so no --build-arg can change the pin. To update it: docs/deploy.md, "Updating ffmpeg".
FROM rust:1.100.0-slim-bookworm@sha256:bb875b0f8ce726053e259034848c471840e96bfe591fd52556178ae9a05e6126 AS ffmpeg-build
ENV FFMPEG_VERSION=8.1.4 \
    FFMPEG_SHA256=8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
WORKDIR /ffmpeg
RUN apt-get update \
 && apt-get install -y --no-install-recommends make nasm xz-utils \
 && rm -rf /var/lib/apt/lists/*
ADD https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz ffmpeg.tar.xz
RUN echo "${FFMPEG_SHA256}  ffmpeg.tar.xz" | sha256sum --check --strict - \
 && mkdir src \
 && tar -xJf ffmpeg.tar.xz -C src --strip-components=1
# The configure line of ADR 0017 Appendix A, word for word.
RUN cd src \
 && ./configure --disable-everything --disable-autodetect --disable-network --disable-doc --disable-ffplay --disable-ffprobe --disable-avdevice \
      --disable-swresample --disable-debug --enable-decoder=h264 --enable-parser=h264 --enable-demuxer=mov --enable-protocol=pipe \
      --enable-filter=scale,fps,format --enable-encoder=rawvideo --enable-muxer=rawvideo --extra-cflags=-fstack-protector-strong --extra-ldexeflags=-static \
 && make -j"$(nproc)" ffmpeg
# What goes into the image: the program, the licence text, and where the source is and how it was built.
RUN install -D -m 0755 src/ffmpeg /out/libexec/ffmpeg \
 && install -D -m 0644 src/COPYING.LGPLv2.1 /out/licence/COPYING.LGPLv2.1 \
 && { echo "ffmpeg ${FFMPEG_VERSION}, LGPL-2.1-or-later, not modified. Source:"; \
      echo "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz"; \
      echo "sha256 ${FFMPEG_SHA256}"; \
      /out/libexec/ffmpeg -version | grep '^configuration: '; \
      dpkg-query -W -f='It contains the static C library of Debian, glibc ${Version}, LGPL-2.1-or-later. Source: https://sources.debian.org/src/glibc/\n' libc6-dev; \
    } > /out/licence/SOURCE \
 && grep -q '^configuration: ' /out/licence/SOURCE \
 && grep -q 'glibc [0-9]' /out/licence/SOURCE \
 && chmod 0644 /out/licence/SOURCE

# Test executables of the crate that uses openat2 / renameat2 (ADR 0005 section 11), built here and run by
# `scripts/docker-selftest` in the runtime image, under the container runtime's seccomp profile.
FROM builder AS fsutil-tests-build
RUN mkdir /out \
 && cargo test --release --locked -p wardenlens-fsutil --no-run 2>&1 \
  | sed -n 's/^ *Executable .*(\(target\/[^)]*\))$/\1/p' \
  | while read -r exe; do cp "$exe" /out/; done \
 && test -n "$(ls /out)"

# The decoder's tests (#817), also for `scripts/docker-selftest`: the test executables of the launcher and the supervisor under names without a hash, and
# the static C programs that run in place of ffmpeg. The runtime image has no compiler and gets none of this.
FROM builder AS decoder-tests-build
RUN mkdir -p /out/tests /out/programs \
 && cargo test --release --locked -p wardenlens-cli -p wardenlens-decode --no-run --test decode_child_816 --test decode_child_adversary_816 \
      --test real_decoder --test decode_adversary_816 --test decode_adversary_816_r2 --test decoder_delay > /out/build.log 2>&1 \
  || { cat /out/build.log; exit 1; }
RUN sed -n 's/^ *Executable tests\/\([a-z0-9_]*\)\.rs (\(target\/[^)]*\))$/\1 \2/p' /out/build.log \
  | while read -r name exe; do cp "$exe" "/out/tests/$name" || exit 1; done \
 && for name in decode_child_816 decode_child_adversary_816 real_decoder decode_adversary_816 decode_adversary_816_r2 decoder_delay; do \
      test -x "/out/tests/$name" || { echo "the test $name was not built"; cat /out/build.log; exit 1; }; done \
 && echo 'int main(void) { return 0; }' > /out/empty.c \
 && for source in /out/empty.c crates/wardenlens-cli/tests/decode_child/*.c; do \
      gcc -static -O1 -pthread -o "/out/programs/$(basename "$source" .c)" "$source" || exit 1; done

# Runtime base: the CUDA base image (ADR 0003), CA certificates, the decoder, a fixed non-root uid. The self-test image and the service image both
# start here, so they have the same decoder file.
# The recording volumes and /var/lib/wardenlens must be owned by this uid on the host (docs/deploy.md).
FROM nvidia/cuda:12.9.1-base-ubuntu24.04@sha256:29e5e3425e2e0f5a4e97c9fb4695ba4887cd78210a43cf94c3bcafc6ab01c5e6 AS base
ENV NVIDIA_DRIVER_CAPABILITIES=compute,video,utility
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --system --gid 10001 wardenlens \
 && useradd --system --uid 10001 --gid 10001 --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin wardenlens
# Owned by root, so the service uid cannot replace what it executes. Without a decoder every event is shown and the recording goes on (docs/deploy.md).
COPY --from=ffmpeg-build --chown=0:0 /out/libexec/ /usr/local/libexec/wardenlens/
COPY --from=ffmpeg-build --chown=0:0 /out/licence/ /usr/local/share/licenses/ffmpeg/

# Self-test image (not the default target): the fsutil tests, and the decoder's with the service's own binary. The default user is the service uid;
# scripts/docker-selftest overrides it for the fsutil tests with the host uid (--user) so the bind-mounted temporary directory is writable.
FROM base AS selftest
COPY --from=builder /src/target/release/wardenlens /usr/local/bin/wardenlens
COPY --from=fsutil-tests-build /out/ /selftest/fsutil/
COPY --from=decoder-tests-build /out/tests/ /selftest/decoder/
COPY --from=decoder-tests-build /out/programs/ /selftest/programs/
USER 10001:10001

# The service image (the default target, last stage). The entrypoint checks the key file, then serves.
FROM base AS runtime
COPY --from=builder /src/target/release/wardenlens /usr/local/bin/wardenlens
# The UI bundle, its own read-only layer at the path of docs/config.docker.toml (`ui.assets_dir`, ADR 0010 section 6).
COPY --from=ui-build /wardenlens-ui-build/target/ui/dist/ /usr/local/share/wardenlens/ui/
COPY docker/entrypoint.sh /usr/local/bin/wardenlens-entrypoint
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/wardenlens-entrypoint"]
CMD ["serve"]
