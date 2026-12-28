# The Code Runtime image. Supply the verified checkout of the tools tools.lock.json pins with --build-context
# milo-tools=<checkout> (scripts/cloud/tools-context.mjs and bun run tools:prepare check its plugin versions) and the
# executables scripts/cloud/build-go.mjs built with --build-context milo-executables=<directory>: Milo's
# own code is those static linux/arm64 Go executables, built once per release with the zips' settings and flags;
# nothing compiles in this image. The release builds the `runtime` target; `development` is the local one.

# Node.js and its package managers, only for the commands of target repositories. Nothing of Milo runs on them:
# `bun run test:runtime` passes with this Node.js made unusable.
FROM --platform=linux/arm64 public.ecr.aws/docker/library/node:26.14.0-bookworm-slim@sha256:c54438ba7af5c051f986abcbd084d07111a0c442343f3c27941806a4dddcb57c AS node
RUN npm install --global pnpm@11.25.0 && npm cache clean --force \
    && rm /usr/local/bin/docker-entrypoint.sh

# The published executables Milo runs, each pinned by its SHA-256: Bun, the Codex CLI's native build and mise.
FROM --platform=linux/arm64 public.ecr.aws/docker/library/debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS downloads
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
RUN mkdir -p /out/bin /out/lib/codex /out/libexec/milo \
    && fetch() { curl -fsSL --retry 3 "$1" -o "$3" && echo "$2  $3" | sha256sum -c --status; } \
    && fetch https://registry.npmjs.org/@oven/bun-linux-aarch64/-/bun-linux-aarch64-1.4.2.tgz \
        9ab3970a19660b5cd089f17fb021d900e1ca1b988dafd461d66d0a0ff4d6eac4 /tmp/bun.tgz \
    && tar -xzf /tmp/bun.tgz -C /out --no-same-owner --strip-components=1 package/bin/bun \
    && ln -s bun /out/bin/bunx \
    && fetch https://registry.npmjs.org/@openai/codex/-/codex-0.177.1-linux-arm64.tgz \
        b2bbde9e66367ec499d9b59dbeac1757f5634ac2f1c68f40c52a9dcb1a832756 /tmp/codex.tgz \
    && tar -xzf /tmp/codex.tgz -C /out/lib/codex --no-same-owner --strip-components=3 \
        package/vendor/aarch64-unknown-linux-musl \
    && fetch https://github.com/jdx/mise/releases/download/v2026.11.16/mise-v2026.11.16-linux-arm64 \
        cb484b78fe80fcb6af23eb622659e883ceed2767d30181e677ae43a3247d5586 /out/libexec/milo/mise \
    && chmod 0755 /out/libexec/milo/mise \
    # The name Codex re-enters its sandbox by. Generated commands have a fixed PATH, so it must be on that path.
    && ln -s ../lib/codex/bin/codex /out/bin/codex && ln -s ../lib/codex/bin/codex /out/bin/codex-linux-sandbox

FROM --platform=linux/arm64 public.ecr.aws/docker/library/debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS runtime

# Headless Chromium and CJK fonts capture declared previews and drive UI tests inside the same isolation as checks.
# libatomic1 is what Node.js links.
RUN apt-get update && apt-get install -y --no-install-recommends \
    bubblewrap util-linux git ca-certificates bash coreutils \
    chromium fonts-noto-cjk libatomic1 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --shell /bin/bash --uid 1000 milo

# Bun runs Milo's own scripts in the isolation and those of the pinned plugins, whose skills call it by name. mise
# installs only the language tools an adopted profile declares; it stays off the fixed PATH of generated commands,
# and the runner calls it by its absolute path.
COPY --from=downloads /out/ /usr/local/

# The model catalog bundled with the pinned Codex. The runtime takes the configured model's entry from it, since
# Codex does not know a model by its inference profile name.
RUN mkdir -p /opt/milo && export CODEX_HOME=/opt/codex-home && mkdir "$CODEX_HOME" \
    && codex debug models --bundled > /opt/milo/codex-models.json \
    && bun -e 'if(!(await Bun.file("/opt/milo/codex-models.json").json()).models.length)process.exit(1)' \
    && chmod 0444 /opt/milo/codex-models.json && rm -rf "$CODEX_HOME"

COPY --from=node /usr/local/ /usr/local/

WORKDIR /opt/milo
# The ontology check a round runs with Bun inside the isolation, at the path the worker reads it from.
COPY packages/runner/assets/ontology-check.mjs ./packages/runner/assets/ontology-check.mjs

COPY --from=milo-tools /plugins/adr-writer /opt/milo/tools/adr-writer
COPY --from=milo-tools /plugins/ontology-writer /opt/milo/tools/ontology-writer
COPY --from=milo-tools /LICENSE /opt/milo/tools/LICENSE

# The executables change with every commit, so they come after the layers that do not.
COPY --from=milo-executables --chmod=0555 runtime runtime-worker /opt/milo/bin/
ARG MILO_REVISION
RUN echo "$MILO_REVISION" | grep -Eqx '[a-f0-9]{40}' \
    && echo "$MILO_REVISION" > /opt/milo/revision && chmod 0444 /opt/milo/revision \
    && mkdir -p /var/lib/milo-runtime/tasks \
    && chown -R milo:milo /var/lib/milo-runtime

USER milo
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
    CMD bun -e 'process.exit((await fetch("http://127.0.0.1:8080/ping")).ok ? 0 : 1)'
CMD ["/opt/milo/bin/runtime"]

# Compose's development runtime, `bun run test:runtime` and `bun run test:flow`: the production image with the
# development assembly, the native gate and the delivery flows, which the release image does not carry.
FROM runtime AS development
COPY --from=milo-executables --chmod=0555 runtime-development runtime-verify fixtureserver /opt/milo/bin/
CMD ["/opt/milo/bin/runtime-development"]
