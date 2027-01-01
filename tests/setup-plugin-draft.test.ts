import { afterEach, beforeAll, describe, expect, it } from 'vitest'
import {
  DEFAULT_LIMITS,
  DEFAULT_TOKEN_LIMIT,
  DEFAULT_METRICS,
  FACTORY_HOOK_TIMEOUT_MS,
  FACTORY_POLL_MS,
  FACTORY_READ_TIMEOUT_MS,
  FACTORY_RETRY_BACKOFF_MS,
  FACTORY_STALL_MS,
  FACTORY_TURN_TIMEOUT_MS,
  FACTORY_TURNS,
} from '@milo/core'
import { INSTALL_HOOK_TIMEOUT_MS, buildDraft } from '../plugins/milo/scripts/lib/draft.mjs'
import { buildDefinitionParser, parseFactoryDefinition } from './support/definition-parser.js'
import { SERVER_BUILD_TIMEOUT_MS } from './support/server-binary.js'
import { cleanTemporary, repository, testIo } from './support/setup-plugin.js'

beforeAll(buildDefinitionParser, SERVER_BUILD_TIMEOUT_MS)
afterEach(cleanTemporary)

/** A commit's files as the draft reads them. */
const tree = (files: Record<string, string>, executables: string[] = []) => ({
  paths: Object.keys(files),
  has: (path: string) => path in files,
  read: async (path: string) => files[path] ?? null,
  executable: (path: string) => executables.includes(path),
})

/** The draft's front matter as Milo reads it, after checking Milo accepts the whole draft. */
function accepted(text: string) {
  const parsed = parseFactoryDefinition(text)
  expect(parsed, JSON.stringify(parsed)).not.toHaveProperty('problems')
  return (parsed as { definition: Record<string, unknown> }).definition
}

/** Keys no evidence decides and no default fills: the draft never invents them. */
const FORBIDDEN = ['name', 'requiredCi', 'preview', 'uiTest']

const evidenceOf = (items: { key: string; evidence: string }[], key: string) =>
  items.find((item) => item.key === key)?.evidence
const leftOut = (items: { kind: string; name: string; reason: string }[], name: string) =>
  items.find((item) => item.name === name)

/**
 * The keys a draft's text names evidence (근거) for, and the ones it marks as defaults (기본값): on their own line, or
 * by a comment line that holds for everything below it. Its list of checks is left out.
 */
function marks(text: string) {
  const named: string[] = []
  const defaulted: string[] = []
  let section = ''
  let below = false
  for (const line of text.split('\n')) {
    if (line.startsWith('#')) below ||= line.includes('기본값')
    const [, indent, name, value] = /^( *)(\w+):(.*)$/.exec(line) ?? []
    if (!name) continue
    if (!indent) section = name
    if (!value || section === 'checks') continue
    const key = indent ? `${section}.${name}` : name
    if (value.includes('# 근거: ')) named.push(key)
    if (below || value.includes('# 기본값')) defaulted.push(key)
  }
  return { named, defaulted }
}

describe('the MILO.md draft from repository evidence', () => {
  it("declares a yarn repository's own yarn, which the image lacks, and installs with it", async () => {
    for (const [version, extra, install] of [
      ['1.22.22', {}, 'yarn install --frozen-lockfile'],
      ['4.5.0', { '.yarnrc.yml': 'nodeLinker: node-modules\n' }, 'yarn install --immutable'],
    ] as const) {
      const manifest = { packageManager: `yarn@${version}+sha512.abc123`, scripts: { test: 'jest' } }
      const files = { 'package.json': JSON.stringify(manifest), 'yarn.lock': '', ...extra }
      const definition = accepted((await buildDraft(tree(files), null)).text)
      expect(definition).toMatchObject({ tools: { yarn: version }, hooks: { after_create: install } })
    }
  })

  it('drafts no yarn install when the repository names no explicit yarn version, and says why', async () => {
    for (const manifest of [{}, { packageManager: 'yarn' }, { packageManager: 'yarn@stable' }]) {
      const draft = await buildDraft(
        tree({ 'package.json': JSON.stringify(manifest), 'yarn.lock': '' }),
        null
      )
      const definition = accepted(draft.text)
      expect(definition).not.toHaveProperty('tools')
      expect(definition).not.toHaveProperty('hooks.after_create')
      expect(leftOut(draft.leftOut, 'yarn install --frozen-lockfile')?.reason).toContain('needs yarn')
    }
  })

  it("names a nested yarn project's version with the install it leaves out", async () => {
    const draft = await buildDraft(
      tree({
        'site/package.json': JSON.stringify({ packageManager: 'yarn@1.22.22' }),
        'site/yarn.lock': '',
      }),
      null
    )
    expect(leftOut(draft.leftOut, 'site/yarn.lock')?.reason).toContain('tools.yarn: "1.22.22"')
  })

  it("fills every key no evidence decides with Milo's own default, and leaves the body empty", async () => {
    const draft = await buildDraft(tree({}), null)
    const parsed = parseFactoryDefinition(draft.text)
    if ('problems' in parsed) throw new Error(parsed.problems.join(' '))
    // Written out, the defaults are exactly what Milo applies to a definition that leaves the keys out.
    expect(parsed.definition).toMatchObject({
      limits: {
        rounds: DEFAULT_LIMITS.rounds,
        activeMinutes: DEFAULT_LIMITS.activeMs / 60_000,
        tokens: DEFAULT_TOKEN_LIMIT,
      },
      polling: { interval_ms: FACTORY_POLL_MS.default },
      agent: { max_turns: FACTORY_TURNS.default, max_retry_backoff_ms: FACTORY_RETRY_BACKOFF_MS.default },
      codex: {
        stall_timeout_ms: FACTORY_STALL_MS.default,
        turn_timeout_ms: FACTORY_TURN_TIMEOUT_MS.default,
        read_timeout_ms: FACTORY_READ_TIMEOUT_MS.default,
      },
      hooks: { timeout_ms: FACTORY_HOOK_TIMEOUT_MS.default },
      landing: { enabled: true, ciRetries: 1 },
      tracker: { writeBack: true },
      metrics: {
        goal: DEFAULT_METRICS.goal,
        tension: DEFAULT_METRICS.tension,
        window_days: DEFAULT_METRICS.windowDays,
      },
    })
    expect(parsed.ignored).toEqual([])
    // A draft that installs dependencies gives its hook the range's maximum instead of the default.
    expect(INSTALL_HOOK_TIMEOUT_MS).toBe(FACTORY_HOOK_TIMEOUT_MS.max)
    // An empty body keeps the instructions the project already works under.
    expect(parsed.body).toBe('')
  })

  it('marks each key in its text with its evidence or as a default, and states no concurrency and no body', async () => {
    const files = {
      '.nvmrc': '24.13.0\n',
      'pnpm-lock.yaml': '',
      'package.json': '{"scripts":{"test":"jest"}}',
    }
    const states = [
      { name: 'Todo', type: 'unstarted' },
      { name: 'Done', type: 'completed' },
    ]
    const full = await buildDraft(tree(files), { provider: 'linear', scope: 'ENG', states, labels: ['milo'] })
    const evidence = {
      'tools.node': '.nvmrc',
      'hooks.after_create': 'pnpm-lock.yaml',
      // The reason the install gives; the keys below name what the tracker has.
      'hooks.timeout_ms': 'install',
      'tracker.active_states': 'Todo',
      'tracker.terminal_states': 'Done',
      'tracker.required_labels': 'milo',
    }
    for (const [draft, expected] of [
      [full, evidence],
      [await buildDraft(tree({}), null), {}],
    ] as const) {
      const parsed = parseFactoryDefinition(draft.text)
      if ('problems' in parsed) throw new Error(parsed.problems.join(' '))
      const { checks: _, ...sections } = parsed.definition
      const keys = Object.entries(sections).flatMap(([section, values]) =>
        Object.keys(values as object).map((key) => `${section}.${key}`)
      )
      const { named, defaulted } = marks(draft.text)
      expect(named.toSorted()).toEqual(Object.keys(expected).toSorted())
      expect([...named, ...defaulted].toSorted()).toEqual(keys.toSorted())
      for (const [key, source] of Object.entries(expected))
        expect(evidenceOf(draft.items, key), key).toContain(source)
      expect(keys.filter((key) => key.includes('concurrent'))).toEqual([])
      expect(parsed.body).toBe('')
    }
  })

  it('drafts a Node.js/pnpm repository: the declared tool, the frozen install and its check scripts', async () => {
    const draft = await buildDraft(
      tree({
        'package.json': JSON.stringify({
          engines: { node: '>=24' },
          scripts: {
            test: 'vitest run',
            lint: 'eslint .',
            typecheck: 'tsc --noEmit',
            'format:check': 'prettier --check .',
            format: 'prettier --write .',
            dev: 'vite',
            'test:watch': 'vitest --watch',
            'test:db': 'docker compose run --rm db-tests',
            verify: 'pnpm lint && pnpm test',
            release: 'changeset publish',
          },
        }),
        'pnpm-lock.yaml': 'lockfileVersion: 9.0\n',
        '.nvmrc': 'v24.13.0\n',
        'AGENTS.md': 'Run `pnpm test` and `pnpm lint` before a change.\n',
      }),
      null
    )
    const front = accepted(draft.text)
    expect(front.tools).toEqual({ node: '24.13.0' })
    expect(front.hooks).toEqual({ after_create: 'pnpm install --frozen-lockfile', timeout_ms: 600000 })
    expect(front.checks).toEqual([
      { name: 'test', command: ['pnpm', 'test'], kind: 'test' },
      { name: 'lint', command: ['pnpm', 'run', 'lint'], kind: 'lint' },
      { name: 'typecheck', command: ['pnpm', 'run', 'typecheck'], kind: 'type' },
      // A tool the draft does not recognise declares no kind: Milo reads it as other.
      { name: 'format:check', command: ['pnpm', 'run', 'format:check'] },
    ])
    expect(draft.text).toContain('kind: test # 근거: 명령이 실행하는 도구 vitest')
    for (const key of FORBIDDEN) expect(front).not.toHaveProperty(key)
    expect(evidenceOf(draft.items, 'tools.node')).toBe('.nvmrc')
    expect(evidenceOf(draft.items, 'hooks.after_create')).toBe('pnpm-lock.yaml')
    expect(evidenceOf(draft.items, 'hooks.timeout_ms')).toContain('dependency install hook')
    expect(evidenceOf(draft.items, 'checks.lint')).toBe('package.json scripts.lint')
    expect(draft.items.find((item) => item.key === 'checks.test')?.harness).toBe('AGENTS.md')
    // Every item points at its evidence, also in the draft itself.
    for (const item of draft.items) expect(item.evidence).toBeTruthy()
    expect(draft.text).toContain('# 근거: .nvmrc')
    // Check candidates found but left out, each with its reason; scripts that are no checks are no candidates.
    for (const name of ['format', 'test:watch', 'test:db', 'verify'])
      expect(leftOut(draft.leftOut, name)?.reason).toBeTruthy()
    for (const name of ['dev', 'release']) expect(leftOut(draft.leftOut, name)).toBeUndefined()
  })

  it('declares a kind only for a script whose whole command runs one tool it recognises', async () => {
    const draft = await buildDraft(
      tree({
        'package.json': JSON.stringify({
          scripts: {
            check: 'tsc -b && eslint .',
            'types:check': 'vue-tsc --noEmit',
            'lint:css': 'stylelint "**/*.css"',
            'test:unit': 'node --test',
            'test:e2e': 'playwright test',
          },
        }),
        'package-lock.json': '{}\n',
      }),
      null
    )
    expect(accepted(draft.text).checks).toEqual([
      { name: 'check', command: ['npm', 'run', 'check'] },
      { name: 'types:check', command: ['npm', 'run', 'types:check'], kind: 'type' },
      { name: 'lint:css', command: ['npm', 'run', 'lint:css'] },
      { name: 'test:unit', command: ['npm', 'run', 'test:unit'], kind: 'test' },
      { name: 'test:e2e', command: ['npm', 'run', 'test:e2e'] },
    ])
  })

  it('drafts a workspace: a format script that runs a check script, and each nested lockfile with its install', async () => {
    const draft = await buildDraft(
      tree({
        'package.json': JSON.stringify({
          scripts: { format: 'node scripts/format-check.mjs', 'format:fix': 'prettier --write .' },
        }),
        'pnpm-lock.yaml': 'lockfileVersion: 9.0\n',
        'packages/ops/pyproject.toml': '[project]\nname = "ops"\n',
        'packages/ops/uv.lock': 'version = 1\n',
        'packages/agent/builder/package-lock.json': '{}\n',
        'node_modules/some-dependency/package-lock.json': '{}\n',
      }),
      null
    )
    const front = accepted(draft.text)
    expect(front.checks).toEqual([{ name: 'format', command: ['pnpm', 'run', 'format'] }])
    expect(leftOut(draft.leftOut, 'format:fix')?.reason).toBe('changes files instead of checking them')
    // Only the root install is drafted; each nested lockfile is reported with the install it would take.
    expect(front.hooks).toEqual({ after_create: 'pnpm install --frozen-lockfile', timeout_ms: 600000 })
    expect(leftOut(draft.leftOut, 'packages/ops/uv.lock')).toMatchObject({
      kind: 'hook',
      reason: expect.stringContaining('uv sync --frozen --directory packages/ops'),
    })
    expect(leftOut(draft.leftOut, 'packages/agent/builder/package-lock.json')?.reason).toContain(
      'npm ci --prefix packages/agent/builder'
    )
    expect(leftOut(draft.leftOut, 'node_modules/some-dependency/package-lock.json')).toBeUndefined()
  })

  it('names the explicit tool version a nested lockfile’s directory pins, without drafting it', async () => {
    const draft = await buildDraft(
      tree({
        'package.json': JSON.stringify({ scripts: { test: 'nx run-many -t test' } }),
        'pnpm-lock.yaml': 'lockfileVersion: 9.0\n',
        'services/api/go.mod': 'module example.test/api\n\ngo 1.27.0\n\ntoolchain go1.27.5\n',
        'services/api/go.sum': '',
        'services/worker/go.mod': 'module example.test/worker\n\ngo 1.26\n',
        'services/worker/go.sum': '',
        'tools/eval/.python-version': '3.13.2\n',
        'tools/eval/uv.lock': 'version = 1\n',
        'tools/report/uv.lock': 'version = 1\n',
      }),
      null
    )
    const front = accepted(draft.text)
    // Nothing below the root decides the definition: no tool and no install of those directories.
    expect(front.tools).toBeUndefined()
    expect(front.hooks).toEqual({ after_create: 'pnpm install --frozen-lockfile', timeout_ms: 600000 })
    expect(leftOut(draft.leftOut, 'services/api/go.sum')?.reason).toContain(
      'tools.go: "1.27.5" (services/api/go.mod toolchain)'
    )
    expect(leftOut(draft.leftOut, 'services/worker/go.sum')?.reason).toContain(
      'tools.go: "1.26" (services/worker/go.mod go)'
    )
    expect(leftOut(draft.leftOut, 'tools/eval/uv.lock')?.reason).toContain(
      'tools.python: "3.13.2" (tools/eval/.python-version)'
    )
    // A directory that pins no version still says that its tools need declaring.
    expect(leftOut(draft.leftOut, 'tools/report/uv.lock')?.reason).toContain('declare the tools it needs')
  })

  it('drafts a Python repository locked with uv, and one locked with Poetry whose tool is not declared', async () => {
    const uv = await buildDraft(
      tree({
        'pyproject.toml':
          '[project]\nname = "orders"\n\n[tool.pytest.ini_options]\naddopts = "-q"\n\n[tool.ruff]\nline-length = 100\n',
        'uv.lock': 'version = 1\n',
        '.python-version': '3.12.4\n',
        '.tool-versions': 'uv 0.5.11\n',
      }),
      null
    )
    const front = accepted(uv.text)
    expect(front.tools).toEqual({ uv: '0.5.11', python: '3.12.4' })
    expect(front.hooks).toEqual({ after_create: 'uv sync --frozen', timeout_ms: 600000 })
    expect(front.checks).toEqual([
      { name: 'pytest', command: ['uv', 'run', '--frozen', 'pytest'], kind: 'test' },
      { name: 'ruff', command: ['uv', 'run', '--frozen', 'ruff', 'check', '.'], kind: 'lint' },
    ])
    expect(evidenceOf(uv.items, 'checks.pytest')).toBe('pyproject.toml [tool.pytest.ini_options]')
    expect(evidenceOf(uv.items, 'tools.python')).toBe('.python-version')

    const poetry = await buildDraft(
      tree({
        'pyproject.toml':
          '[tool.poetry]\nname = "orders"\n\n[tool.poetry.group.dev.dependencies]\npytest = "^8.0"\n',
        'poetry.lock': '# lock\n',
        '.python-version': '3.11\n',
      }),
      null
    )
    const other = accepted(poetry.text)
    expect(other.tools).toEqual({ python: '3.11' })
    // The install needs Poetry, which neither the image nor a tool version file provides.
    expect(other.hooks).not.toHaveProperty('after_create')
    expect(poetry.leftOut).toContainEqual(
      expect.objectContaining({
        kind: 'hook',
        evidence: 'poetry.lock',
        reason: expect.stringContaining('poetry'),
      })
    )
    expect(other.checks).toEqual([{ name: 'pytest', command: ['poetry', 'run', 'pytest'], kind: 'test' }])
  })

  it('drafts a Go module from its toolchain and a JVM build from its compiler release and wrapper', async () => {
    const go = await buildDraft(
      tree({ 'go.mod': 'module example.test/orders\n\ngo 1.22\n\ntoolchain go1.22.5\n', 'go.sum': '' }),
      null
    )
    const goFront = accepted(go.text)
    expect(goFront.tools).toEqual({ go: '1.22.5' })
    expect(goFront.hooks).toEqual({ after_create: 'go mod download', timeout_ms: 600000 })
    expect(goFront.checks).toEqual([
      { name: 'go-test', command: ['go', 'test', './...'], kind: 'test' },
      { name: 'go-vet', command: ['go', 'vet', './...'], kind: 'lint' },
    ])
    expect(evidenceOf(go.items, 'tools.go')).toBe('go.mod toolchain')

    const maven = await buildDraft(
      tree(
        {
          'pom.xml':
            '<project><properties><maven.compiler.release>21</maven.compiler.release></properties></project>',
          mvnw: '#!/bin/sh\n',
        },
        ['mvnw']
      ),
      null
    )
    const mavenFront = accepted(maven.text)
    expect(mavenFront.tools).toEqual({ java: '21' })
    expect(mavenFront.hooks).toEqual({
      after_create: './mvnw -B -q dependency:go-offline',
      timeout_ms: 600000,
    })
    expect(mavenFront.checks).toEqual([
      { name: 'maven-test', command: ['./mvnw', '-B', '-o', 'test'], kind: 'test' },
    ])

    const gradle = await buildDraft(
      tree({
        'build.gradle.kts': 'java { toolchain { languageVersion = JavaLanguageVersion.of(17) } }\n',
        gradlew: '#!/bin/sh\n',
      }),
      null
    )
    const gradleFront = accepted(gradle.text)
    expect(gradleFront.tools).toEqual({ java: '17' })
    // A wrapper committed without its executable bit runs through sh.
    expect(gradleFront.checks).toEqual([
      { name: 'gradle-test', command: ['sh', './gradlew', '--no-daemon', '--offline', 'test'], kind: 'test' },
    ])
    // Without a declared Java the JVM install is left out with its reason, and the check still goes to Milo.
    const undeclared = await buildDraft(
      tree({ 'pom.xml': '<project/>', mvnw: '#!/bin/sh\n' }, ['mvnw']),
      null
    )
    expect(accepted(undeclared.text).hooks).not.toHaveProperty('after_create')
    expect(undeclared.leftOut).toContainEqual(
      expect.objectContaining({ kind: 'hook', reason: expect.stringContaining('java') })
    )
    expect(accepted(undeclared.text).checks).toEqual([
      { name: 'maven-test', command: ['./mvnw', '-B', '-o', 'test'], kind: 'test' },
    ])
  })

  it('declares explicit versions only and mise registry names only', async () => {
    const draft = await buildDraft(
      tree({
        '.nvmrc': 'lts/iron\n',
        '.mise.toml': '[tools]\n"npm:prettier" = "3.3.0"\nterraform = "latest"\nruby = ["3.3.1", "3.2"]\n',
      }),
      null
    )
    expect(accepted(draft.text).tools).toEqual({ ruby: '3.3.1' })
    for (const name of ['node', 'npm:prettier', 'terraform'])
      expect(leftOut(draft.leftOut, name)?.kind).toBe('tool')
  })

  it('selects tickets by the tracker’s own states and an existing label, and reports what it cannot name', async () => {
    const linear = await buildDraft(tree({}), {
      provider: 'linear',
      scope: 'ENG',
      states: [
        { name: 'Backlog', type: 'backlog' },
        { name: 'Todo', type: 'unstarted' },
        { name: 'In Progress', type: 'started' },
        { name: 'In Review', type: 'started' },
        { name: 'Done', type: 'completed' },
        { name: 'Canceled', type: 'canceled' },
      ],
      labels: ['Bug', 'Milo'],
    })
    expect(accepted(linear.text).tracker).toEqual({
      writeBack: true,
      active_states: ['Todo', 'In Progress', 'In Review'],
      terminal_states: ['Done', 'Canceled'],
      required_labels: ['Milo'],
    })
    expect(evidenceOf(linear.items, 'tracker.active_states')).toContain('unstarted')
    expect(leftOut(linear.leftOut, 'Backlog')?.kind).toBe('state')

    const jira = await buildDraft(
      tree({}),
      {
        provider: 'jira',
        scope: 'ORD',
        states: [
          { name: 'To Do', type: 'new' },
          { name: 'In Progress', type: 'indeterminate' },
          { name: 'Done', type: 'done' },
        ],
        labels: ['backend'],
      },
      { label: 'factory' }
    )
    const jiraFront = accepted(jira.text)
    expect(jiraFront.tracker).toEqual({
      writeBack: true,
      active_states: ['To Do', 'In Progress'],
      terminal_states: ['Done'],
    })
    expect(jira.trackerGaps).toEqual(['label'])
    expect(leftOut(jira.leftOut, 'factory')?.kind).toBe('label')

    const github = await buildDraft(tree({}), {
      provider: 'github',
      scope: 'team/agent',
      states: [
        { name: 'open', type: 'open' },
        { name: 'closed', type: 'closed' },
      ],
      labels: ['milo'],
    })
    expect(accepted(github.text).tracker).toEqual({
      writeBack: true,
      active_states: ['open'],
      terminal_states: ['closed'],
      required_labels: ['milo'],
    })
    // Milo's own ticket review label is never required.
    const reserved = await buildDraft(
      tree({}),
      { provider: 'github', scope: 'team/agent', states: [], labels: ['milo-ticket-reviewed'] },
      { label: 'milo-ticket-reviewed' }
    )
    // Only the write-back default is written: no selection names the reserved label.
    expect(accepted(reserved.text).tracker).toEqual({ writeBack: true })
  })
})

describe('the draft subcommand', () => {
  const tracker = (labels: string[]) => async (url: string) => {
    expect(url).toBe('https://api.github.com/repos/team/agent/labels?per_page=100')
    return Response.json(labels.map((name) => ({ name })))
  }

  it('reads the default branch, not the working tree, and reads the tracker with the named token only', async () => {
    const repo = await repository({
      'package.json': JSON.stringify({ scripts: { test: 'node --test' } }),
      'package-lock.json': '{}',
    })
    const t = testIo({ env: { TRACKER_TOKEN: 'tracker-secret-token-value' }, fetch: tracker(['milo']) })
    const output = await t.run(
      'draft',
      '--repo',
      repo.dir,
      '--tracker',
      'github',
      '--tracker-scope',
      'team/agent',
      '--tracker-token-env',
      'TRACKER_TOKEN'
    )
    expect(output.ok).toBe(true)
    const front = accepted(output.result.draft as string)
    expect(front.hooks).toEqual({ after_create: 'npm ci', timeout_ms: 600000 })
    expect(front.checks).toEqual([{ name: 'test', command: ['npm', 'test'], kind: 'test' }])
    expect(front.tracker).toMatchObject({ required_labels: ['milo'] })
    expect(t.requests).toHaveLength(1)
    expect(t.requests[0]!.headers.authorization).toBe('Bearer tracker-secret-token-value')
    expect(t.printed()).not.toContain('tracker-secret-token-value')
    expect(t.calls.some((call) => call.args.join(' ').includes('tracker-secret-token-value'))).toBe(false)
  })

  it('makes no draft when MILO.md is on the default branch already', async () => {
    const repo = await repository({ 'MILO.md': '---\nchecks: []\n---\n', 'package.json': '{}' })
    const t = testIo()
    const output = await t.run('draft', '--repo', repo.dir)
    expect(output.ok).toBe(true)
    expect(output.result).toMatchObject({ existing: true, draft: null })
    expect(output.remaining.map((item) => item.id)).toContain('milo_md_exists')
  })
})
