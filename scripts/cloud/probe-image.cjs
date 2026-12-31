// The offline check of the Code Runtime image. build-image.mjs runs this source with `bun -e` inside the image,
// with no network and a read-only file system, followed by `probeImage('runtime', <tools.lock.json version>)`. It prints the baked revision
// and the package proof as one JSON line, or fails. The control image holds no Bun and has a probe of its own.

function probeImage(component, toolsVersion) {
  if (component !== 'runtime') throw Error('only the runtime image is probed with Bun')
  probeRuntime(toolsVersion)
}

function probeRuntime(toolsVersion) {
  const fs = require('node:fs')
  const cp = require('node:child_process')
  const revision = fs.readFileSync('/opt/milo/revision', 'utf8').trim()
  // The runtime is the server's executables; each is a static linux/arm64 ELF the image runs as is. The development
  // assembly, the native gate and the delivery flows belong to the local development image only.
  const executables = ['runtime', 'runtime-worker']
  for (const name of ['runtime-development', 'runtime-verify', 'fixtureserver'])
    if (fs.existsSync('/opt/milo/bin/' + name)) throw Error('development executable in the release image')
  for (const name of executables) {
    const file = '/opt/milo/bin/' + name
    fs.accessSync(file, fs.constants.X_OK)
    const head = Buffer.alloc(20)
    const descriptor = fs.openSync(file, 'r')
    fs.readSync(descriptor, head, 0, 20, 0)
    fs.closeSync(descriptor)
    // ELF magic, 64-bit, little-endian, machine AArch64 (183).
    if (
      head.readUInt32BE(0) !== 0x7f454c46 ||
      head[4] !== 2 ||
      head[5] !== 1 ||
      head.readUInt16LE(18) !== 183
    )
      throw Error('runtime executable is not linux/arm64')
  }
  if (!fs.existsSync('/opt/milo/packages/runner/assets/ontology-check.mjs'))
    throw Error('ontology check missing')
  const plugins = {}
  for (const name of ['adr-writer', 'ontology-writer']) {
    plugins[name] = JSON.parse(
      fs.readFileSync('/opt/milo/tools/' + name + '/.codex-plugin/plugin.json', 'utf8')
    ).version
    if (plugins[name] !== toolsVersion) throw Error('tool version mismatch')
  }
  if (!fs.existsSync('/opt/milo/tools/LICENSE')) throw Error('tool license missing')
  for (const name of ['.env', 'user.env', '.aws', '.ssh'])
    if (fs.existsSync('/opt/milo/' + name)) throw Error('unexpected user configuration')
  const codex = cp.execFileSync('codex', ['--version'], { encoding: 'utf8', timeout: 5000 }).trim()
  if (!codex) throw Error('codex missing')
  const catalog = JSON.parse(fs.readFileSync('/opt/milo/codex-models.json', 'utf8'))
  if (!catalog.models?.length) throw Error('codex model catalog missing')
  const helper = cp.execFileSync('codex-linux-sandbox', ['--help'], { encoding: 'utf8', timeout: 5000 })
  if (!helper.includes('Usage: codex-linux-sandbox')) throw Error('native sandbox helper missing')
  // Target repositories' commands find Node.js and its package managers.
  for (const [name, args] of [
    ['node', ['--version']],
    ['npm', ['--version']],
    ['pnpm', ['--version']],
  ])
    if (!cp.execFileSync(name, args, { encoding: 'utf8', timeout: 20_000 }).trim())
      throw Error(name + ' missing')
  console.log(
    JSON.stringify({
      revision,
      packageProof: {
        revision,
        executables,
        plugins,
        codex,
        verification: 'local-runtime-package-only',
      },
    })
  )
}

module.exports = { probeImage }
