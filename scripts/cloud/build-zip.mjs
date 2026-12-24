// One commit's Lambda zip: the component's Go command, from the executables build-go.mjs built from the
// verified source context, packed as its `bootstrap` so that the same commit always gives the same bytes. The
// installation builder and a local build run this same script:
//   node scripts/cloud/context.mjs --out <context> --revision <commit>
//   node scripts/cloud/build-go.mjs --context <context> --revision <commit> --components go-api --out <executables>
//   node scripts/cloud/build-zip.mjs --context <context> --executables <executables> --component go-api|schema \
//     --revision <commit> --out <zip> --proof <proof.json>
import { createHash } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { crc32 } from 'node:zlib'
import { COMMIT, DOCKERFILES, hash, main, options, requireValue } from './common.mjs'
import { verifyContext } from './context.mjs'
import { COMMANDS, isArm64Elf, verifyExecutables } from './build-go.mjs'

/**
 * Each zip component, every released component that is not an image, and the command of the Go module under
 * `server/` it holds.
 */
export const ZIPS = Object.fromEntries(
  Object.keys(COMMANDS)
    .filter((component) => !Object.hasOwn(DOCKERFILES, component))
    .map((zip) => [zip, `./cmd/${COMMANDS[zip][0]}`])
)

/** MS-DOS time and date of 1980-01-01 00:00, the earliest a zip records: no entry carries a build time. */
const ZIP_TIME = 0
const ZIP_DATE = (0 << 9) | (1 << 5) | 1

/**
 * A zip of one stored (uncompressed) regular file. Stored entries need no compressor, whose output may differ
 * between zlib builds and processors, so the bytes depend on the file alone.
 */
export function storedZip(name, bytes, mode = 0o755) {
  requireValue(/^[a-z][a-z0-9-]*$/.test(name) && bytes.length < 0xffffffff, 'Invalid zip entry')
  const entry = Buffer.from(name)
  const checksum = crc32(bytes)
  const local = Buffer.alloc(30)
  local.writeUInt32LE(0x04034b50, 0)
  local.writeUInt16LE(20, 4)
  local.writeUInt16LE(0, 6)
  local.writeUInt16LE(0, 8)
  local.writeUInt16LE(ZIP_TIME, 10)
  local.writeUInt16LE(ZIP_DATE, 12)
  local.writeUInt32LE(checksum, 14)
  local.writeUInt32LE(bytes.length, 18)
  local.writeUInt32LE(bytes.length, 22)
  local.writeUInt16LE(entry.length, 26)
  local.writeUInt16LE(0, 28)
  const central = Buffer.alloc(46)
  central.writeUInt32LE(0x02014b50, 0)
  // Made by Unix, so the external attributes carry the file's mode: Lambda runs `bootstrap` as executable.
  central.writeUInt16LE((3 << 8) | 20, 4)
  central.writeUInt16LE(20, 6)
  central.writeUInt16LE(0, 8)
  central.writeUInt16LE(0, 10)
  central.writeUInt16LE(ZIP_TIME, 12)
  central.writeUInt16LE(ZIP_DATE, 14)
  central.writeUInt32LE(checksum, 16)
  central.writeUInt32LE(bytes.length, 20)
  central.writeUInt32LE(bytes.length, 24)
  central.writeUInt16LE(entry.length, 28)
  central.writeUInt32LE(((0o100000 | mode) << 16) >>> 0, 38)
  central.writeUInt32LE(0, 42)
  const offset = local.length + entry.length + bytes.length
  const end = Buffer.alloc(22)
  end.writeUInt32LE(0x06054b50, 0)
  end.writeUInt16LE(1, 8)
  end.writeUInt16LE(1, 10)
  end.writeUInt32LE(central.length + entry.length, 12)
  end.writeUInt32LE(offset, 16)
  return Buffer.concat([local, entry, bytes, central, entry, end])
}

/**
 * Pack one component's zip from its verified executables into `out` and its proof into `proof`; neither may
 * exist.
 */
export function buildZip({ context, executables, component, revision, out, proof }) {
  requireValue(
    Object.hasOwn(ZIPS, component) && COMMIT.test(revision ?? ''),
    `Choose ${Object.keys(ZIPS).join(' or ')} and a 40-hex revision`
  )
  const source = verifyContext(context)
  requireValue(source.sourceCommit === revision, 'Zip revision does not match the prepared source')
  const [command] = COMMANDS[component]
  const built = verifyExecutables(executables, source, [command])
  const bytes = readFileSync(join(executables, command))
  requireValue(isArm64Elf(bytes), 'The bootstrap is not a linux/arm64 executable')
  const zip = storedZip('bootstrap', bytes)
  const digest = createHash('sha256').update(zip).digest()
  const result = {
    version: 1,
    component,
    sourceCommit: revision,
    sourceTreeSha256: source.sourceTreeSha256,
    command: ZIPS[component],
    platform: 'linux/arm64',
    runtime: 'provided.al2023',
    go: built.go,
    bytes: zip.length,
    sha256: digest.toString('hex'),
    // Lambda's CodeSha256 and S3's ChecksumSHA256 of the zip.
    codeSha256: digest.toString('base64'),
    bootstrapSha256: hash(bytes),
    verification: 'local-zip-only',
    awsVerification: 'not-run',
  }
  writeFileSync(out, zip, { flag: 'wx' })
  writeFileSync(proof, JSON.stringify(result, null, 2) + '\n', { flag: 'wx' })
  return result
}

main(import.meta.url, (argv) => {
  const args = options(argv, ['context', 'executables', 'component', 'revision', 'out', 'proof'])
  const result = buildZip({
    context: resolve(args.context),
    executables: resolve(args.executables),
    component: args.component,
    revision: args.revision,
    out: resolve(args.out),
    proof: resolve(args.proof),
  })
  console.log(
    JSON.stringify({ zip: resolve(args.out), sha256: result.sha256, codeSha256: result.codeSha256 })
  )
})
