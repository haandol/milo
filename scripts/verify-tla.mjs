// Model-checks the TLA+ model of the run state machine (specs/run-machine) with TLC, and confirms that the model is
// not vacuous: each documented mutation of it, and each recorded finding against the current code, must still
// produce its counterexample. TLC runs in a JRE container pinned by digest, from a tla2tools.jar pinned by release
// and SHA-256 that is kept in the user's cache directory. Fails on any unexpected violation or deadlock
// and prints the counterexample as the variables that change from state to state.
//
//   bun run verify:tla [--only name[,name...]] [--traces] [--list]
import { spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { hash } from './cloud/common.mjs'

const root = fileURLToPath(new URL('..', import.meta.url))
const specs = join(root, 'specs', 'run-machine')
/** What the model checks keep between runs: outside the repository, since TLC's container reads from it. */
export const CACHE = join(process.env.XDG_CACHE_HOME || join(homedir(), '.cache'), 'milo-tla')

/** The TLA+ tools release, verified before every use. The file of v1.8.0 is replaced in place, so it cannot be pinned. */
const TLA_TOOLS = {
  url: 'https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar',
  sha256: '936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88',
  file: 'tla2tools-v1.7.4.jar',
}
/** Eclipse Temurin 21 JRE, multi-architecture index digest. */
export const JAVA_IMAGE =
  'eclipse-temurin:21-jre@sha256:6685f53f44eb3e4878625c6995e05384066e9d400df2eb18fcc7888740492ec7'

/** What every passing check verifies, as RunMachine.cfg lists it. */
const INVARIANTS = ['TypeOK', 'FencedWrites', 'StopBound', 'TicketStops', 'OneWriter', 'PublicationContinues']
const PROPERTIES = ['Transitions', 'UnknownEndsConfirmed', 'IdlePasses', 'NoRevival', 'RefusalRetried']
/** The code before the fix for finding 1: a step's Sent write had no condition on its record, step or run. */
const BEFORE_START_GUARD = { StartGuard: 'FALSE' }

/** A check of one property alone, so that TLC reports that property's counterexample. */
function only(property) {
  return INVARIANTS.includes(property)
    ? { invariants: ['TypeOK', property], properties: [] }
    : { invariants: ['TypeOK'], properties: [property] }
}

/**
 * The checks, in order. `pass` explores the whole bounded state space and must find nothing. `violates` must stop
 * at a counterexample to exactly that property: a mutation proves the property is not vacuous, a finding records a
 * real counterexample against the current code (README.md). Each derives its configuration from RunMachine.cfg.
 */
export const CHECKS = [
  {
    name: 'model',
    expect: 'pass',
    why: 'Every property of the code (fixed for findings 1 and 2), with no conductor execution lost.',
  },
  {
    name: 'model-losses',
    expect: 'pass',
    why: 'Every property of the code with a conductor execution lost.',
    constants: { MaxLosses: '1', Conds: '{c1, c2}' },
  },
  {
    name: 'model-tickets',
    expect: 'pass',
    why: 'Every property, with people moving the ticket and finished runs moving through publication.',
    constants: { Tickets: 'TRUE', Publication: 'TRUE', Conds: '{c1, c2}' },
  },
  {
    name: 'model-retries',
    expect: 'pass',
    why: 'Every property, with Step Functions retrying a task whose earlier invocation still runs.',
    constants: { Retries: 'TRUE', Conds: '{c1}' },
  },
  {
    name: 'model-contention',
    expect: 'pass',
    why: "Every property but the stop bound, with a step's writes lost to contention and a conductor lost.",
    constants: { Contention: 'TRUE', MaxLosses: '1', Conds: '{c1, c2}', Invs: '{i1, i2}' },
    invariants: INVARIANTS.filter((name) => name !== 'StopBound'),
  },
  {
    name: 'model-refusals',
    expect: 'pass',
    why: 'Every property, with the Code Runtime refusing starts and a conductor execution lost.',
    constants: { Refusals: 'TRUE', MaxLosses: '1', Conds: '{c1, c2}', Invs: '{i1, i2}' },
  },
  {
    name: 'model-refusals-retries',
    expect: 'pass',
    why: 'Every property, with refused starts and Step Functions retrying a task whose invocation still runs.',
    constants: { Refusals: 'TRUE', Retries: 'TRUE', Conds: '{c1}', Invs: '{i1, i2}' },
  },
  {
    name: 'model-refusals-contention',
    expect: 'pass',
    why: "Every property but the stop bound, with refused starts and a step's writes lost to contention.",
    constants: { Refusals: 'TRUE', Contention: 'TRUE', Conds: '{c1, c2}', Invs: '{i1, i2}' },
    invariants: INVARIANTS.filter((name) => name !== 'StopBound'),
  },
  {
    name: 'finding-revived-execution',
    expect: { violates: 'NoRevival' },
    why: 'Finding 1, before its fix: a late Prepared->Sent write revives a record a current step settled.',
    constants: BEFORE_START_GUARD,
    ...only('NoRevival'),
  },
  {
    name: 'finding-two-writers',
    expect: { violates: 'OneWriter' },
    why: 'Finding 1, before its fix: the revived execution runs beside the one its retry started.',
    constants: BEFORE_START_GUARD,
    ...only('OneWriter'),
  },
  {
    name: 'finding-start-after-settlement',
    expect: { violates: 'Transitions' },
    why: 'Finding 1, before its fix: an execution sent after its run ended cancelled turns it unknown again.',
    constants: BEFORE_START_GUARD,
    ...only('Transitions'),
  },
  {
    name: 'finding-unwatched-handover',
    expect: { violates: 'StopBound' },
    why: 'Finding 2, before its fix: a conductor a judgement handed the work to is lost; nobody judges again.',
    constants: { MaxLosses: '1', WatchDeadlines: 'FALSE' },
    ...only('StopBound'),
  },
  {
    name: 'mutation-no-fence',
    expect: { violates: 'FencedWrites' },
    why: "Steps write without checking that they are the run's current step.",
    constants: { Mutation: '"no_fence"' },
  },
  {
    name: 'mutation-no-scheduled-judge',
    expect: { violates: 'StopBound' },
    why: 'The scheduled pass does not judge stops; with every notice lost nothing stops ownerless work.',
    constants: { Mutation: '"no_scheduled_judge"' },
  },
  {
    name: 'mutation-deadline-from-judgement',
    expect: { violates: 'StopBound' },
    why: 'A stop a pass first judged before its grace ended gets its 30 seconds from that judgement, not from the stop.',
    constants: { Mutation: '"deadline_from_judgement"' },
  },
  {
    name: 'mutation-no-ticket-reread',
    expect: { violates: 'TicketStops' },
    why: 'The scheduled pass does not read tickets with work again.',
    constants: { Mutation: '"no_ticket_reread"', Tickets: 'TRUE' },
  },
  {
    name: 'mutation-resume-unknown',
    expect: { violates: 'Transitions' },
    why: 'Work whose end is unconfirmed can be resumed.',
    constants: { Mutation: '"resume_unknown"' },
  },
  {
    name: 'mutation-confirm-without-end',
    expect: { violates: 'UnknownEndsConfirmed' },
    why: 'ConfirmEnds settles unknown work while its execution still runs.',
    constants: { Mutation: '"confirm_without_end"' },
  },
  {
    name: 'mutation-idle-pass-waits',
    expect: { violates: 'IdlePasses' },
    why: 'A pass stays until its end whatever it knows of.',
    constants: { Mutation: '"idle_pass_waits"' },
  },
  {
    name: 'mutation-drop-unpublished',
    expect: { violates: 'PublicationContinues' },
    why: 'The dispatcher drops the lost conductor of a completed change whose publication left no outcome.',
    constants: {
      Mutation: '"drop_unpublished"',
      Contention: 'TRUE',
      MaxLosses: '1',
      Conds: '{c1, c2}',
      Invs: '{i1, i2}',
    },
    ...only('PublicationContinues'),
  },
  {
    name: 'mutation-refusal-fails',
    expect: { violates: 'RefusalRetried' },
    why: 'A start the Code Runtime refuses ends the run as failed, as before its refusal was retried.',
    constants: { Mutation: '"refusal_fails"', Refusals: 'TRUE' },
    ...only('RefusalRetried'),
  },
  {
    name: 'mutation-no-unknown-reservation',
    expect: { violates: 'OneWriter' },
    why: 'A claim ignores the writer reservation that work with an unconfirmed end keeps (two runs).',
    constants: {
      Mutation: '"no_unknown_reservation"',
      Runs: '{r1, r2}',
      Conds: '{c1, c2}',
    },
    ...only('OneWriter'),
  },
]

/** The configuration of a check: RunMachine.cfg with its constants overridden and its properties replaced. */
export function derive(base, check) {
  const constants = check.constants ?? {}
  const seen = new Set()
  const lines = base.split('\n').map((line) => {
    const match = /^(\s+)(\w+) = (.*)$/.exec(line)
    if (match && match[2] in constants) {
      seen.add(match[2])
      return `${match[1]}${match[2]} = ${constants[match[2]]}`
    }
    if (line.startsWith('INVARIANT ')) return `INVARIANT ${(check.invariants ?? INVARIANTS).join(' ')}`
    if (line.startsWith('PROPERTY ')) {
      const properties = check.properties ?? PROPERTIES
      return properties.length > 0 ? `PROPERTY ${properties.join(' ')}` : '\\* no property'
    }
    return line
  })
  for (const name of Object.keys(constants))
    if (!seen.has(name)) throw new Error(`RunMachine.cfg sets no constant ${name}.`)
  return lines.join('\n')
}

/** How a TLC run ended, from its output. */
export function outcome(output) {
  const counted = /([\d,]+) states generated, ([\d,]+) distinct states found/.exec(output)
  const states = counted ? { generated: counted[1], distinct: counted[2] } : null
  const finished = /Finished in ([^\n]+?) at/.exec(output)?.[1] ?? null
  const violated =
    /Error: Invariant (\w+) is violated/.exec(output) ??
    /Error: Action property (\w+) is violated/.exec(output)
  if (violated) return { result: 'violation', property: violated[1], states, finished }
  if (/Error: Deadlock reached/.test(output))
    return { result: 'violation', property: 'deadlock', states, finished }
  if (/Error: Temporal properties were violated/.test(output))
    return { result: 'violation', property: 'temporal', states, finished }
  if (/Model checking completed\. No error has been found\./.test(output))
    return { result: 'pass', property: null, states, finished }
  return { result: 'error', property: null, states, finished }
}

/** The counterexample in TLC's output, where each state lists only the variables that changed. */
function counterexample(output) {
  const start = output.indexOf('Error: The behavior up to this point is:')
  return start < 0 ? null : output.slice(start, output.search(/^[\d,]+ states generated/m))
}

/** The pinned tla2tools.jar, downloaded once and verified before every use. */
export async function tools() {
  mkdirSync(CACHE, { recursive: true })
  const path = join(CACHE, TLA_TOOLS.file)
  if (!existsSync(path)) {
    const response = await fetch(TLA_TOOLS.url)
    if (!response.ok) throw new Error(`Downloading ${TLA_TOOLS.url} failed: ${response.status}.`)
    const partial = `${path}.partial`
    writeFileSync(partial, Buffer.from(await response.arrayBuffer()))
    renameSync(partial, path)
  }
  const actual = hash(readFileSync(path))
  if (actual !== TLA_TOOLS.sha256) {
    rmSync(path, { force: true })
    throw new Error(
      `${TLA_TOOLS.file} has SHA-256 ${actual}, not the pinned ${TLA_TOOLS.sha256}; it was removed.`
    )
  }
  return path
}

function runTLC(jar, check, base) {
  const work = mkdtempSync(join(tmpdir(), 'milo-tla-'))
  try {
    mkdirSync(join(work, 'tmp'))
    writeFileSync(join(work, 'RunMachine.tla'), readFileSync(join(specs, 'RunMachine.tla')))
    writeFileSync(join(work, 'check.cfg'), derive(base, check))
    const user =
      typeof process.getuid === 'function' ? [`--user`, `${process.getuid()}:${process.getgid()}`] : []
    const started = performance.now()
    const child = spawnSync(
      'docker',
      [
        'run',
        '--rm',
        ...user,
        '-v',
        `${jar}:/tools/tla2tools.jar:ro`,
        '-v',
        `${work}:/work`,
        '-w',
        '/work',
        JAVA_IMAGE,
        'java',
        '-XX:+UseParallelGC',
        '-Djava.io.tmpdir=/work/tmp',
        '-cp',
        '/tools/tla2tools.jar',
        'tlc2.TLC',
        '-workers',
        'auto',
        '-nowarning',
        '-metadir',
        '/work/states',
        '-difftrace',
        '-config',
        'check.cfg',
        'RunMachine.tla',
      ],
      { encoding: 'utf8', maxBuffer: 256 * 1024 * 1024 }
    )
    const seconds = (performance.now() - started) / 1000
    if (child.error) throw new Error(`docker did not run: ${child.error.message}`)
    const output = `${child.stdout}${child.stderr}`
    return { ...outcome(output), seconds, output, trace: counterexample(output) }
  } finally {
    rmSync(work, { recursive: true, force: true })
  }
}

export function parseArguments(args) {
  const options = { only: null, traces: false, list: false }
  for (let index = 0; index < args.length; index++) {
    if (args[index] === '--traces') options.traces = true
    else if (args[index] === '--list') options.list = true
    else if (args[index] === '--only' && args[index + 1]) options.only = args[++index].split(',')
    else throw new Error('Use --only name[,name...], --traces and --list.')
  }
  return options
}

async function main() {
  const options = parseArguments(process.argv.slice(2))
  if (options.list) {
    for (const check of CHECKS) {
      const expected = check.expect === 'pass' ? 'pass' : `violates ${check.expect.violates}`
      console.log(`${check.name.padEnd(34)} ${expected.padEnd(30)} ${check.why}`)
    }
    return
  }
  const selected = options.only ? CHECKS.filter((check) => options.only.includes(check.name)) : CHECKS
  if (options.only && selected.length !== options.only.length)
    throw new Error(`Unknown check in --only; see bun run verify:tla --list.`)
  const jar = await tools()
  const base = readFileSync(join(specs, 'RunMachine.cfg'), 'utf8')
  const started = performance.now()
  let failed = false
  for (const check of selected) {
    const result = runTLC(jar, check, base)
    const counted = result.states ? `${result.states.distinct} distinct states` : 'no state count'
    const took = `${result.seconds.toFixed(1)} s`
    const expected = check.expect === 'pass' ? null : check.expect.violates
    const ok =
      expected === null
        ? result.result === 'pass'
        : result.result === 'violation' && result.property === expected
    const found =
      result.result === 'pass'
        ? 'no error'
        : result.result === 'violation'
          ? `${result.property} violated`
          : 'TLC failed'
    console.log(`${ok ? 'ok  ' : 'FAIL'} ${check.name}: ${found} (${counted}, ${took})`)
    if (!ok) {
      failed = true
      console.log(`     expected: ${expected === null ? 'no error' : `${expected} violated`} — ${check.why}`)
      if (result.trace) console.log(result.trace)
      else console.log(result.output.split('\n').slice(-40).join('\n'))
    } else if (options.traces && result.trace) console.log(result.trace)
  }
  console.log(
    `${failed ? 'TLA+ checks failed' : 'TLA+ checks passed'} in ${((performance.now() - started) / 1000).toFixed(1)} s.`
  )
  if (failed) process.exitCode = 1
}

if (process.argv[1] === fileURLToPath(import.meta.url)) await main()
