import { readFile, readdir } from 'node:fs/promises'
import { matchesGlob, posix } from 'node:path'
import assert from 'node:assert/strict'
import { hash } from './cloud/common.mjs'

/** Directories no check reads: dependencies, build and test output, and hidden local state. */
const SKIPPED = new Set([
  'node_modules',
  'dist',
  'target',
  'coverage',
  'test-results',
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
const CODE = /\.(?:ts|mts|cts|js|mjs|cjs)$/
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
    'network, database and provider work in the server (server/crates/...).'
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

// Dependencies: every package comes from the npm registry with its digest, never from a repository or a file's address.
const lock = JSON.parse((await readFile('bun.lock', 'utf8')).replace(/,(\s*[}\]])/g, '$1')) as {
  packages: Record<string, unknown[]>
}
refuse(
  Object.entries(lock.packages)
    .filter(
      ([, [name, source, , digest]]) =>
        !String(name).includes('@workspace:') && (source !== '' || !String(digest).startsWith('sha512-'))
    )
    .map(([name]) => name),
  'bun.lock takes a package from elsewhere than the npm registry',
  'Depend on a published version of it, which the registry gives with its digest.'
)

// File names: TypeScript and JavaScript in kebab-case.
const kebab = (name: string) =>
  name
    .replace(/([a-z0-9])([A-Z])/g, '$1-$2')
    .replace(/[_\s]+/g, '-')
    .toLowerCase()
refuse(
  [...sources.keys()]
    .map((path) => [path, posix.basename(path)] as const)
    .filter(([, name]) => !/^[a-z0-9]+(?:-[a-z0-9]+)*(?:\.[a-z0-9]+(?:-[a-z0-9]+)*)*\.[cm]?[jt]s$/.test(name))
    .map(([path, name]) => `${path} (name it ${kebab(name)})`),
  'A file name breaks the naming rule',
  'Name TypeScript and JavaScript files in kebab-case, and update its imports.'
)

// Tests: every file named as a test runs under one of the runners, and no other file declares tests, which no
// runner would run.
type Runner = { include?: string[]; exclude?: string[] }
const vitest = ((await import('../vitest.config.js')).default as { test: Runner }).test
const infra = ((await import('../packages/infra/vitest.config.js')).default as { test: Runner }).test
const matches = (path: string, runner: Runner) =>
  (runner.include ?? []).some((glob) => matchesGlob(path, glob)) &&
  !(runner.exclude ?? []).some((glob) => matchesGlob(path, glob))
const collected = (path: string) =>
  matches(path, vitest) ||
  (path.startsWith('packages/infra/') && matches(path.slice('packages/infra/'.length), infra))
const TEST_NAME = /\.(?:test|spec)\.[cm]?[jt]s$/
refuse(
  [...sources.keys()].filter((path) => TEST_NAME.test(path) && !collected(path)),
  'A test file no runner collects',
  'Vitest runs packages/**/*.test.ts, tests/**/*.test.ts and scripts/**/*.test.mjs (packages/infra: its ' +
    'tests/**/*.test.ts). Move the file there.'
)
// A Rust source belongs to a crate only when a crate root or a `mod` item names it, or the macro that declares a
// directory's files (server/crates/testmods). The compiler never reads any other, so its code, or its tests, would pass
// every check unseen.
const RUST_ROOT =
  /^(?:build|src\/(?:lib|main)|src\/bin\/[^/]+(?:\/main)?|(?:tests|benches|examples)\/[^/]+(?:\/main)?)\.rs$/
const crates = new Map<string, string[]>()
for (const path of repository) {
  const [, crate] = /^(server\/crates\/[^/]+)\/.+\.rs$/.exec(path) ?? []
  if (crate) crates.set(crate, [...(crates.get(crate) ?? []), path])
}
const unnamed: string[] = []
for (const [crate, paths] of crates) {
  const texts = await Promise.all(paths.map((path) => readFile(path, 'utf8')))
  const declared = texts.flatMap((text) =>
    [...text.matchAll(/^testmods::dir!\("([^"]+)"\);$/gm)].map(([, directory]) => `${crate}/${directory!}`)
  )
  const named = new Set(
    texts.flatMap((text) => [
      ...[...text.matchAll(/^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(?:r#)?(\w+)\s*;/gm)].map(([, name]) => name!),
      ...[...text.matchAll(/(?:\bpath\s*=\s*|\binclude!\s*\(\s*)"([^"]+)\.rs"/g)].map(([, file]) =>
        posix.basename(file!)
      ),
    ])
  )
  for (const path of paths) {
    const module = posix.basename(path) === 'mod.rs' ? posix.dirname(path) : path
    if (declared.includes(posix.dirname(module))) continue
    if (!RUST_ROOT.test(path.slice(crate.length + 1)) && !named.has(posix.basename(module, '.rs')))
      unnamed.push(path)
  }
}
refuse(
  unnamed,
  'A Rust source no crate compiles',
  'Name it with a `mod` item in the module it belongs to, move it into the directory of a test program that ' +
    'declares its files with `testmods::dir!`, or remove it.'
)

// The recorded behavior of the deleted TypeScript server, which replay tests match byte for byte. Nothing can record
// it again, so the files never change. A test may keep its own copy of one.
const RECORDINGS = 'server/typescript-recordings.sha256'
const recorded = new Map<string, string>(
  (await readFile(RECORDINGS, 'utf8'))
    .split('\n')
    .filter(Boolean)
    .map((line) => {
      const [digest, path] = line.split(/\s+/)
      return [`${posix.basename(path!)} ${digest!}`, path!]
    })
)
const recordings = repository.filter((path) =>
  /^server\/(?:.+\/)?testdata\/(?:.+\/)?typescript-[^/]+$/.test(path)
)
assert.ok(recordings.length > 0 && recorded.size > 0, 'The TypeScript recordings were not found.')
const found = new Set<string>()
const changed: string[] = []
for (const path of recordings) {
  const recording = `${posix.basename(path)} ${hash(await readFile(path))}`
  if (recorded.has(recording)) found.add(recording)
  else changed.push(`${path}: changed, or not recorded`)
}
for (const [recording, path] of recorded) if (!found.has(recording)) changed.push(`${path}: missing`)
refuse(
  changed,
  'A recording of the deleted TypeScript server differs from the recorded one',
  'Restore it (git checkout main -- <path>) and make the server reproduce it; no TypeScript server is left to ' +
    'record it again, so name other test data without the typescript- prefix. When a contract change alters a ' +
    'recorded outcome, record it in the ADR first and change the expectation in the test, never the ' +
    `recording. ${RECORDINGS} lists their digests; do not edit it to pass this check.`
)
if (failures.length) {
  process.stderr.write(failures.join('\n\n') + '\n')
  process.exit(1)
}
process.stdout.write(
  `Quality checks passed: ${indexed.length} indexed decisions; ${count} package source files; package and ` +
    `fixture boundaries; file names; ${sources.size} sources; ${crates.size} crates; ${recorded.size} TypeScript recordings.\n`
)
