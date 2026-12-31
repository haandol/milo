import { spawnSync } from 'node:child_process'
import { beforeAll, describe, expect, it } from 'vitest'
import type { z } from 'zod'
import * as core from '@milo/core'
import * as contract from '@milo/runner'
import { probeReply, workInput } from './support/runtime-inputs.js'
import { SERVER_BUILD_TIMEOUT_MS, serverBinary } from './support/server-binary.js'

let checker = ''

beforeAll(() => {
  checker = serverBinary('contract-check')
}, SERVER_BUILD_TIMEOUT_MS)

/** The server's judgement of each instance against the named document of the contract. */
function serverJudges(cases: { name: string; value: unknown }[], contract = 'runtime'): boolean[] {
  const result = spawnSync(checker, ['-contract', contract], {
    input: cases.map((item) => JSON.stringify(item)).join('\n') + '\n',
    encoding: 'utf8',
  })
  expect(result.status).toBe(0)
  return result.stdout
    .trim()
    .split('\n')
    .map((line) => (JSON.parse(line) as { ok: boolean }).ok)
}

/** The TypeScript schema of a contract document: the runtime's own, or a shared one it names. */
const schemaOf = (name: string) =>
  ((contract as unknown as Record<string, z.ZodType>)[`${name}Schema`] ??
    (core as unknown as Record<string, z.ZodType>)[`${name}Schema`])!

const sha = (character: string, length = 40) => character.repeat(length)

/** Instances the contract allows, and variants that each break one rule of it. */
function instances(): { name: string; value: unknown; label: string }[] {
  const perform = (kind: Parameters<typeof workInput>[0]) => ({ kind: 'perform', work: workInput(kind) })
  const control = { version: 1, expectedRevision: sha('a') }
  const allowed = [
    ...(['change', 'analysis', 'baseline', 'review'] as const).map((kind) => ({
      name: 'runtimeInput',
      value: perform(kind),
      label: `perform ${kind}`,
    })),
    { name: 'runtimeControl', value: { ...control, operation: 'probe' }, label: 'probe' },
    { name: 'runtimeControl', value: { ...control, operation: 'cancel', workId: 'w' }, label: 'cancel' },
    { name: 'runtimeControl', value: { ...control, operation: 'status', workId: 'w' }, label: 'status' },
    { name: 'runtimeProbe', value: probeReply, label: 'probe reply' },
  ]
  const broken = [
    {
      name: 'runtimeInput',
      value: { ...perform('change'), grants: { secret: 'x' } },
      label: 'an extra field',
    },
    { name: 'runtimeInput', value: { kind: 'explode', work: workInput() }, label: 'an unknown kind' },
    { name: 'runtimeInput', value: { kind: 'perform' }, label: 'a missing work' },
    {
      name: 'runtimeInput',
      value: {
        kind: 'perform',
        work: { ...workInput(), snapshot: { ...workInput().snapshot, sha: 'short' } },
      },
      label: 'a malformed commit',
    },
    {
      name: 'runtimeControl',
      value: { ...control, operation: 'probe', version: 2 },
      label: 'another version',
    },
    {
      name: 'runtimeControl',
      value: { ...control, operation: 'probe', expectedRevision: sha('b', 64) },
      label: 'a long revision',
    },
    {
      name: 'runtimeProbe',
      value: { ...probeReply, readiness: { ...probeReply.readiness, extra: 1 } },
      label: 'an extra readiness field',
    },
  ]
  return [...allowed, ...broken]
}

const message = (parts: number, length: number) => ({
  role: 'user',
  parts: Array.from({ length: parts }, () => ({ type: 'text', length })),
})
const modelCall = (changes: Record<string, unknown> = {}) => ({
  model: 'gpt',
  startedAt: 0,
  durationMs: 1,
  inputTokens: null,
  outputTokens: null,
  input: [message(1, 3)],
  output: [],
  failed: false,
  ...changes,
})
const changedFile = (path: string) => ({ path, change: 'update', added: 2, removed: 1 })
/** A call answering one patch that changes the given files. */
const patchCall = (files: unknown[], answer: Record<string, unknown> = {}) =>
  modelCall({
    input: [{ role: 'tool', parts: [{ type: 'tool_call_response', id: 'call-1', length: 20, ...answer }] }],
    output: [
      {
        role: 'assistant',
        parts: [{ type: 'tool_call', id: 'call-2', name: 'apply_patch', length: 90, files }],
      },
    ],
  })
const verificationCheck = (status: string, reason: string | null) => ({
  name: 'test',
  command: ['pnpm', 'test'],
  status,
  reason,
  step: 'check',
  exitCode: 0,
  durationMs: 1,
})
const observation = (changes: Record<string, unknown> = {}) => ({
  stepId: 'build',
  inputs: ['plan'],
  outputs: ['candidate'],
  checks: [],
  ...changes,
})
const bound = (id: string) => ({ id, digest: sha('c', 64) })
const event = (url: string | null) => ({
  objectId: 'o',
  revision: '1',
  occurredAt: 0,
  kind: 'created',
  title: 't',
  body: '',
  url,
})
const schedule = (changes: Record<string, unknown>) => ({
  unit: 'day',
  time: '09:00',
  timezone: 'UTC',
  ...changes,
})
const output = (changes: Record<string, unknown>) => ({
  version: 1,
  workId: 'w',
  inputDigest: sha('d', 64),
  revision: sha('a'),
  activeMs: 0,
  terminated: true,
  result: null,
  error: 'cancelled',
  ...changes,
})

/** Each contract rule beyond structure, kept and broken: the rules JSON Schema states and those it names for code. */
const RULES: { name: string; value: unknown; label: string; allowed: boolean }[] = [
  { name: 'path', value: 'docs/guide/ü 😀.md', label: 'a relative path', allowed: true },
  ...['/abs', 'a/../b', 'a/./b', 'a//b', 'a/', 'a\\b', 'a\nb', '..', 'a/\u2028/../b'].map((value) => ({
    name: 'path',
    value,
    label: `the path ${JSON.stringify(value)}`,
    allowed: false,
  })),
  { name: 'probePath', value: '.milo-evaluation/probe.mjs', label: 'a probe path', allowed: true },
  { name: 'probePath', value: '.milo-evaluation/', label: 'the evaluation directory', allowed: false },
  { name: 'probePath', value: 'src/probe.mjs', label: 'a probe outside it', allowed: false },
  { name: 'probePath', value: '.milo-evaluation/../x', label: 'a probe escaping it', allowed: false },
  {
    name: 'check',
    value: { name: 'unit', command: ['npm', 'test'] },
    label: 'a check of no kind',
    allowed: true,
  },
  {
    name: 'check',
    value: { name: 'unit', command: ['npm', 'test'], kind: 'test' },
    label: 'a check of a known kind',
    allowed: true,
  },
  {
    name: 'check',
    value: { name: 'unit', command: ['npm', 'test'], kind: 'unit' },
    label: 'a check of an unknown kind',
    allowed: false,
  },
  { name: 'factoryTools', value: { node: '26', python: '3.14' }, label: 'tool versions', allowed: true },
  { name: 'factoryTools', value: { node: 'latest' }, label: 'an alias version', allowed: false },
  { name: 'factoryTools', value: { 'https://x': '1' }, label: 'a URL tool name', allowed: false },
  {
    name: 'factoryTools',
    value: Object.fromEntries(Array.from({ length: 11 }, (_, index) => [`tool${index}`, '1'])),
    label: 'too many tools',
    allowed: false,
  },
  {
    name: 'factorySettings',
    value: { tracker: { requiredLabels: ['ready'] } },
    label: 'a required label',
    allowed: true,
  },
  ...[' Milo-Ticket-Reviewed ', 'milo-tic\u212Aet-reviewed'].map((label) => ({
    name: 'factorySettings',
    value: { tracker: { requiredLabels: ['ready', label] } },
    label: `the review label as ${JSON.stringify(label)}`,
    allowed: false,
  })),
  {
    name: 'patternSchedule',
    value: schedule({ unit: 'week', weekday: 1 }),
    label: 'a weekly schedule',
    allowed: true,
  },
  {
    name: 'patternSchedule',
    value: schedule({ timezone: 'Asia/Seoul' }),
    label: 'a named zone',
    allowed: true,
  },
  {
    name: 'patternSchedule',
    value: schedule({ timezone: '+05:30' }),
    label: 'an offset zone',
    allowed: true,
  },
  {
    name: 'patternSchedule',
    value: schedule({ unit: 'week' }),
    label: 'a week without its day',
    allowed: false,
  },
  { name: 'patternSchedule', value: schedule({ weekday: 1 }), label: 'a day with a weekday', allowed: false },
  {
    name: 'patternSchedule',
    value: schedule({ unit: 'month' }),
    label: 'a month without its day',
    allowed: false,
  },
  {
    name: 'patternSchedule',
    value: schedule({ timezone: 'Mars/Base' }),
    label: 'an unknown zone',
    allowed: false,
  },
  { name: 'incomingEvent', value: event('https://tracker.example/1'), label: 'an HTTPS link', allowed: true },
  { name: 'incomingEvent', value: event(null), label: 'no link', allowed: true },
  { name: 'incomingEvent', value: event('http://tracker.example/1'), label: 'an HTTP link', allowed: false },
  {
    name: 'incomingEvent',
    value: event('https://user:pw@tracker.example/1'),
    label: 'a link with credentials',
    allowed: false,
  },
  { name: 'incomingEvent', value: event('not a link'), label: 'not a link', allowed: false },
  { name: 'runtimeOutput', value: output({}), label: 'an output with its error', allowed: true },
  { name: 'runtimeOutput', value: output({ error: null }), label: 'an output with neither', allowed: false },
  {
    name: 'factoryVerificationOutput',
    value: { digest: sha('e', 64), preparation: [], checks: [verificationCheck('excluded', 'failed')] },
    label: 'an excluded check with its reason',
    allowed: true,
  },
  ...[verificationCheck('passed', 'failed'), verificationCheck('excluded', null)].map((check) => ({
    name: 'factoryVerificationOutput',
    value: { digest: sha('e', 64), preparation: [], checks: [check] },
    label: `a ${check.status} check with reason ${check.reason}`,
    allowed: false,
  })),
  {
    name: 'modelCall',
    value: modelCall({ input: [], messagesOmitted: true }),
    label: 'an omitted call',
    allowed: true,
  },
  {
    name: 'modelCall',
    value: modelCall({ messagesOmitted: true }),
    label: 'an omitted call with messages',
    allowed: false,
  },
  {
    name: 'modelCall',
    value: patchCall([changedFile('src/a.ts'), { ...changedFile('src/b.ts'), movedTo: 'src/c.ts' }], {
      exitCode: 1,
    }),
    label: 'a patch and an answer with its exit code',
    allowed: true,
  },
  {
    name: 'modelCall',
    value: patchCall(Array.from({ length: 65 }, (_, index) => changedFile(`src/${index}.ts`))),
    label: 'a patch listing more files than its bound',
    allowed: false,
  },
  {
    name: 'modelCall',
    value: patchCall([changedFile('é'.repeat(1_001))]),
    label: 'a changed file past the path bound',
    allowed: false,
  },
  {
    name: 'modelCall',
    value: patchCall([changedFile('é'.repeat(1_000))]),
    label: 'a changed file at the path bound',
    allowed: true,
  },
  {
    name: 'modelCall',
    value: patchCall([changedFile('src/a.ts')], { exitCode: 2 ** 32 }),
    label: 'an exit code past its bound',
    allowed: false,
  },
  {
    name: 'modelCall',
    value: modelCall({ input: [{ role: 'user', parts: [{ type: 'text', length: 3, content: 'abc' }] }] }),
    label: 'a text part with its content',
    allowed: false,
  },
  {
    name: 'modelCalls',
    value: [modelCall(), modelCall({ earlier: { call: 0, messages: 1 } })],
    label: 'a call continuing an earlier one',
    allowed: true,
  },
  {
    name: 'modelCalls',
    value: [modelCall({ earlier: { call: 0, messages: 1 } })],
    label: 'a call continuing itself',
    allowed: false,
  },
  {
    name: 'runtimeWorkflowObservation',
    value: observation({
      inputArtifacts: [bound('plan')],
      outputArtifacts: [bound('candidate')],
      sourceDigest: sha('f', 64),
    }),
    label: 'an observation binding its artifacts',
    allowed: true,
  },
  {
    name: 'runtimeWorkflowObservation',
    value: observation(),
    label: 'an observation binding none',
    allowed: true,
  },
  {
    name: 'runtimeWorkflowObservation',
    value: observation({ inputArtifacts: [bound('plan')], outputArtifacts: [bound('candidate')] }),
    label: 'bindings without the source digest',
    allowed: false,
  },
  {
    name: 'runtimeWorkflowObservation',
    value: observation({
      inputArtifacts: [bound('other')],
      outputArtifacts: [bound('candidate')],
      sourceDigest: sha('f', 64),
    }),
    label: 'a binding of another artifact',
    allowed: false,
  },
  {
    name: 'runtimeWorkflowObservation',
    value: observation({
      inputs: ['plan', 'plan'],
      inputArtifacts: [bound('plan'), bound('plan')],
      outputArtifacts: [bound('candidate')],
      sourceDigest: sha('f', 64),
    }),
    label: 'an artifact bound twice',
    allowed: false,
  },
]

const role = (name: string) => ({ by: 'role', role: 'button', name })
const uiTest = (changes: Record<string, unknown> = {}) => ({
  scenarioId: 's1',
  account: 'member',
  steps: [
    { action: 'goto', route: '/orders?status=open#top' },
    {
      action: 'fill',
      target: { by: 'name', name: 'Search' },
      value: { from: 'account', account: 'member', field: 'username' },
    },
    { action: 'fill', target: { by: 'name', name: 'Note' }, value: { from: 'text', text: '안녕 😀' } },
    { action: 'press', key: 'Enter' },
    { action: 'waitFor', target: { by: 'testId', testId: 'orders-list' }, state: 'hidden' },
    { action: 'expect', assert: { kind: 'text', text: 'Welcome' } },
    { action: 'expect', assert: { kind: 'visible', target: role('New order') } },
    { action: 'click', target: role('New order') },
    { action: 'expect', assert: { kind: 'path', route: '/orders/new' } },
    { action: 'screenshot', label: 'new order' },
  ],
  ...changes,
})
const goto = (route: string) => ({ action: 'goto', route })
const uiShot = sha('c', 64)
const uiStepRun = (phase: string, status: string, changes: Record<string, unknown> = {}) => ({
  phase,
  status,
  durationMs: 12,
  failure: null,
  observed: null,
  screen: null,
  ...changes,
})
const uiTestRun = (status: string) => ({
  status,
  reason: status === 'passed' ? null : 'login_failed',
  steps: [
    uiStepRun('login', 'passed'),
    uiStepRun('login', status === 'passed' ? 'passed' : 'failed', {
      failure: status === 'passed' ? null : 'not_found',
      observed: status === 'passed' ? null : 'no button named Sign in',
      screen: { status: 'captured', digest: uiShot, path: '/login' },
    }),
    uiStepRun('test', status === 'passed' ? 'passed' : 'skipped'),
  ],
})
const uiSide = {
  ran: true,
  reason: null,
  preparation: { status: 'passed', durationMs: 900 },
  log: 'seeded [account:member.password]',
  browser: 'Chrome/140.0',
}
const uiReport = (changes: Record<string, unknown> = {}) => ({
  planRevision: 1,
  status: 'ran',
  skipReason: null,
  sides: { base: uiSide, candidate: { ...uiSide, reason: null } },
  tests: [uiTest()],
  refused: [{ file: 'extra.json', scenarioId: null, reason: 'over_limit' }],
  results: [{ scenarioId: 's1', digest: 'd', base: uiTestRun('failed'), candidate: uiTestRun('passed') }],
  screens: [{ digest: uiShot, png: 'iVBORw0KGgo=' }],
  ...changes,
})
const uiResult = (report: unknown) => ({
  candidate: { kind: 'change', changes: [], checks: [], summary: 'Done.', scopeChanged: false },
  model: 'fixture-model',
  toolVersion: contract.RUNTIME_CODEX_VERSION,
  usage: { inputTokens: 1, outputTokens: 1 },
  uiReport: report,
})
const uiLane = (changes: Record<string, unknown> = {}, login: Record<string, unknown> = {}) => ({
  preview: { command: ['node', 'app/server.mjs'], port: 4100, routes: ['/login'] },
  uiTest: {
    seed: ['node', 'scripts/seed.mjs'],
    seedSeconds: 60,
    accounts: { member: { username: 'member@example.test', password: 'local-only-pass' } },
    login: {
      route: '/login',
      username: { by: 'name', name: 'Email' },
      password: { by: 'name', name: 'Password' },
      submit: role('Sign in'),
      success: { kind: 'path', route: '/dashboard' },
      ...login,
    },
    ...changes,
  },
})
const accounts = (count: number) =>
  Object.fromEntries(
    Array.from({ length: count }, (_, index) => [`a${index}`, { username: 'u', password: 'p' }])
  )
const screens = (count: number, png = 'iVBORw0KGgo=') =>
  Array.from({ length: count }, (_, index) => ({ digest: sha(index.toString(16).slice(-1), 64), png }))
const { route: _route, ...loginWithoutRoute } = uiLane().uiTest.login

/** The UI test lane's documents, kept and broken: a report the runner returns, the tests and the uiTest key. */
const UI_TEST_LANE: { name: string; value: unknown; label: string; allowed: boolean }[] = [
  { name: 'uiTest', value: uiTest(), label: 'a test of every step kind', allowed: true },
  { name: 'uiTest', value: uiTest({ account: undefined }), label: 'a test of no account', allowed: true },
  {
    name: 'uiTest',
    value: uiTest({ steps: Array.from({ length: 30 }, () => goto('/')) }),
    label: '30 steps',
    allowed: true,
  },
  {
    name: 'uiTest',
    value: uiTest({ steps: Array.from({ length: 31 }, () => goto('/')) }),
    label: '31 steps',
    allowed: false,
  },
  { name: 'uiTest', value: uiTest({ steps: [] }), label: 'no step', allowed: false },
  {
    name: 'uiTest',
    value: uiTest({ steps: [{ action: 'evaluate', script: 'document.title' }] }),
    label: 'an unknown action',
    allowed: false,
  },
  {
    name: 'uiTest',
    value: uiTest({ steps: [{ ...goto('/'), url: 'http://x' }] }),
    label: 'a step with an extra field',
    allowed: false,
  },
  { name: 'uiTest', value: uiTest({ extra: 1 }), label: 'a test with an extra field', allowed: false },
  {
    name: 'uiTest',
    value: uiTest({ steps: [goto('http://x')] }),
    label: 'a goto with a host',
    allowed: false,
  },
  { name: 'uiTest', value: uiTest({ steps: [goto('orders')] }), label: 'a relative goto', allowed: false },
  {
    name: 'uiTest',
    value: uiTest({ steps: [{ action: 'click', target: { by: 'css', selector: '#x' } }] }),
    label: 'a css target',
    allowed: false,
  },
  {
    name: 'uiTest',
    value: uiTest({ steps: [{ action: 'press', key: 'Control' }] }),
    label: 'a key outside the allowed keys',
    allowed: false,
  },
  {
    name: 'uiTest',
    value: uiTest({ steps: [{ action: 'click', target: { by: 'role', role: 'Button', name: 'x' } }] }),
    label: 'a role in capitals',
    allowed: false,
  },
  {
    name: 'uiTest',
    value: uiTest({ steps: [{ action: 'click', target: { by: 'testId', testId: 'a b' } }] }),
    label: 'a test id with a space',
    allowed: false,
  },
  {
    name: 'uiTest',
    value: uiTest({ steps: [{ action: 'screenshot', label: 'x'.repeat(101) }] }),
    label: 'a long screenshot label',
    allowed: false,
  },
  {
    name: 'uiTest',
    value: uiTest({
      steps: [
        {
          action: 'fill',
          target: { by: 'name', name: 'x' },
          value: { from: 'account', account: 'member', field: 'token' },
        },
      ],
    }),
    label: 'an account field other than username and password',
    allowed: false,
  },
  { name: 'uiTest', value: uiTest({ account: 'Member' }), label: 'an account in capitals', allowed: false },
  {
    name: 'uiTest',
    value: uiTest({ account: 'constructor' }),
    label: 'the account constructor',
    allowed: false,
  },
  {
    name: 'uiTest',
    value: uiTest({ account: 'constructors' }),
    label: 'the account constructors',
    allowed: true,
  },
  {
    name: 'runtimeWorkResult',
    value: uiResult(uiReport()),
    label: 'a report with login steps',
    allowed: true,
  },
  {
    name: 'runtimeWorkResult',
    value: uiResult(
      uiReport({
        status: 'skipped',
        skipReason: 'not_run',
        sides: null,
        refused: [],
        results: [],
        screens: [],
      })
    ),
    label: 'a report of a stalled judge',
    allowed: true,
  },
  {
    name: 'runtimeWorkResult',
    value: uiResult(uiReport({ screens: screens(16, 'A'.repeat(1_333_336)) })),
    label: '16 captures at the size bound',
    allowed: true,
  },
  {
    name: 'runtimeWorkResult',
    value: uiResult(uiReport({ screens: [{ digest: uiShot, png: 'A'.repeat(1_333_337) }] })),
    label: 'a capture past the size bound',
    allowed: false,
  },
  {
    name: 'runtimeWorkResult',
    value: uiResult(uiReport({ screens: screens(17) })),
    label: '17 captures',
    allowed: false,
  },
  {
    name: 'runtimeWorkResult',
    value: uiResult(uiReport({ verdict: 'passed' })),
    label: 'a report with an extra field',
    allowed: false,
  },
  {
    name: 'runtimeWorkResult',
    value: uiResult(uiReport({ skipReason: 'flaky' })),
    label: 'an unknown skip reason',
    allowed: false,
  },
  {
    name: 'runtimeWorkResult',
    value: uiResult(uiReport({ tests: Array.from({ length: 6 }, () => uiTest()) })),
    label: 'six tests',
    allowed: false,
  },
  {
    name: 'runtimeWorkResult',
    value: uiResult(uiReport({ sides: { base: { ...uiSide, log: 'x'.repeat(2001) }, candidate: uiSide } })),
    label: 'a side log past its bound',
    allowed: false,
  },
  {
    name: 'runtimeInput',
    value: { kind: 'perform', work: { ...workInput('change'), evaluationUiTests: [uiTest()] } },
    label: 'fixed UI tests',
    allowed: true,
  },
  {
    name: 'runtimeInput',
    value: {
      kind: 'perform',
      work: { ...workInput('change'), evaluationUiTests: Array.from({ length: 6 }, () => uiTest()) },
    },
    label: 'six fixed UI tests',
    allowed: false,
  },
  { name: 'factorySettings', value: uiLane(), label: 'a UI test with its login', allowed: true },
  {
    name: 'factorySettings',
    value: uiLane({ login: undefined, seed: undefined, seedSeconds: undefined }),
    label: 'a UI test of accounts only',
    allowed: true,
  },
  {
    name: 'factorySettings',
    value: uiLane({}, { success: undefined }),
    label: 'a login of no success',
    allowed: true,
  },
  { name: 'factorySettings', value: uiLane({ accounts: accounts(5) }), label: '5 accounts', allowed: true },
  { name: 'factorySettings', value: uiLane({ accounts: accounts(6) }), label: '6 accounts', allowed: false },
  {
    name: 'factorySettings',
    value: uiLane({ accounts: { Member: { username: 'u', password: 'p' } } }),
    label: 'an account name in capitals',
    allowed: false,
  },
  {
    name: 'factorySettings',
    value: uiLane({ accounts: { constructor: { username: 'u', password: 'p' } } }),
    label: 'the account name constructor',
    allowed: false,
  },
  { name: 'factorySettings', value: uiLane({ seedSeconds: 300 }), label: 'a 300 second seed', allowed: true },
  {
    name: 'factorySettings',
    value: uiLane({ seedSeconds: 301 }),
    label: 'a 301 second seed',
    allowed: false,
  },
  { name: 'factorySettings', value: uiLane({ seedSeconds: 0 }), label: 'a 0 second seed', allowed: false },
  {
    name: 'factorySettings',
    value: uiLane({ accounts: { member: { username: 'u', password: 'pass\u0007' } } }),
    label: 'a password with a control character',
    allowed: false,
  },
  {
    name: 'factorySettings',
    value: uiLane({ accounts: { member: { username: 'é'.repeat(200), password: '😀'.repeat(200) } } }),
    label: 'values at their length bound in characters',
    allowed: true,
  },
  {
    name: 'factorySettings',
    value: uiLane({ accounts: { member: { username: 'u', password: '😀'.repeat(201) } } }),
    label: 'a password past its length bound',
    allowed: false,
  },
  {
    name: 'factorySettings',
    value: uiLane({ accounts: { member: { username: 'u', password: 'p', role: 'admin' } } }),
    label: 'an account with an extra field',
    allowed: false,
  },
  {
    name: 'factorySettings',
    value: uiLane({}, { submit: { by: 'css', selector: 'button' } }),
    label: 'a css login target',
    allowed: false,
  },
  {
    name: 'factorySettings',
    value: uiLane({}, { route: 'https://login.example/' }),
    label: 'a login route with a host',
    allowed: false,
  },
  {
    name: 'factorySettings',
    value: { ...uiLane(), uiTest: { ...uiLane().uiTest, login: loginWithoutRoute } },
    label: 'a login of no route',
    allowed: false,
  },
  {
    name: 'factoryDefinition',
    value: { uiTest: uiLane().uiTest },
    label: 'a definition UI test',
    allowed: true,
  },
  { name: 'factoryDefinition', value: { uiTest: null }, label: 'a definition clearing it', allowed: true },
  {
    name: 'factoryDefinition',
    value: { uiTest: { ...uiLane().uiTest, seedSeconds: 301 } },
    label: 'a definition UI test past a bound',
    allowed: false,
  },
]

describe('the runtime contract in the server and TypeScript', () => {
  it('judges every instance the same on both sides', () => {
    const cases = instances()
    const server = serverJudges(cases.map(({ name, value }) => ({ name, value })))
    const judgements = cases.map((item, index) => ({
      label: `${item.name}: ${item.label}`,
      typescript: schemaOf(item.name).safeParse(item.value).success,
      server: server[index],
    }))
    expect(judgements.filter((item) => item.typescript !== item.server)).toEqual([])
    // The cases cover both outcomes, so agreement is not agreement on everything passing.
    expect(new Set(judgements.map((item) => item.typescript))).toEqual(new Set([true, false]))
  })

  it('keeps and breaks every rule beyond structure the same on both sides', () => {
    const server = serverJudges(RULES.map(({ name, value }) => ({ name, value })))
    const judgements = RULES.map((item, index) => ({
      label: `${item.name}: ${item.label}`,
      allowed: item.allowed,
      typescript: schemaOf(item.name).safeParse(item.value).success,
      server: server[index],
    }))
    // Each case is what its label says in TypeScript, and the server judges it the same.
    expect(judgements.filter((item) => item.typescript !== item.allowed)).toEqual([])
    expect(judgements.filter((item) => item.server !== item.allowed)).toEqual([])
  }, 60_000)

  it('keeps and breaks the UI test lane the same on both sides', () => {
    const server = serverJudges(UI_TEST_LANE.map(({ name, value }) => ({ name, value })))
    const judgements = UI_TEST_LANE.map((item, index) => ({
      label: `${item.name}: ${item.label}`,
      allowed: item.allowed,
      typescript: schemaOf(item.name).safeParse(item.value).success,
      server: server[index],
    }))
    expect(judgements.filter((item) => item.typescript !== item.allowed)).toEqual([])
    expect(judgements.filter((item) => item.server !== item.allowed)).toEqual([])
  }, 60_000)
})

const user = (changes: Record<string, unknown> = {}) => ({
  id: 'admin',
  projectId: 'installation',
  revision: 1,
  createdAt: 1,
  updatedAt: 1,
  name: 'Operator',
  operator: true,
  enabled: true,
  ...changes,
})
const { id: _id, ...userWithoutId } = user()

/** Instances of each document of the authentication routes' HTTP contract it allows, and ones it refuses. */
const HTTP_AUTH: { name: string; value: unknown; label: string; allowed: boolean }[] = [
  { name: 'authCallbackQuery', value: { code: 'c', state: 's' }, label: 'a code and state', allowed: true },
  { name: 'authCallbackQuery', value: { code: '', state: '' }, label: 'empty values', allowed: true },
  {
    name: 'authCallbackQuery',
    value: { code: 'c', state: 's', session_state: 'x' },
    label: 'another parameter',
    allowed: true,
  },
  { name: 'authCallbackQuery', value: { code: 'c' }, label: 'no state', allowed: false },
  {
    name: 'authCallbackQuery',
    value: { code: ['a', 'b'], state: 's' },
    label: 'a repeated code',
    allowed: false,
  },
  {
    name: 'authCallbackQuery',
    value: { code: 'c', state: ['s', 't'] },
    label: 'a repeated state',
    allowed: false,
  },
  { name: 'sessionRequest', value: { token: 'x' }, label: 'a token', allowed: true },
  { name: 'sessionRequest', value: { token: 'a'.repeat(8192) }, label: 'the longest token', allowed: true },
  {
    name: 'sessionRequest',
    value: { token: '😀'.repeat(4096) },
    label: 'the longest astral token',
    allowed: true,
  },
  { name: 'sessionRequest', value: { token: '\ud800' }, label: 'a lone surrogate', allowed: true },
  { name: 'sessionRequest', value: { token: 'a'.repeat(8193) }, label: 'a long token', allowed: false },
  {
    name: 'sessionRequest',
    value: { token: '😀'.repeat(4097) },
    label: 'a token long in UTF-16 only',
    allowed: false,
  },
  { name: 'sessionRequest', value: { token: '' }, label: 'an empty token', allowed: false },
  { name: 'sessionRequest', value: { token: 1 }, label: 'a number', allowed: false },
  { name: 'sessionRequest', value: { token: 'x', admin: true }, label: 'an extra field', allowed: false },
  { name: 'sessionRequest', value: ['x'], label: 'a list', allowed: false },
  { name: 'sessionRequest', value: null, label: 'null', allowed: false },
  { name: 'healthResponse', value: { ready: true }, label: 'ready', allowed: true },
  { name: 'healthResponse', value: { ready: false }, label: 'not ready', allowed: false },
  { name: 'authConfigResponse', value: { mode: 'local' }, label: 'the local mode', allowed: true },
  { name: 'authConfigResponse', value: { mode: 'cognito' }, label: 'the Cognito mode', allowed: true },
  { name: 'authConfigResponse', value: { mode: 'saml' }, label: 'another mode', allowed: false },
  { name: 'sessionResponse', value: { user: user() }, label: 'a person', allowed: true },
  { name: 'sessionResponse', value: { user: user({ agent: true }) }, label: 'the agent', allowed: true },
  { name: 'sessionResponse', value: { user: userWithoutId }, label: 'a user without its id', allowed: false },
  {
    name: 'sessionResponse',
    value: { user: user({ token: 'x' }) },
    label: 'a user with a field the record has not',
    allowed: false,
  },
  {
    name: 'sessionResponse',
    value: { user: user(), token: 'x' },
    label: 'a token beside the user',
    allowed: false,
  },
  { name: 'sessionEndResponse', value: { ok: true }, label: 'signed out', allowed: true },
  { name: 'sessionEndResponse', value: { ok: 'true' }, label: 'a text', allowed: false },
  { name: 'usersResponse', value: { users: [] }, label: 'no users', allowed: true },
  {
    name: 'usersResponse',
    value: { users: [user(), user({ id: 'agent', agent: true })] },
    label: 'users',
    allowed: true,
  },
  {
    name: 'usersResponse',
    value: { users: [user({ operator: 'yes' })] },
    label: 'a malformed user',
    allowed: false,
  },
]

// The documents are the contract's source, so the server's validator of them is judged against what each
// instance is stated to be.
describe('the authentication HTTP contract in the server', () => {
  it('judges every instance of every document as stated', () => {
    const server = serverJudges(
      HTTP_AUTH.map(({ name, value }) => ({ name, value })),
      'http/auth'
    )
    const judgements = HTTP_AUTH.map((item, index) => ({
      label: `${item.name}: ${item.label}`,
      allowed: item.allowed,
      server: server[index],
    }))
    expect(judgements.filter((item) => item.server !== item.allowed)).toEqual([])
    // Every document is judged, each with an instance it allows and one it refuses.
    const documents = new Set(HTTP_AUTH.map((item) => item.name))
    expect(documents.size).toBe(7)
    for (const name of documents)
      expect(new Set(HTTP_AUTH.filter((item) => item.name === name).map((item) => item.allowed))).toEqual(
        new Set([true, false])
      )
  })
})
