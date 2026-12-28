// The definition checker: the Go code Milo reads a merged definition with, as the WebAssembly module next to this
// file (Milo's scripts/definition-check.mjs builds it). The module is only called: this file gives it a clock,
// random bytes and a place for a crash report, and answers every other call of its system interface with an
// error, so it can open no file and no network connection.
import { randomFillSync } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { brotliDecompressSync } from 'node:zlib'

/** @typedef {{ path: string, status: 'absent' | 'valid' | 'invalid', problems: string[], ignored: string[], adjusted: { key: string, value: unknown }[] }} DefinitionCheck */

/** The interface's error numbers: done, and "no such file descriptor". */
const SUCCESS = 0
const BAD_DESCRIPTOR = 8

/** Starts the module and answers what it exports. */
function start() {
  const module = new WebAssembly.Module(
    brotliDecompressSync(readFileSync(new URL('./checker.wasm.br', import.meta.url)))
  )
  /** @type {any} */
  let exports
  const view = () => new DataView(exports.memory.buffer)
  const none = (count, size) => {
    view().setUint32(count, 0, true)
    view().setUint32(size, 0, true)
    return SUCCESS
  }
  const given = {
    args_sizes_get: none,
    environ_sizes_get: none,
    args_get: () => SUCCESS,
    environ_get: () => SUCCESS,
    sched_yield: () => SUCCESS,
    clock_time_get: (_clock, _precision, at) => {
      view().setBigUint64(at, BigInt(Date.now()) * 1_000_000n, true)
      return SUCCESS
    },
    random_get: (at, size) => {
      randomFillSync(new Uint8Array(exports.memory.buffer, at, size))
      return SUCCESS
    },
    /** What the module writes when it crashes goes to standard error. */
    fd_write: (_descriptor, vectors, count, written) => {
      let total = 0
      for (let index = 0; index < count; index++) {
        const at = view().getUint32(vectors + index * 8, true)
        const size = view().getUint32(vectors + index * 8 + 4, true)
        process.stderr.write(Buffer.from(exports.memory.buffer.slice(at, at + size)))
        total += size
      }
      view().setUint32(written, total, true)
      return SUCCESS
    },
    proc_exit: () => {
      throw new Error('the definition checker stopped')
    },
  }
  /** @type {Record<string, Record<string, Function>>} */
  const imports = {}
  for (const { module: from, name } of WebAssembly.Module.imports(module))
    (imports[from] ??= {})[name] = given[name] ?? (() => BAD_DESCRIPTOR)
  exports = new WebAssembly.Instance(module, /** @type {any} */ (imports)).exports
  exports._initialize()
  return exports
}

/** @type {any} */
let running

/**
 * What Milo would find in one definition file from the file alone.
 * @param {string} path
 * @param {Uint8Array | null} content null for a file that does not exist
 * @returns {DefinitionCheck}
 */
export function checkDefinition(path, content) {
  running ??= start()
  const name = Buffer.from(path)
  const size = name.length + (content?.length ?? 0)
  const at = running.reserve(size)
  const memory = new Uint8Array(running.memory.buffer, at, size)
  memory.set(name)
  if (content) memory.set(content, name.length)
  const answer = running.check(name.length, size, content ? 0 : 1)
  return JSON.parse(Buffer.from(running.memory.buffer, answer, running.length()).toString('utf8'))
}
