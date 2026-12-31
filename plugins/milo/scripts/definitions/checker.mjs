// The definition checker: the code Milo reads a merged definition with, as the WebAssembly module next to this file
// (Milo's scripts/definition-check.mjs builds it). The module is only called, and it is given nothing to call, so it
// can open no file and no network connection.
import { readFileSync } from 'node:fs'
import { brotliDecompressSync } from 'node:zlib'

/** @typedef {{ path: string, status: 'absent' | 'valid' | 'invalid', problems: string[], ignored: string[], adjusted: { key: string, value: unknown }[] }} DefinitionCheck */

/** Starts the module and answers what it exports. */
function start() {
  const module = new WebAssembly.Module(
    brotliDecompressSync(readFileSync(new URL('./checker.wasm.br', import.meta.url)))
  )
  return new WebAssembly.Instance(module, {}).exports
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
  const module = (running ??= start())
  const name = Buffer.from(path)
  const size = name.length + (content?.length ?? 0)
  try {
    const at = module.reserve(size)
    const memory = new Uint8Array(module.memory.buffer, at, size)
    memory.set(name)
    if (content) memory.set(content, name.length)
    const answer = module.check(name.length, size, content ? 0 : 1)
    return JSON.parse(Buffer.from(module.memory.buffer, answer, module.length()).toString('utf8'))
  } catch (cause) {
    // A module that stopped in the middle of a check is in no known state: the next check starts another.
    running = undefined
    throw new Error('The definition checker stopped', { cause })
  }
}
