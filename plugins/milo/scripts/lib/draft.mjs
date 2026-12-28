// The Product Milo loop's definition draft (MILO.md): language tools from tool version files, the dependency hook
// from the lockfile, check candidates from manifests, and ticket selection from the connected tracker's real
// states and labels, each naming its evidence, and every candidate left out says why. Like Symphony's
// WORKFLOW.md, every other key the loop takes is written at Milo's default, so the file shows what applies and an
// administrator edits it. The body stays empty: an empty body keeps the instructions the project already works
// under, so merging the draft changes no instruction its baseline was adopted with. Milo's baseline, not this draft, decides
// which checks pass.
import { sha256 } from './io.mjs'

export const FACTORY_PATH = 'MILO.md'
export const TICKET_REVIEW_LABEL = 'milo-ticket-reviewed'
/**
 * What Milo's execution image has for a repository's commands, so a hook needing only these needs no declared tool.
 * The image's Bun is Milo's own and changes with Milo, so a repository that uses Bun declares its version.
 */
export const IMAGE_TOOLS = new Set(['node', 'npm', 'pnpm', 'git', 'bash'])
const TOOLS_MAX = 10
const CHECKS_MAX = 30
const STATES_MAX = 50
const TOOL_NAME = /^[a-z0-9][a-z0-9.-]{0,63}$/
const VERSION = /^[A-Za-z0-9][A-Za-z0-9.+-]*$/
const ALIASES = { nodejs: 'node', golang: 'go' }
/** Text Milo refuses in a definition because it looks like a credential. */
export const SECRET_SHAPE = /(?:sk-|ghp_|glpat-|BEGIN.*PRIVATE KEY)/i

/** Milo's defaults for the keys no repository evidence decides; a test holds them equal to Milo's own. */
export const DEFAULTS = {
  limits: { rounds: 20, activeMinutes: 240, tokens: 40000000 },
  polling: { interval_ms: 60000 },
  agent: { max_turns: 20, max_retry_backoff_ms: 300000 },
  codex: { stall_timeout_ms: 300000, turn_timeout_ms: 3600000, read_timeout_ms: 5000 },
  hooks: { timeout_ms: 60000 },
  landing: { enabled: true, ciRetries: 1 },
  tracker: { writeBack: true },
  metrics: { goal: 'completion_rate', tension: 'cost', window_days: 7 },
}
/**
 * The hook time limit of a draft that installs dependencies: the range's maximum, since the 60-second default
 * is short for a cold install through the proxy, and a failed hook makes the baseline exclude every check.
 */
export const INSTALL_HOOK_TIMEOUT_MS = 600000

/** An explicit version (digits, no moving alias), or null. */
export function explicitVersion(raw) {
  let value = String(raw ?? '').trim()
  if (/^v\d/.test(value)) value = value.slice(1)
  if (!value || value.length > 64 || !VERSION.test(value) || !/\d/.test(value)) return null
  return value
}

/** The lines of one TOML table, without comments. */
function tomlTable(text, name) {
  const lines = []
  let inside = false
  for (const raw of text.split('\n')) {
    const line = raw.replace(/\s+#.*$/, '').trim()
    if (/^\[/.test(line)) {
      inside = line === `[${name}]`
      continue
    }
    if (inside && line) lines.push(line)
  }
  return lines
}

/** A TOML value as a version string: a string, the first string of an array, or an inline table's version. */
function tomlVersion(raw) {
  const value = raw.trim()
  const quoted = /^["']([^"']*)["']/.exec(value)
  if (quoted) return quoted[1]
  if (value.startsWith('[')) return /["']([^"']*)["']/.exec(value)?.[1] ?? null
  if (value.startsWith('{')) return /\bversion\s*=\s*["']([^"']*)["']/.exec(value)?.[1] ?? null
  if (/^\d[\w.+-]*$/.test(value)) return value
  return null
}

const firstToken = (text) =>
  text
    .split('\n')
    .map((line) => line.replace(/#.*$/, '').trim())
    .find(Boolean)
    ?.split(/\s+/)[0] ?? null

/** One-line comment text. */
const comment = (text) =>
  Array.from(String(text), (character) => (character.charCodeAt(0) < 32 ? ' ' : character))
    .join('')
    .slice(0, 200)

const quote = (value) => JSON.stringify(value)

/**
 * The tools whose command alone decides a check's kind with high confidence, as a package script's whole body
 * starts with them.
 * @type {[string, RegExp][]}
 */
const SCRIPT_TOOLS = [
  ['type', /^(tsc|vue-tsc)(?:\s|$)/],
  ['lint', /^(eslint|oxlint|biome\s+lint)(?:\s|$)/],
  ['test', /^(vitest|jest|mocha|node\s+--test)(?:\s|$)/],
]

/**
 * The kind of a package script whose whole body runs one recognised tool, and that tool; nothing for any other
 * script, such as one that chains commands.
 * @param {string} body
 * @returns {{ kind?: string, tool?: string }}
 */
function scriptKind(body) {
  const command = body.trim()
  if (/&&|\|\||[;|]/.test(command)) return {}
  for (const [kind, pattern] of SCRIPT_TOOLS) {
    const match = pattern.exec(command)
    if (match) return { kind, tool: match[1] }
  }
  return {}
}

/**
 * The package manager a package.json names that Milo's image does not have for repositories, with its version. The
 * image's npm and pnpm serve the others.
 * @param {string | null} text
 * @returns {{ name: string, version: string } | null}
 */
function packageManager(text) {
  let named
  try {
    named = text && JSON.parse(text)?.packageManager
  } catch {
    return null
  }
  // A hash of the release may follow the version after a plus sign.
  const match = typeof named === 'string' ? /^(yarn|bun)@([^+]+)/.exec(named) : null
  return match && { name: match[1], version: match[2] }
}

/**
 * The explicit tool versions a nested lockfile's own directory names: the yarn or Bun of its package.json for their
 * lockfiles, the Go of its go.mod for go.sum, the Python of its .python-version for uv.lock and poetry.lock. Only named in the left-out reason, never drafted,
 * since whether the checks need that directory is the project's.
 * @returns {Promise<{ name: string, version: string, evidence: string }[]>}
 */
async function nestedTools(tree, dir, file) {
  const found = []
  if (['yarn.lock', 'bun.lock'].includes(file)) {
    const manager = packageManager(await tree.read(`${dir}/package.json`))
    const version = manager && explicitVersion(manager.version)
    if (version && file === `${manager.name}.lock`)
      found.push({ name: manager.name, version, evidence: `${dir}/package.json packageManager` })
  }
  if (file === 'go.sum') {
    const goMod = await tree.read(`${dir}/go.mod`)
    const toolchain = goMod && /^toolchain\s+go(\S+)/m.exec(goMod)?.[1]
    const directive = goMod && /^go\s+(\S+)/m.exec(goMod)?.[1]
    const version = explicitVersion(toolchain || directive)
    if (version)
      found.push({ name: 'go', version, evidence: `${dir}/go.mod ${toolchain ? 'toolchain' : 'go'}` })
  }
  if (file === 'uv.lock' || file === 'poetry.lock') {
    const pinned = await tree.read(`${dir}/.python-version`)
    const version = pinned && explicitVersion(firstToken(pinned))
    if (version) found.push({ name: 'python', version, evidence: `${dir}/.python-version` })
  }
  return found
}

/**
 * The draft for one commit of the repository.
 * @param {{ has(path: string): boolean, read(path: string): Promise<string | null>, executable(path: string): boolean, paths?: string[] }} tree
 * @param {{ provider: string, scope: string, states: { name: string, type: string }[], labels: string[] } | null} tracker
 * @param {{ label?: string }} [options]
 */
export async function buildDraft(tree, tracker, options = {}) {
  /** @type {{ kind: string, name: string, evidence: string, reason: string }[]} */
  const leftOut = []
  const leave = (kind, name, evidence, reason) => leftOut.push({ kind, name, evidence, reason })
  /** @type {{ key: string, value: unknown, evidence: string, harness?: string | null }[]} */
  const items = []

  // Language tools: the first file to name a tool decides its version.
  /** @type {Map<string, { version: string, evidence: string }>} */
  const tools = new Map()
  const offer = (rawName, rawVersion, evidence) => {
    const name = ALIASES[rawName] ?? rawName
    if (!TOOL_NAME.test(name))
      return leave(
        'tool',
        rawName,
        evidence,
        'not a mise registry name (a backend prefix, plugin source or path)'
      )
    const version = explicitVersion(rawVersion)
    if (!version)
      return leave(
        'tool',
        name,
        evidence,
        `"${comment(rawVersion ?? '')}" is not an explicit version (Milo declares only explicit versions)`
      )
    const first = tools.get(name)
    if (first) {
      if (first.version !== version)
        leave(
          'tool',
          name,
          evidence,
          `names ${version}; ${first.evidence} names ${first.version} and is read first`
        )
      return
    }
    if (tools.size >= TOOLS_MAX) return leave('tool', name, evidence, `Milo takes at most ${TOOLS_MAX} tools`)
    tools.set(name, { version, evidence })
  }
  for (const path of ['mise.toml', '.mise.toml', '.config/mise.toml']) {
    const text = await tree.read(path)
    if (!text) continue
    for (const line of tomlTable(text, 'tools')) {
      const match = /^("?)([^"=\s]+)\1\s*=\s*(.+)$/.exec(line)
      if (match) offer(match[2], tomlVersion(match[3]), `${path} [tools]`)
    }
  }
  const versions = await tree.read('.tool-versions')
  if (versions)
    for (const raw of versions.split('\n')) {
      const [name, version] = raw.replace(/#.*$/, '').trim().split(/\s+/)
      if (name && version) offer(name, version, '.tool-versions')
    }
  for (const [path, name] of [
    ['.nvmrc', 'node'],
    ['.node-version', 'node'],
    ['.python-version', 'python'],
    ['.java-version', 'java'],
    ['.ruby-version', 'ruby'],
    ['.go-version', 'go'],
    ['.terraform-version', 'terraform'],
    ['.bun-version', 'bun'],
  ]) {
    const text = await tree.read(path)
    if (text) offer(name, firstToken(text), path)
  }
  const goMod = await tree.read('go.mod')
  if (goMod) {
    const toolchain = /^toolchain\s+go(\S+)/m.exec(goMod)?.[1]
    const directive = /^go\s+(\S+)/m.exec(goMod)?.[1]
    if (toolchain ?? directive)
      offer('go', toolchain ?? directive, toolchain ? 'go.mod toolchain' : 'go.mod go')
  }
  const rustToml = await tree.read('rust-toolchain.toml')
  const rustLegacy = rustToml ? null : await tree.read('rust-toolchain')
  const rust = rustToml ?? rustLegacy
  if (rust) {
    const channel =
      tomlTable(rust, 'toolchain')
        .map((line) => /^channel\s*=\s*(.+)$/.exec(line)?.[1])
        .find(Boolean) ?? (rustLegacy ? firstToken(rustLegacy) : null)
    if (channel)
      offer('rust', tomlVersion(channel) ?? channel, rustToml ? 'rust-toolchain.toml' : 'rust-toolchain')
  }
  const packageText = await tree.read('package.json')
  let manifest = null
  try {
    manifest = packageText ? JSON.parse(packageText) : null
  } catch {
    leave('manifest', 'package.json', 'package.json', 'not valid JSON')
  }
  if (typeof manifest?.engines?.node === 'string') {
    const exact = /^v?\d+(\.\d+){0,2}$/.test(manifest.engines.node.trim())
    if (exact) offer('node', manifest.engines.node, 'package.json engines.node')
    else if (!tools.has('node'))
      leave(
        'tool',
        'node',
        'package.json engines.node',
        `"${comment(manifest.engines.node)}" is a range, not an explicit version`
      )
  }
  const manager = packageManager(packageText)
  if (manager) offer(manager.name, manager.version, 'package.json packageManager')
  const pom = await tree.read('pom.xml')
  const javaInPom =
    pom &&
    (/<maven\.compiler\.release>\s*(\d+)\s*</.exec(pom)?.[1] ??
      /<java\.version>\s*(\d+(?:\.\d+)*)\s*</.exec(pom)?.[1] ??
      /<maven\.compiler\.source>\s*(?:1\.)?(\d+)\s*</.exec(pom)?.[1])
  if (javaInPom) offer('java', javaInPom, 'pom.xml')
  const gradlePath = ['build.gradle.kts', 'build.gradle'].find((path) => tree.has(path)) ?? null
  const gradle = gradlePath ? await tree.read(gradlePath) : null
  const javaInGradle =
    gradle &&
    (/JavaLanguageVersion\.of\(\s*(\d+)\s*\)/.exec(gradle)?.[1] ??
      /sourceCompatibility\s*=\s*(?:JavaVersion\.VERSION_(?:1_)?(\d+)|['"](?:1\.)?(\d+)['"])/
        .exec(gradle)
        ?.slice(1)
        .find(Boolean))
  if (javaInGradle) offer('java', javaInGradle, gradlePath)
  for (const [name, { version, evidence }] of tools)
    items.push({ key: `tools.${name}`, value: version, evidence })

  const available = (needs) => needs.every((tool) => IMAGE_TOOLS.has(tool) || tools.has(tool))

  // The dependency hook: one install per ecosystem whose lockfile or build file is at the root.
  /** @type {{ command: string, evidence: string, needs: string[] }[]} */
  const parts = []
  /** @type {[string, string, string, string[]][]} */
  const lockfiles = [
    ['pnpm-lock.yaml', 'pnpm', 'pnpm install --frozen-lockfile', []],
    ['package-lock.json', 'npm', 'npm ci', []],
    ['npm-shrinkwrap.json', 'npm', 'npm ci', []],
    [
      'yarn.lock',
      'yarn',
      tree.has('.yarnrc.yml') ? 'yarn install --immutable' : 'yarn install --frozen-lockfile',
      ['yarn'],
    ],
    ['bun.lock', 'bun', 'bun install --frozen-lockfile', ['bun']],
    ['bun.lockb', 'bun', 'bun install --frozen-lockfile', ['bun']],
  ]
  const nodeLocks = lockfiles.filter(([path]) => tree.has(path))
  const nodeLock = nodeLocks[0] ?? null
  for (const [path, manager] of nodeLocks.slice(1))
    if (manager !== nodeLock?.[1])
      leave('hook', path, path, `${nodeLock?.[0]} already chooses the package manager`)
  if (nodeLock) parts.push({ command: nodeLock[2], evidence: nodeLock[0], needs: nodeLock[3] })
  else if (manifest)
    leave('hook', 'node dependencies', 'package.json', 'no lockfile, so no frozen install is drafted')
  const pythonLock = tree.has('uv.lock') ? 'uv' : tree.has('poetry.lock') ? 'poetry' : null
  if (pythonLock === 'uv') parts.push({ command: 'uv sync --frozen', evidence: 'uv.lock', needs: ['uv'] })
  if (pythonLock === 'poetry')
    parts.push({
      command: 'POETRY_VIRTUALENVS_IN_PROJECT=true poetry install --no-interaction',
      evidence: 'poetry.lock',
      needs: ['poetry'],
    })
  if (!pythonLock && tree.has('pyproject.toml'))
    leave(
      'hook',
      'python dependencies',
      'pyproject.toml',
      'no uv.lock or poetry.lock, so no locked install is drafted'
    )
  if (tree.has('go.mod'))
    parts.push({
      command: 'go mod download',
      evidence: tree.has('go.sum') ? 'go.sum' : 'go.mod',
      needs: ['go'],
    })
  if (tree.has('Cargo.toml')) {
    if (tree.has('Cargo.lock'))
      parts.push({ command: 'cargo fetch --locked', evidence: 'Cargo.lock', needs: ['rust'] })
    else leave('hook', 'rust dependencies', 'Cargo.toml', 'no Cargo.lock, so no locked fetch is drafted')
  }
  const wrapper = (path) => (tree.executable(path) ? `./${path}` : `sh ./${path}`)
  const mavenWrapper = tree.has('mvnw')
  const gradleWrapper = tree.has('gradlew')
  if (pom)
    parts.push({
      command: `${mavenWrapper ? wrapper('mvnw') : 'mvn'} -B -q dependency:go-offline`,
      evidence: mavenWrapper ? 'pom.xml, mvnw' : 'pom.xml',
      needs: mavenWrapper ? ['java'] : ['maven', 'java'],
    })
  if (gradlePath)
    parts.push({
      command: `${gradleWrapper ? wrapper('gradlew') : 'gradle'} --no-daemon testClasses`,
      evidence: gradleWrapper ? `${gradlePath}, gradlew` : gradlePath,
      needs: gradleWrapper ? ['java'] : ['gradle', 'java'],
    })
  // Lockfiles below the root (a workspace member installed on its own, a tool's own project) are not drafted:
  // which of them the checks need is the project's, and a fixture's lockfile would break the hook.
  const NESTED = {
    'pnpm-lock.yaml': (dir) => `pnpm --dir ${dir} install --frozen-lockfile`,
    'package-lock.json': (dir) => `npm ci --prefix ${dir}`,
    'npm-shrinkwrap.json': (dir) => `npm ci --prefix ${dir}`,
    'yarn.lock': (dir) => `yarn --cwd ${dir} install --frozen-lockfile`,
    'bun.lock': (dir) => `bun install --frozen-lockfile --cwd ${dir}`,
    'uv.lock': (dir) => `uv sync --frozen --directory ${dir}`,
    'poetry.lock': (dir) => `poetry -C ${dir} install --no-interaction`,
    'Cargo.lock': (dir) => `cargo fetch --locked --manifest-path ${dir}/Cargo.toml`,
    'go.sum': (dir) => `(cd ${dir} && go mod download)`,
  }
  const nested = (tree.paths ?? [])
    .filter((path) => path.includes('/') && !/(^|\/)node_modules\//.test(path))
    .map((path) => ({ path, file: path.slice(path.lastIndexOf('/') + 1) }))
    .filter(({ file }) => Object.hasOwn(NESTED, file))
    .sort((a, b) => a.path.split('/').length - b.path.split('/').length || a.path.localeCompare(b.path))
  for (const { path, file } of nested.slice(0, 10)) {
    const dir = path.slice(0, -file.length - 1)
    const named = await nestedTools(tree, dir, file)
    const declare = named.length
      ? `declare ${named.map(({ name, version, evidence }) => `tools.${name}: "${version}" (${evidence})`).join(' and ')} unless the root names them`
      : 'declare the tools it needs'
    leave(
      'hook',
      path,
      path,
      `a lockfile below the root, which the draft does not install; if the checks need it, add "${NESTED[file](dir)}" to hooks.after_create and ${declare}`
    )
  }
  if (nested.length > 10)
    leave(
      'hook',
      'more lockfiles',
      nested[10].path,
      `${nested.length - 10} more lockfiles below the root are not listed`
    )
  const hookParts = []
  for (const part of parts) {
    const lacking = part.needs.filter((tool) => !available([tool]))
    if (lacking.length)
      leave(
        'hook',
        part.command,
        part.evidence,
        `needs ${lacking.join(', ')}, which Milo's image lacks and no tool version file declares with an explicit version`
      )
    else hookParts.push(part)
  }
  const hook = hookParts.length
    ? {
        command: hookParts.map((part) => part.command).join(' && '),
        evidence: hookParts.map((part) => part.evidence).join(', '),
      }
    : null
  const INSTALL_TIMEOUT_EVIDENCE =
    'the dependency install hook: a cold install can exceed the 60-second default'
  if (hook) {
    items.push({ key: 'hooks.after_create', value: hook.command, evidence: hook.evidence })
    items.push({
      key: 'hooks.timeout_ms',
      value: INSTALL_HOOK_TIMEOUT_MS,
      evidence: INSTALL_TIMEOUT_EVIDENCE,
    })
  }

  // Check candidates from manifests. A candidate whose command runs one tool Milo recognises with high
  // confidence declares that tool's kind (`tool` names it); any other declares none, which Milo reads as other.
  /** @type {{ name: string, command: string[], evidence: string, kind?: string, tool?: string }[]} */
  const candidates = []
  const scripts = manifest?.scripts && typeof manifest.scripts === 'object' ? manifest.scripts : {}
  const runner = nodeLock?.[1] ?? 'npm'
  const scriptCommand = (name) =>
    runner === 'yarn'
      ? ['yarn', name]
      : runner === 'bun'
        ? ['bun', 'run', name]
        : name === 'test'
          ? [runner, 'test']
          : [runner, 'run', name]
  const CHECK_SCRIPT =
    /^(test|lint|typecheck|type-check|types|check|verify|build|e2e|format|fmt)(?::[\w:.-]+)?$/
  const scriptNames = Object.keys(scripts).filter(
    (name) => CHECK_SCRIPT.test(name) && typeof scripts[name] === 'string'
  )
  for (const name of scriptNames) {
    const body = scripts[name]
    const evidence = `package.json scripts.${name}`
    const base = name.split(':')[0]
    if (/(^|:)(watch|dev|serve|start)(:|$)/.test(name) || /--watch\b/.test(body)) {
      leave('check', name, evidence, 'runs until stopped (watch or server mode), so it is no check')
      continue
    }
    const writes = /(^|:)fix$/.test(name) || /--write\b|--fix\b|(?:^|\s)-w(?:\s|$)/.test(body)
    const formatWithoutCheck =
      ['format', 'fmt'].includes(base) &&
      // A formatter's check mode, or a script that says it checks (`format-check.mjs`, `format:check`).
      !/--check\b|--list-different\b|(?:^|\s)-[lc](?:\s|$)|--verify\b|\bcheck\b/.test(body)
    if (writes || formatWithoutCheck) {
      leave('check', name, evidence, 'changes files instead of checking them')
      continue
    }
    if (/\b(docker|docker-compose|podman)\b|\bcompose\s+(up|run)\b/.test(body)) {
      leave('check', name, evidence, "needs Docker, which Milo's isolation does not provide")
      continue
    }
    const calls = body.split(/&&|;/).map((part) => part.trim())
    const composite = calls.every((part) => {
      const called = /^(?:pnpm|npm|yarn|bun)(?:\s+run)?\s+([\w:.-]+)$/.exec(part)?.[1]
      return called && called !== name && scriptNames.includes(called)
    })
    if (composite) {
      leave('check', name, evidence, 'only runs other package scripts, which are check candidates themselves')
      continue
    }
    candidates.push({ name, command: scriptCommand(name), evidence, ...scriptKind(body) })
  }
  const makefile = (await tree.read('Makefile')) ?? (await tree.read('makefile'))
  if (makefile) {
    const targets = new Set(
      [...makefile.matchAll(/^([A-Za-z0-9_.-]+)\s*:(?!=)/gm)]
        .map((match) => match[1])
        .filter((target) => !target.startsWith('.'))
    )
    for (const target of ['test', 'lint', 'check', 'typecheck', 'verify'])
      if (targets.has(target))
        candidates.push({
          name: `make-${target}`,
          command: ['make', target],
          evidence: `Makefile target ${target}`,
        })
  }
  const pyproject = (await tree.read('pyproject.toml')) ?? ''
  const setupCfg = (await tree.read('setup.cfg')) ?? ''
  const tox = (await tree.read('tox.ini')) ?? ''
  const python =
    pythonLock === 'uv'
      ? ['uv', 'run', '--frozen']
      : pythonLock === 'poetry'
        ? ['poetry', 'run']
        : ['python', '-m']
  const pytest =
    (/^\[tool\.pytest\.ini_options\]/m.test(pyproject) && 'pyproject.toml [tool.pytest.ini_options]') ||
    (tree.has('pytest.ini') && 'pytest.ini') ||
    (/^\[tool:pytest\]/m.test(setupCfg) && 'setup.cfg [tool:pytest]') ||
    (/^\[pytest\]/m.test(tox) && 'tox.ini [pytest]') ||
    ((/["']pytest[\s<>=!~[,"']/.test(pyproject) || /^\s*pytest\s*=/m.test(pyproject)) &&
      'pyproject.toml dependency pytest')
  /**
   * A check candidate whose command runs one tool Milo recognises, which decides its kind.
   * @param {string} name
   * @param {string[]} command
   * @param {string} evidence
   * @param {string} kind
   * @param {string} tool
   */
  const tooled = (name, command, evidence, kind, tool) => ({ name, command, evidence, kind, tool })
  if (pytest) candidates.push(tooled('pytest', [...python, 'pytest'], pytest, 'test', 'pytest'))
  const ruff =
    (/^\[tool\.ruff/m.test(pyproject) && 'pyproject.toml [tool.ruff]') ||
    (tree.has('ruff.toml') && 'ruff.toml') ||
    (tree.has('.ruff.toml') && '.ruff.toml')
  if (ruff) candidates.push(tooled('ruff', [...python, 'ruff', 'check', '.'], ruff, 'lint', 'ruff check'))
  const mypy =
    (/^\[tool\.mypy\]/m.test(pyproject) && 'pyproject.toml [tool.mypy]') ||
    (tree.has('mypy.ini') && 'mypy.ini') ||
    (/^\[mypy\]/m.test(setupCfg) && 'setup.cfg [mypy]')
  if (mypy) candidates.push(tooled('mypy', [...python, 'mypy', '.'], mypy, 'type', 'mypy'))
  if (goMod) {
    candidates.push(tooled('go-test', ['go', 'test', './...'], 'go.mod', 'test', 'go test'))
    candidates.push(tooled('go-vet', ['go', 'vet', './...'], 'go.mod', 'lint', 'go vet'))
  }
  if (tree.has('Cargo.toml'))
    candidates.push(tooled('cargo-test', ['cargo', 'test', '--offline'], 'Cargo.toml', 'test', 'cargo test'))
  if (pom)
    candidates.push(
      tooled(
        'maven-test',
        mavenWrapper ? [...wrapper('mvnw').split(' '), '-B', '-o', 'test'] : ['mvn', '-B', '-o', 'test'],
        mavenWrapper ? 'pom.xml, mvnw' : 'pom.xml',
        'test',
        'maven test'
      )
    )
  if (gradlePath)
    candidates.push(
      tooled(
        'gradle-test',
        gradleWrapper
          ? [...wrapper('gradlew').split(' '), '--no-daemon', '--offline', 'test']
          : ['gradle', '--no-daemon', '--offline', 'test'],
        gradleWrapper ? `${gradlePath}, gradlew` : gradlePath,
        'test',
        'gradle test'
      )
    )
  const harnessTexts = []
  for (const path of ['AGENTS.md', 'docs/development.md']) {
    const text = await tree.read(path)
    if (text) harnessTexts.push([path, text])
  }
  const mentioned = (command) => {
    const forms = [command.join(' ')]
    if (command[1] === 'run') forms.push([command[0], ...command.slice(2)].join(' '))
    return harnessTexts.find(([, text]) => forms.some((form) => text.includes(form)))?.[0] ?? null
  }
  /** @type {{ name: string, command: string[], evidence: string, kind?: string, tool?: string }[]} */
  const checks = []
  for (const candidate of candidates) {
    if (SECRET_SHAPE.test(candidate.name + ' ' + candidate.command.join(' '))) {
      leave(
        'check',
        candidate.name,
        candidate.evidence,
        'Milo refuses definition text shaped like a credential'
      )
      continue
    }
    if (checks.some((check) => check.name === candidate.name)) {
      leave('check', candidate.name, candidate.evidence, 'a check of the same name is already drafted')
      continue
    }
    if (checks.length >= CHECKS_MAX) {
      leave('check', candidate.name, candidate.evidence, `Milo takes at most ${CHECKS_MAX} checks`)
      continue
    }
    checks.push(candidate)
    items.push({
      key: `checks.${candidate.name}`,
      value: candidate.command,
      evidence: candidate.evidence,
      harness: mentioned(candidate.command),
    })
  }

  // Ticket selection from the tracker's own states and labels.
  /** @type {{ active: string[], terminal: string[], labels: string[], evidence: { active: string, terminal: string, labels: string } } | null} */
  let selection = null
  /** @type {string[]} */
  const trackerGaps = []
  if (tracker) {
    const byType = (types) => tracker.states.filter((state) => types.includes(state.type))
    const groups =
      tracker.provider === 'linear'
        ? { active: byType(['unstarted', 'started']), terminal: byType(['completed', 'canceled']) }
        : tracker.provider === 'jira'
          ? { active: byType(['new', 'indeterminate']), terminal: byType(['done']) }
          : { active: byType(['open']), terminal: byType(['closed']) }
    for (const state of tracker.states)
      if (!groups.active.includes(state) && !groups.terminal.includes(state))
        leave(
          'state',
          state.name,
          `${tracker.provider} ${tracker.scope} state (${state.type})`,
          'neither a working nor an ending state type'
        )
    const names = (states) => [...new Set(states.map((state) => state.name))].slice(0, STATES_MAX)
    const describe = (states) => states.map((state) => `${state.name}(${state.type})`).join(', ')
    const wanted = options.label?.trim() || 'milo'
    const found = tracker.labels.find((label) => label.trim().toLowerCase() === wanted.toLowerCase())
    let labels = []
    if (wanted.toLowerCase() === TICKET_REVIEW_LABEL) {
      leave(
        'label',
        wanted,
        `${tracker.provider} ${tracker.scope}`,
        `${TICKET_REVIEW_LABEL} is Milo's ticket review label and cannot be required`
      )
      trackerGaps.push('label')
    } else if (found) labels = [found]
    else {
      leave(
        'label',
        wanted,
        `${tracker.provider} ${tracker.scope}`,
        'no such label in the tracker; the draft names only labels the tracker has'
      )
      trackerGaps.push('label')
    }
    selection = {
      active: names(groups.active),
      terminal: names(groups.terminal),
      labels,
      evidence: {
        active: `${tracker.provider} ${tracker.scope} 상태 ${describe(groups.active)}`,
        terminal: `${tracker.provider} ${tracker.scope} 상태 ${describe(groups.terminal)}`,
        labels: `${tracker.provider} ${tracker.scope} 라벨 ${labels.join(', ')}`,
      },
    }
    if (selection.active.length)
      items.push({
        key: 'tracker.active_states',
        value: selection.active,
        evidence: selection.evidence.active,
      })
    if (selection.terminal.length)
      items.push({
        key: 'tracker.terminal_states',
        value: selection.terminal,
        evidence: selection.evidence.terminal,
      })
    if (labels.length)
      items.push({ key: 'tracker.required_labels', value: labels, evidence: selection.evidence.labels })
  }

  const lines = [
    '---',
    '# Milo 설치 스킬이 저장소 근거로 만든 팩토리 정의 초안입니다. 줄 끝 주석이 각 항목의 근거입니다.',
  ]
  if (tools.size) {
    lines.push('tools:')
    for (const [name, { version, evidence }] of tools)
      lines.push(`  ${name}: ${quote(version)} # 근거: ${comment(evidence)}`)
  }
  lines.push('hooks:')
  if (hook) lines.push(`  after_create: ${quote(hook.command)} # 근거: ${comment(hook.evidence)}`)
  lines.push(
    hook
      ? `  timeout_ms: ${INSTALL_HOOK_TIMEOUT_MS} # 근거: 의존성 설치 훅(빈 작업 공간의 설치는 기본 60초를 넘길 수 있어 범위의 최댓값)`
      : `  timeout_ms: ${DEFAULTS.hooks.timeout_ms} # 기본값`
  )
  if (checks.length) {
    lines.push('checks:')
    for (const check of checks) {
      lines.push(
        `  - name: ${quote(check.name)} # 근거: ${comment(check.evidence)}`,
        `    command: [${check.command.map(quote).join(', ')}]`
      )
      if (check.kind && check.tool)
        lines.push(`    kind: ${check.kind} # 근거: 명령이 실행하는 도구 ${comment(check.tool)}`)
    }
  }
  lines.push('tracker:', `  writeBack: ${DEFAULTS.tracker.writeBack} # 기본값`)
  if (selection && (selection.active.length || selection.terminal.length || selection.labels.length)) {
    if (selection.active.length)
      lines.push(
        `  active_states: [${selection.active.map(quote).join(', ')}] # 근거: ${comment(selection.evidence.active)}`
      )
    if (selection.terminal.length)
      lines.push(
        `  terminal_states: [${selection.terminal.map(quote).join(', ')}] # 근거: ${comment(selection.evidence.terminal)}`
      )
    if (selection.labels.length)
      lines.push(
        `  required_labels: [${selection.labels.map(quote).join(', ')}] # 근거: ${comment(selection.evidence.labels)}`
      )
  }
  // Every other key at Milo's default, as Symphony's WORKFLOW.md shows its own.
  lines.push(
    '# 아래는 Milo의 기본값입니다. 관리자가 고친 정의를 활성화하면 그 값이 적용됩니다.',
    'limits:',
    `  rounds: ${DEFAULTS.limits.rounds}`,
    `  activeMinutes: ${DEFAULTS.limits.activeMinutes}`,
    `  tokens: ${DEFAULTS.limits.tokens}`,
    'polling:',
    `  interval_ms: ${DEFAULTS.polling.interval_ms}`,
    'landing:',
    `  enabled: ${DEFAULTS.landing.enabled}`,
    `  ciRetries: ${DEFAULTS.landing.ciRetries}`,
    '# agent.max_concurrent_agents를 생략하면 설치의 동시 실행 상한을 씁니다.',
    'agent:',
    `  max_turns: ${DEFAULTS.agent.max_turns}`,
    `  max_retry_backoff_ms: ${DEFAULTS.agent.max_retry_backoff_ms}`,
    'codex:',
    `  stall_timeout_ms: ${DEFAULTS.codex.stall_timeout_ms}`,
    `  turn_timeout_ms: ${DEFAULTS.codex.turn_timeout_ms}`,
    `  read_timeout_ms: ${DEFAULTS.codex.read_timeout_ms}`,
    '# 기본 긴장 지표: 작업 완료율(끝난 요청 가운데 병합된 비율) ↔ 비용(완료한 요청당 토큰·활성 시간)',
    'metrics:',
    `  goal: ${DEFAULTS.metrics.goal}`,
    `  tension: ${DEFAULTS.metrics.tension}`,
    `  window_days: ${DEFAULTS.metrics.window_days}`,
    '# 아래 본문은 작업 프롬프트 템플릿({{ issue.title }} 같은 티켓 변수와 {{ attempt }})입니다.',
    '# 비워 두면 프로젝트가 지금 쓰는 지침을 그대로 씁니다.',
    '---',
    ''
  )
  const text = lines.join('\n')
  return { text, digest: sha256(text), items, leftOut, trackerGaps, checks: checks.length }
}
