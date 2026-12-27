// The pinned toolchains and base images of every build, in a module without CDK so the build scripts' tests read
// the same values.

const NODE_VERSION = '26.14.0'
// server/go.mod's release, written here beside its archive's digest; scripts/cloud's tests compare the two.
const GO_VERSION = '1.27.5'
/**
 * The toolchains the builder runs, each the official linux-arm64 archive pinned by its SHA-256 (the release's
 * SHASUMS256.txt, go.dev's download list) and kept in the build cache: Node.js for the build scripts, and the Go
 * release every executable is built with.
 */
export const TOOLCHAINS = {
  node: {
    version: NODE_VERSION,
    url: `https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-arm64.tar.xz`,
    sha256: '99064162db575e6a4cf77a6c34ea278b41d535808078766ec6ebd833915e872b',
    bin: `/opt/node-v${NODE_VERSION}-linux-arm64/bin`,
  },
  go: {
    version: GO_VERSION,
    url: `https://go.dev/dl/go${GO_VERSION}.linux-arm64.tar.gz`,
    sha256: '6646f0fca41f88090aef3ebbfc2b93a80b33c329f16f8a140302809eea0ebbdb',
    bin: '/opt/go/bin',
  },
}
/**
 * The base images each image's Dockerfile names (`server/Control.Dockerfile`, `packages/runner/AgentCore.Dockerfile`),
 * pinned by digest and pulled from the public ECR registries under exactly these names.
 */
export const BASES = {
  worker: [
    'public.ecr.aws/lambda/provided:al2023@sha256:481e3ef0e0771fcb9db8a7e88415b3f1d1852b6da563b5e2cea5e379a9b392d3',
  ],
  runtime: [
    'public.ecr.aws/docker/library/node:26.14.0-bookworm-slim@sha256:c54438ba7af5c051f986abcbd084d07111a0c442343f3c27941806a4dddcb57c',
  ],
}
/**
 * The official Playwright image of the `@playwright/test` version the repository locks, pinned by digest: the
 * CI runs the browser checks in it (scripts/browser-container.mjs), since Playwright installs no browser dependencies
 * on Amazon Linux, and `pnpm verify` builds its check image from it (config/Checks.Dockerfile).
 */
export const BROWSER_IMAGE =
  'mcr.microsoft.com/playwright:v1.62.1-noble@sha256:dcc5531e97840b9b5e794f2814476b21571c5124a3fca2267d73041f56e7580e'
