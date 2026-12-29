// Model-checks the TLA+ models beside the run machine (specs/canonical-commit, round-commit,
// external-write, merge-gate, session-share) with TLC.
// `pass` explores every state in bounds; `violates` must stop at a counterexample to exactly that property: a
// finding the model made (of the design before its fix, once fixed), the assumption a guarantee rests on, something
// the design does not guarantee, a broken rule, or a state that must be reachable (`action` marks an action property).
//
// A check whose model and scripts did not change since it passed is answered from node_modules/.cache/tla.
//
//   bun run verify:tla:protocols [--only name[,name...]] [--traces]
import { spawnSync } from 'node:child_process'
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { hash } from './cloud/common.mjs'
import { JAVA_IMAGE, outcome, tools } from './verify-tla.mjs'

const root = fileURLToPath(new URL('..', import.meta.url))

const MODELS = {
  commit: {
    path: 'canonical-commit/CanonicalCommit.tla',
    constants: {
      Procs: '{p1, p2}',
      Names: '{n1, n2}',
      None: 'None',
      MaxEpoch: '2',
      MaxLate: '1',
      Mutation: '"none"',
    },
    invariants: ['Serializable', 'SettledIsWhole', 'JournalKept'],
    symmetry: true,
  },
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

/** Each check's name begins with its model's. `only` replaces what the model checks; a `long` one runs only by name. */
const CHECKS = [
  { name: 'commit-code', expect: 'pass' },
  { name: 'commit-three-in-turn', constants: { MaxEpoch: '3', MaxLate: '0' }, expect: 'pass' },
  { name: 'commit-three-and-late', constants: { MaxEpoch: '3' }, expect: 'pass', long: true },
  {
    name: 'commit-mutation-unconditional',
    constants: { Mutation: '"unconditional"' },
    violates: 'Serializable',
  },
  {
    name: 'commit-mutation-keep-conclusion',
    constants: { Mutation: '"keep_conclusion"' },
    violates: 'Serializable',
  },
  {
    name: 'commit-mutation-begin-unsettled',
    constants: { Mutation: '"begin_unsettled"' },
    violates: 'Serializable',
  },
  {
    name: 'commit-mutation-apply-unconditional',
    constants: { Mutation: '"apply_unconditional"' },
    violates: 'SettledIsWhole',
  },
  {
    name: 'commit-mutation-decide-early',
    constants: { Mutation: '"decide_early"' },
    violates: 'JournalKept',
  },
  {
    name: 'commit-mutation-discard-unclear',
    constants: { Mutation: '"discard_unclear"' },
    violates: 'JournalKept',
  },
  { name: 'commit-limitation-plain-read', violates: 'AnsweredIsStored', action: true },
  { name: 'commit-reachable-help', violates: 'NeverHelped' },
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
  const properties = check.violates ? (check.action ? [check.violates] : []) : (model.properties ?? [])
  const invariants = check.violates
    ? check.action
      ? []
      : [check.violates]
    : (check.only ?? model.invariants)
  return [
    'CONSTANTS',
    ...Object.entries(constants).flatMap(([name, value]) => [
      `  ${name} = ${value}`,
      ...(value.startsWith('{') ? value.match(/\w+/g).map((item) => `  ${item} = ${item}`) : []),
    ]),
    'SPECIFICATION Spec',
    ...(model.symmetry ? ['SYMMETRY Symmetry'] : []),
    `INVARIANTS TypeOK ${invariants.join(' ')}`,
    ...(properties.length > 0 ? [`PROPERTIES ${properties.join(' ')}`] : []),
    'CHECK_DEADLOCK FALSE',
  ].join('\n')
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

/** What decides a check's result: its module, its configuration, and how these scripts run TLC and judge it. */
const digest = (check) => {
  const model = MODELS[check.name.split('-')[0]]
  const scripts = ['verify-tla-protocols.mjs', 'verify-tla.mjs'].map((name) => join(root, 'scripts', name))
  const inputs = [join(root, 'specs', model.path), ...scripts].map((path) => readFileSync(path, 'utf8'))
  return hash(JSON.stringify([check.name, configuration(model, check), ...inputs]))
}
/** Each check's last pass, by the digest of what decided it. A check named by --only or shown by --traces runs. */
const record = join(root, 'node_modules/.cache/tla/protocols.json')
const recorded = () => {
  try {
    return JSON.parse(readFileSync(record, 'utf8'))
  } catch {
    return {}
  }
}

const args = process.argv.slice(2)
const only = args.includes('--only') ? args[args.indexOf('--only') + 1]?.split(',') : null
const selected = CHECKS.filter((check) => (only ? only.includes(check.name) : !check.long))
if (only && selected.length !== only.length) throw new Error('Unknown check in --only.')
const jar = await tools()
const passes = recorded()
for (const check of selected) {
  const inputs = digest(check)
  const known = passes[check.name]
  if (known?.inputs === inputs && !only && !args.includes('--traces')) {
    console.log(`ok   ${check.name}: ${known.found} (cached)`)
    continue
  }
  const result = run(jar, MODELS[check.name.split('-')[0]], check)
  const ok = check.violates ? result.property === check.violates : result.result === 'pass'
  const found = `${result.property ? `${result.property} violated` : result.result} (${result.states?.distinct ?? '?'} distinct states)`
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${check.name}: ${found}`)
  if (ok) {
    passes[check.name] = { inputs, found }
    writeFileSync(record, JSON.stringify(passes, null, 2))
  } else process.exitCode = 1
  if (!ok || (args.includes('--traces') && check.violates)) console.log(result.output)
}
