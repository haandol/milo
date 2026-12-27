# The image `pnpm verify` runs the checks in on a machine that cannot run them directly (compose.checks.yaml): the
# CI's Playwright image with the CI's Node.js and Go archives and the repository's pnpm. scripts/checks-container.mjs
# passes each version from the file that declares it; none is written here.
ARG BROWSER_IMAGE
# Compose alone, without a Docker socket: a test resolves compose.yaml with it.
FROM --platform=linux/arm64 public.ecr.aws/docker/library/docker:29-cli@sha256:cc8dfc3346c62e18fef4a763004e6a4a09edbe23c2796b5a531bc416fea27439 AS docker

FROM --platform=linux/arm64 ${BROWSER_IMAGE}
RUN apt-get update && apt-get install -y --no-install-recommends bubblewrap util-linux xz-utils \
    && rm -rf /var/lib/apt/lists/*
COPY --from=docker /usr/local/bin/docker /usr/local/bin/docker
COPY --from=docker /usr/local/libexec/docker/cli-plugins/docker-compose /usr/local/libexec/docker/cli-plugins/docker-compose

ARG NODE_URL
ARG NODE_SHA256
RUN curl -fsSL "$NODE_URL" -o /tmp/node.tar.xz && echo "$NODE_SHA256  /tmp/node.tar.xz" | sha256sum -c --status \
    && tar -xJf /tmp/node.tar.xz -C /usr/local --strip-components=1 --no-same-owner && rm /tmp/node.tar.xz
ARG GO_URL
ARG GO_SHA256
RUN curl -fsSL "$GO_URL" -o /tmp/go.tar.gz && echo "$GO_SHA256  /tmp/go.tar.gz" | sha256sum -c --status \
    && tar -xzf /tmp/go.tar.gz -C /usr/local --no-same-owner && rm /tmp/go.tar.gz
ARG PACKAGE_MANAGER
RUN npm install --global --no-fund --no-audit "$PACKAGE_MANAGER" && npm cache clean --force

# The sandbox refuses to isolate as root. A new cache volume starts as a copy of /cache, with its owner.
RUN install -d -o pwuser -g pwuser /cache /work /work/milo
ENV PATH=/usr/local/go/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    HOME=/home/pwuser GOTOOLCHAIN=local \
    GOCACHE=/cache/go-build GOMODCACHE=/cache/go-mod
USER pwuser
WORKDIR /work/milo
