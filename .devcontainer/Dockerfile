# The container `git push` runs in (scripts/container-push.mjs), and nothing else: it has no Node.js, pnpm or Go.
# Builds and checks run on the machine or in the containers of `pnpm verify`.
FROM alpine:3.22

# libstdc++ is what the VS Code server needs to attach.
RUN apk add --no-cache \
        bash \
        ca-certificates \
        curl \
        git \
        git-lfs \
        github-cli \
        jq \
        lazygit \
        less \
        libstdc++ \
        openssh-client \
        ripgrep \
    && git lfs install --system

ENV SHELL=/bin/bash
