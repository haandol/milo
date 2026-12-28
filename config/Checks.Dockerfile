# The image `bun run verify` runs the checks in on a machine that cannot run them directly (compose.checks.yaml): the
# Code Runtime's pinned base and the CI's Bun and Go archives. It has no Node.js: no check needs one.
# scripts/checks-container.mjs passes each version from the file that declares it; none is written here.
ARG BASE_IMAGE
# Compose alone, without a Docker socket: a test resolves compose.yaml with it.
FROM --platform=linux/arm64 public.ecr.aws/docker/library/docker:29-cli@sha256:cc8dfc3346c62e18fef4a763004e6a4a09edbe23c2796b5a531bc416fea27439 AS docker

FROM --platform=linux/arm64 ${BASE_IMAGE}
RUN apt-get update && apt-get install -y --no-install-recommends \
        bubblewrap ca-certificates curl git python3 util-linux \
    && rm -rf /var/lib/apt/lists/*
COPY --from=docker /usr/local/bin/docker /usr/local/bin/docker
COPY --from=docker /usr/local/libexec/docker/cli-plugins/docker-compose /usr/local/libexec/docker/cli-plugins/docker-compose

ARG GO_URL
ARG GO_SHA256
RUN curl -fsSL "$GO_URL" -o /tmp/go.tar.gz && echo "$GO_SHA256  /tmp/go.tar.gz" | sha256sum -c --status \
    && tar -xzf /tmp/go.tar.gz -C /usr/local --no-same-owner && rm /tmp/go.tar.gz
ARG BUN_URL
ARG BUN_SHA256
RUN curl -fsSL "$BUN_URL" -o /tmp/bun.tgz && echo "$BUN_SHA256  /tmp/bun.tgz" | sha256sum -c --status \
    && tar -xzf /tmp/bun.tgz -C /usr/local --no-same-owner --strip-components=1 package/bin/bun \
    && ln -s bun /usr/local/bin/bunx && rm /tmp/bun.tgz

# The sandbox refuses to isolate as root. A new cache volume starts as a copy of /cache, with its owner.
RUN useradd --create-home --uid 1000 milo && install -d -o milo -g milo /cache /work /work/milo
ENV PATH=/usr/local/go/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    HOME=/home/milo GOTOOLCHAIN=local \
    GOCACHE=/cache/go-build GOMODCACHE=/cache/go-mod BUN_INSTALL_CACHE_DIR=/cache/bun
USER milo
WORKDIR /work/milo
