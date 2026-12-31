# The image `bun run verify` runs the checks in on a machine that cannot run them directly (compose.checks.yaml): the
# Code Runtime's pinned base and the CI's archives of Bun, Rust and cargo-deny. It has no Node.js: no check needs one.
# scripts/checks-container.mjs passes each version from the file that declares it; none is written here.
ARG BASE_IMAGE
# Compose alone, without a Docker socket: a test resolves compose.yaml with it.
FROM --platform=linux/arm64 public.ecr.aws/docker/library/docker:29-cli@sha256:cc8dfc3346c62e18fef4a763004e6a4a09edbe23c2796b5a531bc416fea27439 AS docker

FROM --platform=linux/arm64 ${BASE_IMAGE}
# The C compiler is for `ring`, and links the build scripts and macros cargo runs.
RUN apt-get update && apt-get install -y --no-install-recommends \
        bubblewrap ca-certificates curl gcc git libc6-dev python3 util-linux xz-utils \
    && rm -rf /var/lib/apt/lists/*
COPY --from=docker /usr/local/bin/docker /usr/local/bin/docker
COPY --from=docker /usr/local/libexec/docker/cli-plugins/docker-compose /usr/local/libexec/docker/cli-plugins/docker-compose

# Each archive as four words: its directory, how many leading directories it loses, its digest and its address.
ARG TOOLCHAINS
RUN set -- $TOOLCHAINS; while [ "$#" -gt 0 ]; do \
        curl -fsSL "$4" -o /tmp/archive && echo "$3  /tmp/archive" | sha256sum -c --status && mkdir -p "$1" \
            && tar -xf /tmp/archive -C "$1" --strip-components="$2" --no-same-owner || exit 1; \
        rm /tmp/archive; shift 4; \
    done
ARG TOOLCHAIN_PATH
ENV PATH=${TOOLCHAIN_PATH}:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN ln -s "$(command -v bun)" /usr/local/bin/bunx

# The sandbox refuses to isolate as root. A new cache volume starts as a copy of /cache, with its owner.
RUN useradd --create-home --uid 1000 milo && install -d -o milo -g milo /cache /work /work/milo
# The volume at /cache keeps the downloads and what cargo compiled of the libraries from outside, which checks-hold links
# at /work/target. The server's own crates compile anew in every run, so nothing is kept to compile them incrementally.
COPY checks-hold.sh /usr/local/bin/checks-hold
ENV HOME=/home/milo CARGO_HOME=/cache/cargo CARGO_TARGET_DIR=/work/target CARGO_INCREMENTAL=0 BUN_INSTALL_CACHE_DIR=/cache/bun
USER milo
WORKDIR /work/milo
