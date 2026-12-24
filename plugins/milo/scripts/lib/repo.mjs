// The target repository as its git remote names it: the provider (GitHub or CodeCommit), the repository and
// the default branch's head commit, and that commit's files. Evidence is read from the default branch, the
// commit Milo's baseline verifies, never from the operator's working tree.
import { remoteEmpty } from './first-commit.mjs'
import { SetupError, sha256 } from './io.mjs'

const GITHUB =
  /^(?:https:\/\/(?:[^@/]+@)?|ssh:\/\/git@|git@)github\.com[/:]([\w.-]+)\/([\w.-]+?)(?:\.git)?\/?$/
const CODECOMMIT_URL =
  /^(?:https|ssh):\/\/(?:[^@/]+@)?git-codecommit(?:-fips)?\.([a-z]{2}(?:-[a-z]+)+-\d)\.amazonaws\.com(?:\.cn)?\/v1\/repos\/([\w.-]+?)\/?$/
const CODECOMMIT_GRC = /^codecommit:(?::([a-z]{2}(?:-[a-z]+)+-\d))?\/\/(?:[^@/]+@)?([\w.-]+)$/

/** A remote URL without any credential it may carry. */
export const redactUrl = (url) => url.replace(/^(https?:\/\/)[^@/]+@/, '$1')

/**
 * The provider a remote URL names, or null. A git-remote-codecommit URL without a region (`codecommit://name`)
 * uses `fallbackRegion`.
 * @param {string} url
 * @param {string | null} [fallbackRegion]
 */
export function parseRemote(url, fallbackRegion = null) {
  const github = GITHUB.exec(url)
  if (github)
    return { provider: 'github', repository: `${github[1]}/${github[2]}`, owner: github[1], name: github[2] }
  const codecommit = CODECOMMIT_URL.exec(url)
  if (codecommit)
    return { provider: 'codecommit', repository: codecommit[2], name: codecommit[2], region: codecommit[1] }
  const grc = CODECOMMIT_GRC.exec(url)
  if (grc && (grc[1] || fallbackRegion))
    return { provider: 'codecommit', repository: grc[2], name: grc[2], region: grc[1] ?? fallbackRegion }
  return null
}

/**
 * The remote to connect when the operator named none: `origin` when the clone has it, otherwise the one remote
 * that names a GitHub or CodeCommit repository. A clone that mirrors one repository to several providers has
 * more than one, and which of them is the repository of record is the operator's answer, never a guess.
 * @param {import('./run.mjs').Run} run
 * @param {string | null} fallbackRegion
 */
async function chosenRemote(run, fallbackRegion) {
  const listed = await run.git(run.options.repo, ['remote'], {
    category: 'repository_unreadable',
    message: 'the remotes of the repository could not be read',
  })
  const names = listed
    .split('\n')
    .map((name) => name.trim())
    .filter(Boolean)
  if (names.includes('origin')) return 'origin'
  const supported = []
  for (const name of names) {
    const url = await run.git(run.options.repo, ['config', '--get', `remote.${name}.url`], {
      allowFailure: true,
    })
    const source = url ? parseRemote(url.trim(), fallbackRegion) : null
    if (source) supported.push({ name, provider: source.provider, repository: source.repository })
  }
  if (supported.length === 1) return supported[0].name
  if (!supported.length)
    throw new SetupError(
      names.length ? 'unsupported_repository' : 'repository_unreadable',
      names.length
        ? 'no remote names a GitHub or AWS CodeCommit repository'
        : 'the repository has no remote; add the GitHub or CodeCommit repository as a remote'
    )
  throw new SetupError(
    'remote_ambiguous',
    `the clone has no origin and ${supported.length} repository remotes (${supported
      .map((item) => `${item.name}: ${item.provider} ${item.repository}`)
      .join(', ')}); pass --remote with the one whose pull requests and CI Milo should use`,
    { remotes: supported }
  )
}

/**
 * The target repository as the remote URL names it, without contacting the remote: provider, repository,
 * the redacted URL and the key of its setup sessions.
 * @param {import('./run.mjs').Run} run
 * @param {{ fallbackRegion?: string | null }} [options]
 */
export async function remoteSource(run, { fallbackRegion = null } = {}) {
  const { repo } = run.options
  const remote = run.options.remote ?? (await chosenRemote(run, fallbackRegion))
  const raw = await run.git(repo, ['config', '--get', `remote.${remote}.url`], {
    category: 'repository_unreadable',
    message: `the repository has no remote named ${remote}`,
  })
  const url = raw.trim()
  const source = parseRemote(url, fallbackRegion)
  if (!source)
    throw new SetupError(
      'unsupported_repository',
      'the remote is neither a GitHub repository nor an AWS CodeCommit repository'
    )
  const redacted = redactUrl(url)
  return { ...source, remote, url: redacted, key: sha256(redacted).slice(0, 16) }
}

/**
 * The target repository: provider, repository, default branch and its head commit, which is fetched when this
 * clone does not have it yet (objects only; no local branch or working tree changes). A remote without any
 * ref has no commit yet: that is `repository_empty`, which only the first-commit step answers.
 * @param {import('./run.mjs').Run} run
 * @param {{ fallbackRegion?: string | null }} [options]
 */
export async function repositoryFacts(run, { fallbackRegion = null } = {}) {
  const source = await remoteSource(run, { fallbackRegion })
  const { repo } = run.options
  const remote = source.remote
  const listed = await run.git(repo, ['ls-remote', '--symref', remote, 'HEAD'], {
    category: 'repository_unreadable',
    message: `the default branch of ${remote} could not be read; check the git credentials for this remote`,
  })
  const branch = /^ref: refs\/heads\/(\S+)\s+HEAD$/m.exec(listed)?.[1]
  const sha = /^([0-9a-f]{40})\s+HEAD$/m.exec(listed)?.[1]
  if (!branch || !sha) {
    if (await remoteEmpty(run, remote))
      throw new SetupError(
        'repository_empty',
        'the repository has no commit yet; plan first-commit to give its base branch a README-only first commit'
      )
    throw new SetupError('repository_unreadable', 'the remote names no default branch')
  }
  const present = await run.git(repo, ['cat-file', '-e', `${sha}^{commit}`], { allowFailure: true })
  if (present === null) {
    await run.git(
      repo,
      ['fetch', '--no-tags', '--no-write-fetch-head', '--quiet', remote, `refs/heads/${branch}`],
      {
        category: 'repository_unreadable',
        message: `the default branch ${branch} could not be fetched`,
      }
    )
    await run.git(repo, ['cat-file', '-e', `${sha}^{commit}`], {
      category: 'repository_unreadable',
      message: `the head of ${branch} is not available locally`,
    })
  }
  return { ...source, branch, sha }
}

/**
 * The files of one commit, for reading evidence.
 * @param {import('./run.mjs').Run} run
 * @param {string} sha
 */
export async function commitTree(run, sha) {
  const listing = await run.git(run.options.repo, ['ls-tree', '-r', '-z', sha])
  /** @type {Map<string, { mode: string }>} */
  const entries = new Map()
  for (const entry of listing.split('\0')) {
    const match = /^(\d+) blob [0-9a-f]+\t(.+)$/s.exec(entry)
    if (match) entries.set(match[2], { mode: match[1] })
  }
  /** @type {Map<string, string | null>} */
  const cache = new Map()
  return {
    sha,
    paths: [...entries.keys()],
    has: (path) => entries.has(path),
    executable: (path) => entries.get(path)?.mode === '100755',
    /** A file's text, or null when it is missing or larger than 1 MiB. */
    async read(path) {
      if (!entries.has(path)) return null
      if (cache.has(path)) return cache.get(path) ?? null
      const text = await run.git(run.options.repo, ['cat-file', 'blob', `${sha}:${path}`], {
        allowFailure: true,
      })
      const value = text !== null && text.length <= 1024 * 1024 ? text : null
      cache.set(path, value)
      return value
    },
  }
}
