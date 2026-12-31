// `bun run plugin:checker [--check]`: builds the installation plugin's definition checker, the server's own parser and
// rules as one WebAssembly module (server/crates/definition-check-wasm), and writes it into the plugin compressed.
// With --check it writes nothing and fails when the plugin holds another module than this tree builds. The build
// depends on the Rust release of server/rust-toolchain.toml and the source alone, so macOS and Linux build the same
// bytes (see definition-check-rustc.sh).
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { brotliCompressSync, brotliDecompressSync, constants } from 'node:zlib'
import { cargoEnvironment, renewTimes, requireToolchain, targetDirectory } from './cloud/build-server.mjs'
import { ROOT, main, requireValue, run } from './cloud/common.mjs'

const MODULE = join(ROOT, 'plugins/milo/scripts/definitions/checker.wasm.br')
const TARGET = 'wasm32-unknown-unknown'

/** The module this tree builds. The plugin calls it like a function, so one that needs anything of its host is refused. */
function build() {
  const server = join(ROOT, 'server')
  const target = targetDirectory(server)
  requireToolchain(server)
  renewTimes(server, target)
  run(
    'cargo',
    [
      ...['build', '--locked', '--profile', 'checker', '--target', TARGET, '--target-dir', target],
      ...['--package', 'milo-definition-check-wasm'],
    ],
    {
      cwd: server,
      env: { ...cargoEnvironment(), RUSTC_WRAPPER: join(ROOT, 'scripts/definition-check-rustc.sh') },
      stdio: ['ignore', 'inherit', 'inherit'],
      timeout: 1_200_000,
    }
  )
  const bytes = readFileSync(join(target, TARGET, 'checker/definition_check_wasm.wasm'))
  const imports = WebAssembly.Module.imports(new WebAssembly.Module(bytes)).map(({ name }) => name)
  requireValue(imports.length === 0, `The definition checker needs of its host: ${imports.join(', ')}`)
  return bytes
}

main(import.meta.url, (argv) => {
  requireValue(
    argv.length === 0 || (argv.length === 1 && argv[0] === '--check'),
    'Use bun run plugin:checker [--check].'
  )
  const built = build()
  // The module itself is compared: Bun releases compress the same bytes differently.
  if (existsSync(MODULE) && brotliDecompressSync(readFileSync(MODULE)).equals(built)) {
    console.log('The plugin holds the definition checker this tree builds.')
    return
  }
  requireValue(
    argv.length === 0,
    "The plugin's definition checker differs from the one this tree builds: use bun run plugin:checker."
  )
  const params = {
    [constants.BROTLI_PARAM_QUALITY]: constants.BROTLI_MAX_QUALITY,
    [constants.BROTLI_PARAM_LGWIN]: constants.BROTLI_MAX_WINDOW_BITS,
    [constants.BROTLI_PARAM_SIZE_HINT]: built.length,
  }
  writeFileSync(MODULE, brotliCompressSync(built, { params }))
  console.log(`Wrote the definition checker (${built.length} bytes) to ${MODULE}.`)
})
