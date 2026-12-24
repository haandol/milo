import { execFileSync } from 'node:child_process'
import { afterEach, describe, expect, it } from 'vitest'
import { OPERATING_REGION, cleanTemporary, repository, testIo } from './support/setup-plugin.js'

afterEach(cleanTemporary)

const REGION = OPERATING_REGION
const CODECOMMIT = `https://git-codecommit.${REGION}.amazonaws.com/v1/repos/orders`
const TOKEN = 'ghp_first-commit-token-0123456789'

/** The refs the bare remote holds; empty while it has no commit. */
const refs = (bare: string) => execFileSync('git', ['-C', bare, 'for-each-ref'], { encoding: 'utf8' })

async function codecommit({ empty = true } = {}) {
  const repo = await repository({ 'README.md': 'orders\n' }, { remoteUrl: CODECOMMIT, empty })
  const t = testIo()
  t.aws.codecommit('orders', REGION)
  const cli = (...argv: string[]) => t.run(...argv, '--repo', repo.dir, '--region', REGION)
  return { repo, t, cli }
}

async function github({ empty = true, token = true } = {}) {
  const repo = await repository({ 'README.md': 'agent\n' }, { empty })
  const t = testIo({
    env: token ? { GITHUB_SOURCE_TOKEN: TOKEN } : {},
    fetch: async () => new Response(JSON.stringify({ commit: { sha: 'c'.repeat(40) } }), { status: 201 }),
  })
  const cli = (...argv: string[]) =>
    t.run(...argv, '--repo', repo.dir, '--region', REGION, '--source-token-env', 'GITHUB_SOURCE_TOKEN')
  return { repo, t, cli }
}

describe('the first commit of an empty repository', () => {
  it('stops preflight on a CodeCommit repository without commits and points to the first commit', async () => {
    const { repo, t, cli } = await codecommit()
    const preflight = await cli('preflight')
    expect(preflight.ok).toBe(false)
    expect(preflight.failure).toMatchObject({ category: 'repository_empty' })
    expect(preflight.remaining.map((item) => item.id)).toEqual(['first_commit'])
    expect(t.aws.mutations).toEqual([])
    expect(refs(repo.bare)).toBe('')
  })

  it('creates the CodeCommit base branch with a README-only first commit only after the operator confirms its plan', async () => {
    const { repo, t, cli } = await codecommit()
    const plan = await cli('first-commit', '--plan')
    expect(plan.ok).toBe(true)
    expect(plan.plan!.changes).toEqual([
      {
        action: 'create',
        target: 'orders branch main',
        detail: 'the first commit of the empty repository, holding only README.md',
      },
    ])
    expect(plan.plan!.digest).toEqual(expect.any(String))
    expect(t.aws.mutations).toEqual([])

    // Without the confirmed digest, or with another one, nothing is written.
    for (const refused of [
      await cli('first-commit', '--apply'),
      await cli('first-commit', '--apply', '--confirmed', '0'.repeat(16)),
    ])
      expect(refused.failure!.category).toMatch(/^(not_confirmed|plan_changed)$/)
    expect(t.aws.mutations).toEqual([])

    const applied = await cli('first-commit', '--apply', '--confirmed', plan.plan!.digest!)
    expect(applied.failure).toBeNull()
    expect(t.aws.mutations).toEqual([
      [
        'codecommit',
        'put-file',
        '--repository-name',
        'orders',
        '--branch-name',
        'main',
        '--file-path',
        'README.md',
        '--file-content',
        expect.stringMatching(/^fileb:\/\//),
        '--commit-message',
        'Add README',
        '--region',
        REGION,
        '--output',
        'json',
      ],
    ])
    expect(t.aws.files).toEqual([{ operation: 'put-file', content: '# orders\n' }])
    expect(applied.changed).toEqual([
      { action: 'create', target: 'orders branch main', detail: 'first commit with README.md only' },
    ])
    expect(applied.remaining.map((item) => item.id)).toEqual(['after_first_commit'])
    // The skill writes through the provider, never through a push of the operator's clone.
    expect(refs(repo.bare)).toBe('')
  })

  it('uses the base branch the operator names', async () => {
    const { t, cli } = await codecommit()
    const plan = await cli('first-commit', '--plan', '--branch', 'trunk')
    expect(plan.plan!.changes.map((change) => change.target)).toEqual(['orders branch trunk'])
    await cli('first-commit', '--apply', '--branch', 'trunk', '--confirmed', plan.plan!.digest!)
    expect(t.aws.mutations[0]).toEqual(expect.arrayContaining(['--branch-name', 'trunk']))
    const invalid = await cli('first-commit', '--plan', '--branch', 'bad..name')
    expect(invalid.failure).toMatchObject({ category: 'invalid_input' })
  })

  it('creates the GitHub first commit with the source token variable and never prints the token', async () => {
    const { t, cli } = await github()
    const plan = await cli('first-commit', '--plan')
    expect(plan.plan!.changes.map((change) => change.target)).toEqual(['team/agent branch main'])
    expect(t.requests).toEqual([])
    const applied = await cli('first-commit', '--apply', '--confirmed', plan.plan!.digest!)
    expect(applied.failure).toBeNull()
    expect(t.requests).toHaveLength(1)
    const [request] = t.requests
    expect(request).toMatchObject({
      url: 'https://api.github.com/repos/team/agent/contents/README.md',
      method: 'PUT',
      headers: { authorization: `Bearer ${TOKEN}` },
    })
    const body = JSON.parse(request!.body!) as { content: string; branch: string; message: string }
    expect(body).toEqual({ message: 'Add README', branch: 'main', content: expect.any(String) })
    expect(Buffer.from(body.content, 'base64').toString()).toBe('# agent\n')
    expect(t.printed()).not.toContain(TOKEN)
  })

  it('blocks a GitHub first commit without a source token and writes nothing', async () => {
    const { t, cli } = await github({ token: false })
    const plan = await cli('first-commit', '--plan')
    expect(plan.plan).toMatchObject({ digest: null, blocked: { category: 'source_token_missing' } })
    const applied = await cli('first-commit', '--apply', '--confirmed', '0'.repeat(16))
    expect(applied.failure).toMatchObject({ category: 'source_token_missing' })
    expect(t.requests).toEqual([])
  })

  it.each(['codecommit', 'github'] as const)(
    'never writes the base branch of a %s repository that has a commit',
    async (provider) => {
      const { repo, t, cli } =
        provider === 'codecommit' ? await codecommit({ empty: false }) : await github({ empty: false })
      const before = refs(repo.bare)
      const plan = await cli('first-commit', '--plan')
      expect(plan.plan).toMatchObject({
        changes: [],
        digest: null,
        blocked: { category: 'repository_not_empty' },
      })
      const applied = await cli('first-commit', '--apply', '--confirmed', '0'.repeat(16))
      expect(applied.failure).toMatchObject({ category: 'repository_not_empty' })
      expect(applied.changed).toEqual([])
      expect(t.aws.mutations).toEqual([])
      expect(t.requests).toEqual([])
      expect(refs(repo.bare)).toBe(before)
    }
  )
})
