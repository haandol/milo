import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

export function requireArm64(architecture = process.arch) {
  if (!['arm64', 'aarch64'].includes(architecture)) {
    throw new Error('Milo builds and verification require native ARM64; x86 emulation is unsupported.')
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) requireArm64()
