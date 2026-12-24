import { readFile, readdir } from 'node:fs/promises'
import { matchesGlob, posix } from 'node:path'
import assert from 'node:assert/strict'
import { hash } from './cloud/common.mjs'

/** Directories no check reads: dependencies, build and test output, and hidden local state. */
const SKIPPED = new Set([
  'node_modules',
  'dist',
  'coverage',
  'test-results',
  'playwright-report',
  'cdk.out',
  'cdk.out.ci',
])
/** Every file of the repository outside `SKIPPED` and hidden directories, as a slash path from its root. */
async function tree(directory = ''): Promise<string[]> {
  const result: string[] = []
  for (const entry of await readdir(directory || '.', { withFileTypes: true })) {
    const path = directory ? `${directory}/${entry.name}` : entry.name
    if (!entry.isDirectory()) result.push(path)
    else if (!SKIPPED.has(entry.name) && !entry.name.startsWith('.')) result.push(...(await tree(path)))
  }
  return result
}
/** Every broken repository rule: its violations, one per line, and what to do instead; reported together. */
const failures: string[] = []
function refuse(found: string[], rule: string, instead: string) {
  if (found.length) failures.push(`${rule}:\n  ${found.join('\n  ')}\n${instead}`)
}
const repository = await tree()

// Every decision the ADR index names is a document under docs/adr; adr-writer lints the documents themselves.
const mapping = JSON.parse(await readFile('docs/adr/.mapping.json', 'utf8')) as {
  categories: Record<string, { adrs: { path: string }[] }>
}
const indexed = Object.values(mapping.categories).flatMap((category) => category.adrs.map((adr) => adr.path))
const files = new Set(repository)
refuse(
  indexed.filter((path) => !path.startsWith('docs/adr/') || !files.has(path)),
  'docs/adr/.mapping.json indexes a decision that is not a document under docs/adr',
  'Fix its path in the index, or record the decision with /adr-new.'
)
const CODE = /\.(?:ts|mts|cts|js|mjs|cjs|vue)$/
const sources = new Map<string, string>()
for (const path of repository.filter((path) => CODE.test(path)))
  sources.set(path, await readFile(path, 'utf8'))

/** The module specifiers a source imports, re-exports or requires. */
const SPECIFIER = /(?:\bfrom\s*|\bimport\s*\(\s*|\brequire\s*\(\s*|^\s*import\s+)(['"])([^'"\n]+)\1/gm
const specifiers = (source: string) => [...source.matchAll(SPECIFIER)].map((match) => match[2]!)

// Each workspace package reaches another only through its workspace export (`@milo/<name>`), and core and runner
// stay runtime-neutral: record types and zod schemas, no filesystem, network, database or provider SDK.
const NEUTRAL: Record<string, string[]> = { core: ['zod'], runner: ['zod', '@milo/core'] }
const crossing: string[] = []
const deep: string[] = []
const neutral: string[] = []
const fixtures: string[] = []
let count = 0
for (const [path, source] of sources) {
  const [, name, area] = /^packages\/([^/]+)\/([^/]+)/.exec(path) ?? []
  for (const specifier of specifiers(source)) {
    if (/^@milo\/[^/]+\/./.test(specifier)) deep.push(`${path}: ${specifier}`)
    if (!name) continue
    const relative = specifier.startsWith('.')
    if (relative && !posix.join(posix.dirname(path), specifier).startsWith(`packages/${name}/`))
      crossing.push(`${path}: ${specifier}`)
    if (area === 'src' && NEUTRAL[name] && !relative && !NEUTRAL[name].includes(specifier))
      neutral.push(`${path}: ${specifier}`)
    if (area === 'src' && /(?:^|\/)tests\/support(?:\/|$)/.test(specifier))
      fixtures.push(`${path}: ${specifier}`)
  }
  if (name && area === 'src') count++
}
refuse(
  crossing,
  'A workspace package imports another package by a relative path',
  'Import it through its workspace export (`@milo/core`, `@milo/runner`) and add what you need to that ' +
    "package's src/index.ts."
)
refuse(
  deep,
  'An import reaches into a workspace package past its export',
  "Import the package's root (`@milo/core`) and export what you need from its src/index.ts."
)
refuse(
  neutral,
  'packages/core and packages/runner import only zod (and runner @milo/core)',
  'They hold record types, display rules and the zod schemas contracts are generated from. Put filesystem, ' +
    'network, database and provider work in the Go server (server/internal/...).'
)
refuse(
  fixtures,
  'Product code imports test support',
  'Keep test doubles and fixtures in tests/; product code takes its collaborators as parameters.'
)
for (const name of Object.keys(NEUTRAL)) {
  const { exports } = JSON.parse(await readFile(`packages/${name}/package.json`, 'utf8')) as {
    exports: Record<string, { types?: string }>
  }
  assert.deepEqual(
    [Object.keys(exports), exports['.']?.types],
    [['.'], './src/index.ts'],
    `@milo/${name} exports one entry, src/index.ts: export a new name from src/index.ts rather than adding a ` +
      'subpath export.'
  )
}

// File names: TypeScript and JavaScript in kebab-case, Vue components in PascalCase.
const kebab = (name: string) =>
  name
    .replace(/([a-z0-9])([A-Z])/g, '$1-$2')
    .replace(/[_\s]+/g, '-')
    .toLowerCase()
refuse(
  [...sources.keys()]
    .map((path) => [path, posix.basename(path)] as const)
    .filter(([, name]) =>
      name.endsWith('.vue')
        ? !/^[A-Z][A-Za-z0-9]*\.vue$/.test(name)
        : !/^[a-z0-9]+(?:-[a-z0-9]+)*(?:\.[a-z0-9]+(?:-[a-z0-9]+)*)*\.[cm]?[jt]s$/.test(name)
    )
    .map(([path, name]) =>
      name.endsWith('.vue')
        ? `${path} (name it ${name[0]!.toUpperCase()}${name.slice(1).replace(/[-_](\w)/g, (_, c: string) => c.toUpperCase())})`
        : `${path} (name it ${kebab(name)})`
    ),
  'A file name breaks the naming rule',
  'Name TypeScript and JavaScript files in kebab-case and Vue components in PascalCase, and update its imports.'
)

// Tests: every file named as a test runs under one of the runners, and no other file declares tests, which no
// runner would run.
type Runner = { include?: string[]; exclude?: string[] }
const vitest = ((await import('../vitest.config.js')).default as { test: Runner }).test
const infra = ((await import('../packages/infra/vitest.config.js')).default as { test: Runner }).test
const browser = (await import('../playwright.config.js')).default as { testDir: string; testMatch?: string }
const browserDir = posix.normalize(browser.testDir)
const matches = (path: string, runner: Runner) =>
  (runner.include ?? []).some((glob) => matchesGlob(path, glob)) &&
  !(runner.exclude ?? []).some((glob) => matchesGlob(path, glob))
const collected = (path: string) =>
  matches(path, vitest) ||
  (path.startsWith('packages/infra/') && matches(path.slice('packages/infra/'.length), infra)) ||
  (path.startsWith(browserDir + '/') &&
    matchesGlob(path.slice(browserDir.length + 1), browser.testMatch ?? '**/*.@(spec|test).?(c|m)[jt]s?(x)'))
const TEST_NAME = /\.(?:test|spec)\.[cm]?[jt]s$/
refuse(
  [...sources.keys()].filter((path) => TEST_NAME.test(path) && !collected(path)),
  'A test file no runner collects',
  'Vitest runs packages/**/*.test.ts, tests/**/*.test.ts and scripts/**/*.test.mjs (packages/infra: its ' +
    `tests/**/*.test.ts), and Playwright ${browserDir}/**/*.spec.ts. Move the file there.`
)
// The recorded behavior of the deleted TypeScript server, which Go replay tests match byte for byte. Nothing can
// record it again, so the files never change.
const RECORDINGS = 'server/typescript-recordings.sha256'
const recorded = new Map(
  (await readFile(RECORDINGS, 'utf8'))
    .split('\n')
    .filter(Boolean)
    .map((line) => {
      const [digest, path] = line.split(/\s+/)
      return ['server/' + path!, digest!] as const
    })
)
const recordings = repository.filter((path) => /^server\/(?:.+\/)?testdata\/typescript-[^/]+$/.test(path))
assert.ok(recordings.length > 0 && recorded.size > 0, 'The TypeScript recordings were not found.')
const changed: string[] = []
for (const path of recordings) {
  const digest = hash(await readFile(path))
  if (!recorded.has(path)) changed.push(`${path}: not recorded`)
  else if (recorded.get(path) !== digest) changed.push(`${path}: changed`)
}
for (const path of recorded.keys()) if (!recordings.includes(path)) changed.push(`${path}: missing`)
refuse(
  changed,
  'A recording of the deleted TypeScript server differs from the recorded one',
  'Restore it (git checkout main -- <path>) and make the Go code reproduce it; no TypeScript server is left to ' +
    'record it again, so name test data written for Go without the typescript- prefix. When a contract change ' +
    'alters a recorded outcome, record it in the ADR first and change the expectation in the Go test, never the ' +
    `recording. ${RECORDINGS} lists their digests; do not edit it to pass this check.`
)
if (failures.length) {
  process.stderr.write(failures.join('\n\n') + '\n')
  process.exit(1)
}
process.stdout.write(
  `Quality checks passed: ${indexed.length} indexed decisions; ${count} package source files; package and ` +
    `fixture boundaries; file names; ${sources.size} sources; ${recordings.length} TypeScript recordings.\n`
)
