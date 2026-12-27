// Model-checks the TLA+ models beside the run machine (specs/round-commit, external-write, merge-gate,
// session-share) with TLC.
// `pass` explores every state in bounds; `violates` must stop at a counterexample to exactly that property: a
// finding the model made (of the design before its fix, once fixed), the assumption a guarantee rests on, a broken
// rule, or a state that must be reachable. TLC is the 1.7.4 release, whose jar is verified before every use.
//
//   pnpm verify:tla:protocols [--only name[,name...]] [--traces]
import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { JAVA_IMAGE, outcome } from './verify-tla.mjs'

const root = fileURLToPath(new URL('..', import.meta.url))
const cache = join(root, 'node_modules', '.cache', 'tla')
const TLA_TOOLS = {
  url: 'https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar',
  sha256: '936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88',
  file: 'tla2tools-v1.7.4.jar',
}

const MODELS = {
  round: {
    path: 'round-commit/RoundCommit.tla',
    constants: { MaxAttempts: '5', MaxForeign: '4', CanMove: 'TRUE', Distinguish: 'FALSE' },
    invariants: ['NoSpuriousFailure', 'PaidWorkKept', 'NoSpuriousWait', 'NoSilentDrop'],
    properties: ['Settles'],
  },
  write: {
    path: 'external-write/ExternalWrite.tla',
    constants: {
      Calls: '{c1, c2, c3}',
      Lingers: 'FALSE',
      Conditional: 'FALSE',
      SettleWaits: 'TRUE',
      Mutation: '"none"',
    },
    invariants: ['AppliedOnce', 'ConfirmedIsApplied', 'FailedIsNotApplied'],
    symmetry: true,
  },
  merge: {
    path: 'merge-gate/MergeGate.tla',
    constants: { Merges: '{m1, m2}', MaxHead: '2', Protect: '2', Enforced: 'TRUE', Mutation: '"none"' },
    invariants: ['CheckedHead', 'CheckedTarget', 'Authorized', 'ApprovedAtLanding', 'OneMergeSent'],
  },
  session: {
    path: 'session-share/SessionShare.tla',
    constants: {
      Rounds: '3',
      MaxLosses: '2',
      MaxOvertakes: '2',
      Lingers: 'FALSE',
      PerUse: 'TRUE',
      Retried: 'TRUE',
      OwnStop: 'TRUE',
      Mutation: '"none"',
    },
    invariants: ['RunningWorkKept', 'HeldSessionRetried', 'AnsweredStopFrees'],
    properties: ['Completes'],
  },
}

/** Each check's name begins with its model's. `only` replaces what the model checks. */
const CHECKS = [
  { name: 'round-four-losses', expect: 'pass' },
  { name: 'round-finding-failed', constants: { MaxForeign: '5' }, violates: 'NoSpuriousFailure' },
  {
    name: 'round-finding-work-lost',
    constants: { MaxForeign: '5', CanMove: 'FALSE' },
    violates: 'PaidWorkKept',
  },
  { name: 'round-finding-publication-waits', constants: { MaxForeign: '5' }, violates: 'NoSpuriousWait' },
  { name: 'round-finding-publication-dropped', constants: { MaxForeign: '10' }, violates: 'NoSilentDrop' },
  { name: 'round-distinguished', constants: { MaxForeign: '20', Distinguish: 'TRUE' }, expect: 'pass' },
  { name: 'round-reachable-conflict', constants: { Distinguish: 'TRUE' }, violates: 'NeverMovedFailure' },
  { name: 'write-code', expect: 'pass' },
  {
    name: 'write-before-fix',
    constants: { Lingers: 'TRUE', Conditional: 'TRUE', SettleWaits: 'FALSE' },
    only: ['AppliedOnce', 'ConfirmedIsApplied'],
    expect: 'pass',
  },
  {
    name: 'write-finding-late-landing',
    constants: { Lingers: 'TRUE', Conditional: 'TRUE', SettleWaits: 'FALSE' },
    violates: 'FailedIsNotApplied',
  },
  { name: 'write-settle-waits', constants: { Lingers: 'TRUE' }, expect: 'pass' },
  {
    name: 'write-finding-applied-twice',
    constants: { Lingers: 'TRUE', SettleWaits: 'FALSE' },
    violates: 'AppliedOnce',
  },
  { name: 'write-mutation-no-revision', constants: { Mutation: '"no_revision"' }, violates: 'AppliedOnce' },
  {
    name: 'write-mutation-settle-at-once',
    constants: { Mutation: '"settle_at_once"' },
    violates: 'AppliedOnce',
  },
  {
    name: 'write-mutation-resend-unknown',
    constants: { Mutation: '"resend_unknown"' },
    violates: 'AppliedOnce',
  },
  { name: 'write-reachable-second-send', violates: 'NeverSentAgain' },
  { name: 'merge-provider-enforces-tier', expect: 'pass' },
  { name: 'merge-provider-requires-one', constants: { Protect: '1' }, expect: 'pass' },
  {
    name: 'merge-before-fix',
    constants: { Protect: '0', Enforced: 'FALSE' },
    only: ['CheckedHead', 'CheckedTarget', 'Authorized', 'OneMergeSent'],
    expect: 'pass',
  },
  {
    name: 'merge-finding-withdrawn-approval',
    constants: { Protect: '0', Enforced: 'FALSE' },
    violates: 'ApprovedAtLanding',
  },
  { name: 'merge-mutation-no-sha', constants: { Mutation: '"no_sha"' }, violates: 'CheckedHead' },
  { name: 'merge-mutation-not-strict', constants: { Mutation: '"not_strict"' }, violates: 'CheckedTarget' },
  {
    name: 'merge-mutation-no-final-guard',
    constants: { Mutation: '"no_final_guard"' },
    violates: 'Authorized',
  },
  {
    name: 'merge-mutation-no-unclear-check',
    constants: { Mutation: '"no_unclear_check"' },
    violates: 'OneMergeSent',
  },
  { name: 'merge-reachable-merge', constants: { Protect: '1' }, violates: 'NeverMerged' },
  { name: 'session-code', expect: 'pass' },
  { name: 'session-finding-one-token', constants: { PerUse: 'FALSE' }, violates: 'AnsweredStopFrees' },
  { name: 'session-finding-held-session', constants: { Retried: 'FALSE' }, violates: 'HeldSessionRetried' },
  { name: 'session-finding-overtaken-stop', constants: { OwnStop: 'FALSE' }, violates: 'RunningWorkKept' },
  { name: 'session-assumption-late-stop', constants: { Lingers: 'TRUE' }, violates: 'RunningWorkKept' },
  {
    name: 'session-mutation-new-token-each-time',
    constants: { Mutation: '"new_token_each_time"' },
    violates: 'RunningWorkKept',
  },
  { name: 'session-reachable-refusal', violates: 'NeverRefused' },
]

function configuration(model, check) {
  const constants = { ...model.constants, ...check.constants }
  const invariants = check.violates ? [check.violates] : (check.only ?? model.invariants)
  return [
    'CONSTANTS',
    ...Object.entries(constants).flatMap(([name, value]) => [
      `  ${name} = ${value}`,
      ...(value.startsWith('{') ? value.match(/\w+/g).map((item) => `  ${item} = ${item}`) : []),
    ]),
    'SPECIFICATION Spec',
    ...(model.symmetry ? ['SYMMETRY Symmetry'] : []),
    `INVARIANTS TypeOK ${invariants.join(' ')}`,
    ...(model.properties && !check.violates ? [`PROPERTIES ${model.properties.join(' ')}`] : []),
    'CHECK_DEADLOCK FALSE',
  ].join('\n')
}

async function tools() {
  mkdirSync(cache, { recursive: true })
  const path = join(cache, TLA_TOOLS.file)
  const digest = () => createHash('sha256').update(readFileSync(path)).digest('hex')
  if (!existsSync(path)) {
    const response = await fetch(TLA_TOOLS.url)
    if (!response.ok) throw new Error(`Downloading ${TLA_TOOLS.url} failed: ${response.status}.`)
    writeFileSync(`${path}.partial`, Buffer.from(await response.arrayBuffer()))
    renameSync(`${path}.partial`, path)
  }
  if (digest() !== TLA_TOOLS.sha256) {
    rmSync(path)
    throw new Error(`${TLA_TOOLS.file} does not have its pinned SHA-256; it was removed.`)
  }
  return path
}

function run(jar, model, check) {
  const work = mkdtempSync(join(tmpdir(), 'milo-tla-'))
  try {
    mkdirSync(join(work, 'tmp'))
    const module = model.path.split('/')[1]
    copyFileSync(join(root, 'specs', model.path), join(work, module))
    writeFileSync(join(work, 'check.cfg'), configuration(model, check))
    const mounts = ['-v', `${jar}:/tools/tla2tools.jar:ro`, '-v', `${work}:/work`, '-w', '/work']
    const user = process.getuid ? ['--user', `${process.getuid()}:${process.getgid()}`] : []
    const java = ['java', '-XX:+UseParallelGC', '-Djava.io.tmpdir=/work/tmp', '-cp', '/tools/tla2tools.jar']
    const tlc = ['tlc2.TLC', '-workers', 'auto', '-metadir', '/work/states', '-config', 'check.cfg', module]
    const child = spawnSync('docker', ['run', '--rm', ...user, ...mounts, JAVA_IMAGE, ...java, ...tlc], {
      encoding: 'utf8',
      maxBuffer: 256 * 1024 * 1024,
    })
    if (child.error) throw new Error(`docker did not run: ${child.error.message}`)
    const output = `${child.stdout}${child.stderr}`
    return { ...outcome(output), output }
  } finally {
    rmSync(work, { recursive: true, force: true })
  }
}

const args = process.argv.slice(2)
const only = args.includes('--only') ? args[args.indexOf('--only') + 1]?.split(',') : null
const selected = CHECKS.filter((check) => !only || only.includes(check.name))
if (selected.length !== (only ?? CHECKS).length) throw new Error('Unknown check in --only.')
const jar = await tools()
for (const check of selected) {
  const result = run(jar, MODELS[check.name.split('-')[0]], check)
  const ok = check.violates ? result.property === check.violates : result.result === 'pass'
  const found = result.property ? `${result.property} violated` : result.result
  console.log(
    `${ok ? 'ok  ' : 'FAIL'} ${check.name}: ${found} (${result.states?.distinct ?? '?'} distinct states)`
  )
  if (!ok) process.exitCode = 1
  if (!ok || (args.includes('--traces') && check.violates)) console.log(result.output)
}
