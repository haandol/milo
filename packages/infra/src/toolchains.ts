// The pinned toolchains and base images of every build, in a module without CDK so the build scripts' tests read
// the same values.

// package.json's release; scripts/cloud's tests compare the two, and the Code Runtime image's Bun with them.
const BUN_VERSION = '1.4.2'
// server/go.mod's release, written here beside its archive's digest; scripts/cloud's tests compare the two.
const GO_VERSION = '1.27.5'
/**
 * The toolchains the builder runs, each the official linux-arm64 archive pinned by its SHA-256 (the npm registry's
 * package of the Bun release, go.dev's download list) and kept in the build cache: Bun for the build scripts, and
 * the Go release every executable is built with.
 */
export const TOOLCHAINS = {
  bun: {
    version: BUN_VERSION,
    url: `https://registry.npmjs.org/@oven/bun-linux-aarch64/-/bun-linux-aarch64-${BUN_VERSION}.tgz`,
    sha256: '9ab3970a19660b5cd089f17fb021d900e1ca1b988dafd461d66d0a0ff4d6eac4',
    directory: '/opt/bun',
    bin: '/opt/bun/package/bin',
  },
  go: {
    version: GO_VERSION,
    url: `https://go.dev/dl/go${GO_VERSION}.linux-arm64.tar.gz`,
    sha256: '6646f0fca41f88090aef3ebbfc2b93a80b33c329f16f8a140302809eea0ebbdb',
    directory: '/opt',
    bin: '/opt/go/bin',
  },
}
/**
 * The base images each image's Dockerfile names (`server/Control.Dockerfile`, `packages/runner/AgentCore.Dockerfile`),
 * pinned by digest and pulled from the public ECR registries under exactly these names. The runtime's Node.js image
 * gives target repositories theirs; Milo runs on none of it.
 */
export const BASES = {
  worker: [
    'public.ecr.aws/lambda/provided:al2023@sha256:481e3ef0e0771fcb9db8a7e88415b3f1d1852b6da563b5e2cea5e379a9b392d3',
  ],
  runtime: [
    'public.ecr.aws/docker/library/node:26.14.0-bookworm-slim@sha256:c54438ba7af5c051f986abcbd084d07111a0c442343f3c27941806a4dddcb57c',
    'public.ecr.aws/docker/library/debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c',
  ],
}
