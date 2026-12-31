// The pinned toolchains and base images of every build, in a module without CDK so the build scripts' tests read
// the same values.

// package.json's release; scripts/cloud's tests compare the two, and the Code Runtime image's Bun with them.
const BUN_VERSION = '1.4.2'
// server/rust-toolchain.toml's release, written here beside its archives' digests; scripts/cloud's tests compare the
// two. The date is the one under which the release was published.
const RUST_VERSION = '1.101.0'
const RUST_DATE = '2026-12-24'
const rustArchive = (component: string, target: string, sha256: string): Archive => ({
  url: `https://static.rust-lang.org/dist/${RUST_DATE}/${component}-${RUST_VERSION}-${target}.tar.xz`,
  sha256,
})
const LINUX = 'aarch64-unknown-linux-gnu'

export type Archive = { url: string; sha256: string }
/** One release of a toolchain: its archives, unpacked into one directory without their first `strip` directories. */
export type Toolchain = {
  version: string
  archives: Archive[]
  directory: string
  strip: number
  bin: string
}

/**
 * The toolchains the builder runs, from the official linux-arm64 archives, each pinned by its SHA-256 (the npm
 * registry's package of the Bun release, the manifest `channel-rust-<version>.toml` of the Rust release) and kept in
 * the build cache: Bun for the build scripts, and the Rust release every executable is built with, as its compiler,
 * cargo, and the standard libraries of the build host and of the executables.
 */
export const TOOLCHAINS = {
  bun: {
    version: BUN_VERSION,
    archives: [
      {
        url: `https://registry.npmjs.org/@oven/bun-linux-aarch64/-/bun-linux-aarch64-${BUN_VERSION}.tgz`,
        sha256: '9ab3970a19660b5cd089f17fb021d900e1ca1b988dafd461d66d0a0ff4d6eac4',
      },
    ],
    directory: '/opt/bun',
    strip: 1,
    bin: '/opt/bun/bin',
  },
  rust: {
    version: RUST_VERSION,
    archives: [
      rustArchive('rustc', LINUX, 'accc191a7172350b5e14938f3469e56eabd61be07633546dbd7d8191d226a16a'),
      rustArchive('cargo', LINUX, '4fcfeadf7d1bf075a53fc34f2aa9bbecb8e31eb67b94703238b7c74ce6583dd8'),
      rustArchive('rust-std', LINUX, 'dab6c2ead08407a4c2ab2b28939811caa30d52d5119ef514f38cbef621748926'),
      rustArchive(
        'rust-std',
        'aarch64-unknown-linux-musl',
        '3202ef1435128e17bfea24abbd542467c1028b9769682b9868f0142b37c85b74'
      ),
    ],
    directory: '/opt/rust',
    strip: 2,
    bin: '/opt/rust/bin',
  },
} satisfies Record<string, Toolchain>

const DENY_VERSION = '0.22.3'
const denyArchive = (target: string, sha256: string): Archive => ({
  url: `https://github.com/EmbarkStudios/cargo-deny/releases/download/${DENY_VERSION}/cargo-deny-${DENY_VERSION}-${target}.tar.gz`,
  sha256,
})
/** cargo-deny for a developer who runs the checks directly on macOS. */
export const DENY_MACOS = denyArchive(
  'aarch64-apple-darwin',
  'be9bf38764d7b87998a27cd1897e507161bd6ac18fca12609cb292b6853ba4c9'
)
/**
 * The toolchains the repository's checks run: the builder's, with Rust's linter, formatter and the standard library
 * of the plugin's WebAssembly checker, and cargo-deny, which judges the crates.
 */
export const CHECK_TOOLCHAINS = {
  bun: TOOLCHAINS.bun,
  rust: {
    ...TOOLCHAINS.rust,
    archives: [
      ...TOOLCHAINS.rust.archives,
      rustArchive(
        'rust-std',
        'wasm32-unknown-unknown',
        '1ab16d107993f17138ce172dcb414fa9d382b05e937e6467847008dff3bf801a'
      ),
      rustArchive('clippy', LINUX, 'e52f6b3b312c23a1fad7f714aa98fc3b3622347c484f0036fe93d513adf6ed2a'),
      rustArchive('rustfmt', LINUX, '81b1c4cf297b644533b65293958893f240c77a68c283f4cee33380ef9c7a7a1e'),
    ],
  },
  deny: {
    version: DENY_VERSION,
    archives: [
      denyArchive(
        'aarch64-unknown-linux-musl',
        '7058ed596d0c395c793f8b9da2a5f9c1701bcf80988bead0e3774b30fc15b68d'
      ),
    ],
    directory: '/opt/cargo-deny',
    strip: 1,
    bin: '/opt/cargo-deny',
  },
} satisfies Record<string, Toolchain>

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
