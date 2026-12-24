// The first commit of an empty repository. Milo's baseline reads the default branch, which a repository without
// any commit does not have yet. Only then, and only after the operator confirms, the skill makes one commit on
// the base branch that holds nothing but README.md; it never writes the base branch of a repository that has a
// commit, and the factory definition still arrives only through Milo's reviewed initialization PR.
import { GITHUB_API } from './installation.mjs'
import { SetupError, withSecretFile } from './io.mjs'

export const FIRST_COMMIT_PATH = 'README.md'
export const DEFAULT_BASE_BRANCH = 'main'
const MESSAGE = 'Add README'

/** The README of the first commit: the repository's name as its title. */
export const firstReadme = (name) => `# ${name}\n`

/** A branch name git and both providers accept, so the plan names exactly the branch the apply creates. */
const BRANCH = /^(?!-)(?!.*\.\.)(?!.*\/\/)(?!.*@\{)(?!.*\.lock(?:\/|$))[A-Za-z0-9._/-]{1,100}(?<![./])$/

/**
 * Whether the remote has no ref at all: no branch and no tag, so no commit to keep.
 * @param {import('./run.mjs').Run} run
 * @param {string} remote
 */
export async function remoteEmpty(run, remote) {
  const listed = await run.git(run.options.repo, ['ls-remote', remote], {
    category: 'repository_unreadable',
    message: `the refs of ${remote} could not be read; check the git credentials for this remote`,
  })
  return listed.trim() === ''
}

/**
 * The `first-commit` subcommand: plan, and after confirmation create, the README-only first commit of an empty
 * repository on its base branch (`--branch`, default main). A repository with any ref is blocked and unchanged.
 * @param {import('./run.mjs').Run} run
 * @param {{ provider: string, repository: string, name: string, owner?: string, region?: string, remote: string }} source
 */
export async function firstCommitStep(run, source) {
  const branch = run.options.branch ?? DEFAULT_BASE_BRANCH
  if (!BRANCH.test(branch)) throw new SetupError('invalid_input', '--branch is not a valid branch name')
  const empty = await remoteEmpty(run, source.remote)
  const token =
    source.provider === 'github' && run.options.sourceTokenEnv
      ? run.io.env[run.options.sourceTokenEnv]
      : undefined
  const blocked = !empty
    ? {
        category: 'repository_not_empty',
        message:
          'the repository already has commits; the skill writes nothing to its base branch, run preflight instead',
      }
    : source.provider === 'github' && !token
      ? {
          category: 'source_token_missing',
          message:
            'the first commit of a GitHub repository needs --source-token-env naming the variable that holds a GitHub token',
        }
      : null
  run.result.empty = empty
  run.result.branch = branch
  const changes = empty
    ? [
        {
          action: 'create',
          target: `${source.repository} branch ${branch}`,
          detail: `the first commit of the empty repository, holding only ${FIRST_COMMIT_PATH}`,
        },
      ]
    : []
  if (!run.confirm(changes, blocked)) return
  const content = firstReadme(source.name)
  if (source.provider === 'codecommit')
    await withSecretFile(run.io, content, (path) =>
      run.aws(
        'codecommit',
        'put-file',
        [
          '--repository-name',
          source.name,
          '--branch-name',
          branch,
          '--file-path',
          FIRST_COMMIT_PATH,
          '--file-content',
          `fileb://${path}`,
          '--commit-message',
          MESSAGE,
        ],
        { region: source.region }
      )
    )
  else await githubFirstCommit(run, source, branch, content, /** @type {string} */ (token))
  run.change('create', `${source.repository} branch ${branch}`, `first commit with ${FIRST_COMMIT_PATH} only`)
  run.remain(
    'after_first_commit',
    `The repository now has its first commit on ${branch}. Run preflight again and continue the setup from there.`
  )
}

/** GitHub creates the branch of an empty repository with the first file it is given. */
async function githubFirstCommit(run, source, branch, content, token) {
  let response
  try {
    response = await run.io.fetch(`${GITHUB_API}/repos/${source.repository}/contents/${FIRST_COMMIT_PATH}`, {
      method: 'PUT',
      headers: {
        accept: 'application/vnd.github+json',
        authorization: `Bearer ${token}`,
        'content-type': 'application/json',
        'x-github-api-version': '2022-11-28',
      },
      body: JSON.stringify({ message: MESSAGE, content: Buffer.from(content).toString('base64'), branch }),
    })
  } catch {
    throw new SetupError(
      'github_unreachable',
      'GitHub could not be reached, so whether the first commit exists is unknown; run preflight to see'
    )
  }
  if (!response.ok)
    throw new SetupError('github_call_failed', `GitHub refused the first commit (HTTP ${response.status})`, {
      status: response.status,
    })
}
