// `bun run plugin:checker [--check]`: builds the installation plugin's definition checker, the server's Go parser
// and rules as one WebAssembly module (server/cmd/definition-check), and writes it into the plugin compressed.
// With --check it writes nothing and fails when the plugin holds another module than this tree builds. The build
// depends on the Go release of server/go.mod and the source alone, so every machine builds the same bytes.
import { execFileSync } from 'node:child_process'
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { brotliCompressSync, brotliDecompressSync, constants } from 'node:zlib'

const root = fileURLToPath(new URL('..', import.meta.url))
const target = join(root, 'plugins/milo/scripts/definitions/checker.wasm.br')

/** The module this tree builds. */
function build() {
  const [, version] = /^go (\d+\.\d+\.\d+)$/m.exec(readFileSync(join(root, 'server/go.mod'), 'utf8'))
  const directory = mkdtempSync(join(tmpdir(), 'milo-definition-check-'))
  try {
    const output = join(directory, 'checker.wasm')
    const flags = ['-trimpath', '-buildvcs=false', '-buildmode=c-shared', '-ldflags=-s -w -buildid=']
    execFileSync('go', ['build', ...flags, '-o', output, './cmd/definition-check'], {
      cwd: join(root, 'server'),
      stdio: ['ignore', 'inherit', 'inherit'],
      env: {
        ...process.env,
        GOOS: 'wasip1',
        GOARCH: 'wasm',
        GOWASM: '',
        GOFLAGS: '',
        GOEXPERIMENT: '',
        CGO_ENABLED: '0',
        GOTOOLCHAIN: `go${version}`,
      },
    })
    return readFileSync(output)
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
}

const args = process.argv.slice(2)
if (args.length > 1 || (args.length === 1 && args[0] !== '--check'))
  throw new Error('Use bun run plugin:checker [--check].')
const built = build()
const current = existsSync(target) && brotliDecompressSync(readFileSync(target)).equals(built)
if (current) console.log('The plugin holds the definition checker this tree builds.')
else if (args[0] === '--check') {
  console.error(
    "The plugin's definition checker differs from the one this tree builds: use bun run plugin:checker."
  )
  process.exitCode = 1
} else {
  const params = {
    [constants.BROTLI_PARAM_QUALITY]: constants.BROTLI_MAX_QUALITY,
    [constants.BROTLI_PARAM_LGWIN]: constants.BROTLI_MAX_WINDOW_BITS,
    [constants.BROTLI_PARAM_SIZE_HINT]: built.length,
  }
  writeFileSync(target, brotliCompressSync(built, { params }))
  console.log(`Wrote the definition checker (${built.length} bytes) to ${target}.`)
}
