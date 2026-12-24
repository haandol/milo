// What the skill needs to know before it plans anything, read without changing anything: the operator's tools,
// AWS identity and region, the repository's provider and default branch, whether MILO.md and a buildspec are
// there, the checks recent GitHub pull requests ran, and the installation in the region.
import { githubReader, recentCheckNames } from './github.mjs'
import { BUILDSPECS } from './pr-ci.mjs'

const version = (text) => /(\d+)\.(\d+)\.(\d+)/.exec(text)?.slice(1, 4).map(Number) ?? null

/** The operator's CLIs and whether each meets what the setup needs. */
export async function toolVersions(run) {
  const read = async (program, args) => {
    const result = await run.io.exec(program, args, { env: run.io.env, timeout: 30_000 })
    return result.code === 0 ? (result.stdout + result.stderr).trim() : null
  }
  const node = await read('node', ['--version'])
  const git = await read('git', ['--version'])
  const aws = await read('aws', ['--version'])
  const pnpm = await read('pnpm', ['--version'])
  const gh = await read('gh', ['--version'])
  const nodeVersion = node ? version(node) : null
  const pnpmVersion = pnpm ? version(pnpm) : null
  return {
    node: { version: node, ok: Boolean(nodeVersion && nodeVersion[0] === 26 && nodeVersion[1] >= 14) },
    git: { version: git?.split('\n')[0] ?? null, ok: Boolean(git) },
    aws: { version: aws?.split(/\s/)[0] ?? null, ok: Boolean(aws && /aws-cli\/2\./.test(aws)) },
    pnpm: { version: pnpm, ok: Boolean(pnpmVersion && pnpmVersion[0] === 11) },
    gh: { version: gh?.split('\n')[0] ?? null, ok: Boolean(gh), optional: true },
  }
}

/**
 * The `preflight` subcommand.
 * @param {import('./run.mjs').Run} run
 * @param {{ tools: any, identity: any, region: string, facts: any, tree: any, installation: any }} context
 */
export async function preflightStep(run, { tools, identity, region, facts, tree, installation }) {
  run.result.tools = tools
  run.result.identity = { account: identity.account, arn: identity.arn }
  run.result.region = region
  run.result.repository = {
    provider: facts.provider,
    repository: facts.repository,
    ...(facts.region ? { region: facts.region } : {}),
    remote: facts.url,
    branch: facts.branch,
    head: facts.sha,
  }
  run.result.miloMd = tree.has('MILO.md')
  run.result.buildspec =
    facts.provider === 'codecommit' ? (BUILDSPECS.find((path) => tree.has(path)) ?? null) : null
  if (facts.provider === 'github') {
    const token = run.options.sourceTokenEnv ? run.io.env[run.options.sourceTokenEnv] : undefined
    const reader = await githubReader(run, token)
    run.result.github = reader
      ? { via: reader.via, checks: await recentCheckNames(reader, facts) }
      : { via: null, checks: null }
  }
  run.result.installation = installation.exists
    ? {
        exists: true,
        region,
        commits: installation.commits,
        agent: installation.agent,
        consoleUrl: installation.consoleUrl,
        sourceRoles: installation.sourceRoles,
        providerOrigins: installation.providerOrigins,
      }
    : { exists: false, region }
  for (const [name, tool] of Object.entries(tools))
    if (!tool.ok && !tool.optional)
      run.remain(
        `tool_${name}`,
        `Install ${name} as docs/installation.md requires (Node.js 26.14+, pnpm 11, Git, AWS CLI v2).`
      )
  if (facts.provider === 'codecommit' && !run.result.buildspec)
    run.remain(
      'no_required_ci',
      'The repository has no buildspec at the root of its default branch, so no pull request CI can be created; the project will stay in manual review.'
    )
  if (run.result.miloMd)
    run.remain(
      'milo_md_exists',
      'MILO.md already exists on the default branch: the skill submits no draft, and Milo’s baseline verifies the existing definition.'
    )
}
