# The Code Runtime image. Supply the verified checkout of the tools tools.lock.json pins with --build-context
# milo-tools=<checkout> (scripts/cloud/tools-context.mjs and bun run tools:prepare check its plugin versions) and the
# executables scripts/cloud/build-go.mjs built with --build-context milo-executables=<directory>: Milo's
# own code is those static linux/arm64 Go executables, built once per release with the zips' settings and flags;
# nothing compiles in this image. The release builds the `runtime` target; `development` is the local one.

# Node.js stays for the Codex CLI, the hook runner, probes and previews.
FROM --platform=linux/arm64 public.ecr.aws/docker/library/node:26.14.0-bookworm-slim@sha256:c54438ba7af5c051f986abcbd084d07111a0c442343f3c27941806a4dddcb57c AS runtime

# Headless Chromium and CJK fonts capture declared previews and drive UI tests inside the same isolation as checks.
RUN apt-get update && apt-get install -y --no-install-recommends \
    bubblewrap util-linux git ca-certificates bash coreutils \
    chromium fonts-noto-cjk \
    && rm -rf /var/lib/apt/lists/* \
    && npm install --global pnpm@11.25.0 @openai/codex@0.177.1 \
    && npm cache clean --force

# Generated commands have a fixed PATH; the pinned native sandbox helper must be on that sealed path.
RUN node --input-type=module -e 'import {createRequire} from "node:module"; import {dirname,join} from "node:path"; import {realpathSync,accessSync,symlinkSync,constants} from "node:fs"; const load=createRequire(realpathSync("/usr/local/bin/codex")); const root=dirname(load.resolve("@openai/codex-linux-arm64/package.json")); const binary=join(root,"vendor/aarch64-unknown-linux-musl/bin/codex"); accessSync(binary,constants.X_OK); symlinkSync(binary,"/usr/local/bin/codex-linux-sandbox")'

# The model catalog bundled with the pinned Codex. The runtime takes the configured model's entry from it, since
# Codex does not know a model by its inference profile name.
RUN mkdir -p /opt/milo && export CODEX_HOME=/tmp/codex-home && mkdir "$CODEX_HOME" \
    && codex debug models --bundled > /opt/milo/codex-models.json \
    && node -e 'if(!JSON.parse(require("node:fs").readFileSync("/opt/milo/codex-models.json","utf8")).models.length)process.exit(1)' \
    && chmod 0444 /opt/milo/codex-models.json && rm -rf "$CODEX_HOME"

# The pinned mise (release asset digest, also in its SHASUMS256.txt) installs only the language tools an adopted
# profile declares. It stays off the fixed PATH of generated commands; the runner calls it by this absolute path.
RUN node --input-type=module -e 'import {createHash} from "node:crypto"; import {mkdirSync,writeFileSync} from "node:fs"; const version="2026.11.16", digest="cb484b78fe80fcb6af23eb622659e883ceed2767d30181e677ae43a3247d5586"; const response=await fetch(`https://github.com/jdx/mise/releases/download/v${version}/mise-v${version}-linux-arm64`); if(!response.ok) process.exit(1); const binary=Buffer.from(await response.arrayBuffer()); if(createHash("sha256").update(binary).digest("hex")!==digest) process.exit(1); mkdirSync("/usr/local/libexec/milo",{recursive:true,mode:0o755}); writeFileSync("/usr/local/libexec/milo/mise",binary,{mode:0o755})'

WORKDIR /opt/milo
# The ontology check a round runs with Node inside the isolation, at the path the worker reads it from.
COPY packages/runner/assets/ontology-check.mjs ./packages/runner/assets/ontology-check.mjs

COPY --from=milo-tools /plugins/adr-writer /opt/milo/tools/adr-writer
COPY --from=milo-tools /plugins/ontology-writer /opt/milo/tools/ontology-writer
COPY --from=milo-tools /LICENSE /opt/milo/tools/LICENSE

# The executables change with every commit, so they come after the layers that do not.
COPY --from=milo-executables --chmod=0555 runtime runtime-worker /opt/milo/bin/
ARG MILO_REVISION
RUN node -e 'const fs=require("node:fs");const revision=process.argv[1];if(!/^[a-f0-9]{40}$/.test(revision))process.exit(1);fs.writeFileSync("/opt/milo/revision",revision+"\n",{mode:0o444})' "$MILO_REVISION" \
    && mkdir -p /var/lib/milo-runtime/tasks \
    && chown -R node:node /var/lib/milo-runtime

ENV NODE_ENV=production
USER node
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
    CMD node -e 'fetch("http://127.0.0.1:8080/ping").then(r=>{if(!r.ok)process.exit(1)}).catch(()=>process.exit(1))'
CMD ["/opt/milo/bin/runtime"]

# Compose's development runtime, `bun run test:runtime` and `bun run test:flow`: the production image with the
# development assembly, the native gate and the delivery flows, which the release image does not carry.
FROM runtime AS development
COPY --from=milo-executables --chmod=0555 runtime-development runtime-verify fixtureserver /opt/milo/bin/
CMD ["/opt/milo/bin/runtime-development"]
