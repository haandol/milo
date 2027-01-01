import { cpSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import {
  DEFAULT_PROVIDER_ORIGINS,
  deployedCommits,
  stackNames,
} from '../plugins/milo/scripts/lib/installation.mjs'
import { WORK_BRANCH_REFS, permissionPolicy } from '../plugins/milo/scripts/lib/source-role.mjs'
import { COMPONENT_INPUTS } from '../scripts/cloud/release-plan.mjs'
import { stackNames as installedStackNames } from '../packages/infra/src/config.js'
import {
  ACCOUNT,
  OPERATING_REGION,
  PLUGIN_ROOT,
  cleanTemporary,
  filesUnder,
  miloCheckout,
  repository,
  temp,
  testIo,
} from './support/setup-plugin.js'
import { gitAt } from './support/git.js'

// Each test keeps its own stand-ins and temporary directories and mostly waits on git, so they run side by side;
// the directories go once all of them have settled. The repositories they copy are committed before the first. Side by
// side each one takes longer than alone, so the per-test limit here only has to catch a hang.
vi.setConfig({ maxConcurrency: 6, testTimeout: 60_000 })
beforeAll(async () => {
  await Promise.all([
    miloCheckout(),
    miloCheckout({ within: 'tools/milo' }),
    repository({ 'package.json': '{}' }),
    codecommit(),
  ])
}, 60_000)
afterAll(cleanTemporary)

type Statement = {
  Effect: string
  Action: string | string[]
  Resource: string | string[]
  Condition?: Record<string, Record<string, string>>
}

/**
 * IAM's decision for one request against one identity policy, for the operators that policy uses: an explicit deny
 * wins, then an allow, else the implicit deny. `StringNotLikeIfExists` holds when the key is absent.
 */
function evaluate(policy: { Statement: Statement[] }, action: string, resource: string, ref?: string) {
  const like = (pattern: string, value: string) =>
    new RegExp(`^${pattern.replace(/[.+?^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*')}$`).test(value)
  const applies = (statement: Statement) => {
    if (![statement.Action].flat().includes(action)) return false
    if (![statement.Resource].flat().some((pattern) => like(pattern, resource))) return false
    for (const [operator, keys] of Object.entries(statement.Condition ?? {})) {
      for (const [key, pattern] of Object.entries(keys)) {
        if (operator !== 'StringNotLikeIfExists' || key !== 'codecommit:References')
          throw new Error(`unsupported condition ${operator} ${key}`)
        if (ref !== undefined && like(pattern, ref)) return false
      }
    }
    return true
  }
  const matching = policy.Statement.filter(applies)
  if (matching.some((statement) => statement.Effect === 'Deny')) return 'deny'
  return matching.some((statement) => statement.Effect === 'Allow') ? 'allow' : 'implicit'
}

const REGION = OPERATING_REGION
const CODECOMMIT = `https://git-codecommit.${REGION}.amazonaws.com/v1/repos/orders`
const REPOSITORY_ARN = `arn:aws:codecommit:${REGION}:${ACCOUNT}:orders`
const PROJECT_ARN = `arn:aws:codebuild:${REGION}:${ACCOUNT}:project/milo-pr-orders`
const ROLE_ARN = `arn:aws:iam::${ACCOUNT}:role/milo-source-orders`

async function codecommit(files: Record<string, string> = { 'buildspec.yml': 'version: 0.2\n' }) {
  const repo = await repository(files, { remoteUrl: CODECOMMIT })
  const t = testIo()
  t.aws.codecommit('orders', REGION)
  const cli = (...argv: string[]) => t.run(...argv, '--repo', repo.dir, '--region', REGION)
  return { repo, t, cli }
}

describe.concurrent('pull request CI', () => {
  it('creates a CodeBuild project on the buildspec and a trigger that builds each pull request head, then reuses it', async () => {
    const { t, cli } = await codecommit()
    const plan = await cli('pr-ci', '--plan')
    expect(plan.ok).toBe(true)
    expect(plan.plan!.changes.map((change) => change.target)).toEqual([
      'IAM role milo-pr-build-orders',
      'IAM role milo-pr-build-orders policy milo-pr-build',
      'IAM role milo-pr-start-orders',
      'IAM role milo-pr-start-orders policy milo-pr-start',
      'CodeBuild project milo-pr-orders',
      'EventBridge rule milo-pr-orders',
      'EventBridge rule milo-pr-orders target',
    ])
    expect(plan.result.ci).toMatchObject({ mode: 'create', requiredCi: ['milo-pr-orders'] })
    expect(t.aws.mutations).toEqual([])

    const applied = await cli('pr-ci', '--apply', '--confirmed', plan.plan!.digest!)
    expect(applied.ok).toBe(true)
    expect(applied.changed).toHaveLength(7)
    const project = t.aws.projects.get('milo-pr-orders')!
    expect(project.source).toEqual({ type: 'CODECOMMIT', location: CODECOMMIT })
    const rule = t.aws.rules.get('milo-pr-orders')!
    expect(JSON.parse(rule.pattern)).toEqual({
      source: ['aws.codecommit'],
      'detail-type': ['CodeCommit Pull Request State Change'],
      resources: [REPOSITORY_ARN],
      detail: { event: ['pullRequestCreated', 'pullRequestSourceBranchUpdated'] },
    })
    expect(rule.state).toBe('ENABLED')
    expect(rule.targets).toEqual([
      {
        Id: 'milo-pr-build',
        Arn: PROJECT_ARN,
        RoleArn: `arn:aws:iam::${ACCOUNT}:role/milo-pr-start-orders`,
        InputTransformer: {
          InputPathsMap: { sourceCommit: '$.detail.sourceCommit' },
          InputTemplate: '{"sourceVersion": <sourceCommit>}',
        },
      },
    ])
    // The target's role can start that project and nothing else, and only the rule may assume it.
    const start = t.aws.roles.get('milo-pr-start-orders')!
    expect(start.policies.get('milo-pr-start')).toEqual({
      Version: '2012-10-17',
      Statement: [
        { Sid: 'StartOnly', Effect: 'Allow', Action: ['codebuild:StartBuild'], Resource: PROJECT_ARN },
      ],
    })
    expect(start.trust).toMatchObject({
      Statement: [
        {
          Principal: { Service: 'events.amazonaws.com' },
          Condition: { ArnEquals: { 'aws:SourceArn': rule.arn } },
        },
      ],
    })

    // A rerun finds that project building pull requests and creates nothing.
    const mutations = t.aws.mutations.length
    const again = await cli('pr-ci', '--plan')
    expect(again.plan!.changes).toEqual([])
    expect(again.result.ci).toMatchObject({ mode: 'existing', requiredCi: ['milo-pr-orders'] })
    expect((await cli('pr-ci', '--apply')).ok).toBe(true)
    expect(t.aws.mutations).toHaveLength(mutations)
    expect(t.aws.projects.size).toBe(1)
    expect(t.aws.rules.size).toBe(1)
  })

  it('reuses an existing project that builds pull request heads as the required CI', async () => {
    const { t, cli } = await codecommit()
    t.aws.projects.set('orders-ci', {
      name: 'orders-ci',
      arn: `arn:aws:codebuild:${REGION}:${ACCOUNT}:project/orders-ci`,
      region: REGION,
      source: { type: 'CODECOMMIT', location: CODECOMMIT + '.git' },
    })
    t.aws.rules.set('orders-pr', {
      name: 'orders-pr',
      arn: `arn:aws:events:${REGION}:${ACCOUNT}:rule/orders-pr`,
      region: REGION,
      state: 'ENABLED',
      pattern: JSON.stringify({
        source: ['aws.codecommit'],
        resources: [REPOSITORY_ARN],
        detail: { event: ['pullRequestCreated', 'pullRequestSourceBranchUpdated'] },
      }),
      targets: [
        {
          Id: '1',
          Arn: `arn:aws:codebuild:${REGION}:${ACCOUNT}:project/orders-ci`,
          InputTransformer: {
            InputPathsMap: { commit: '$.detail.sourceCommit' },
            InputTemplate: '{"sourceVersion": <commit>}',
          },
        },
      ],
    })
    const plan = await cli('pr-ci', '--plan')
    expect(plan.plan!.changes).toEqual([])
    expect(plan.result.ci).toMatchObject({ mode: 'existing', requiredCi: ['orders-ci'] })
    expect(plan.reused).toEqual([expect.objectContaining({ target: 'CodeBuild project orders-ci' })])
  })

  it('creates nothing without a buildspec and reports that apply mode is unavailable', async () => {
    const { t, cli } = await codecommit({ 'README.md': 'orders\n' })
    const plan = await cli('pr-ci', '--plan')
    expect(plan.plan!.changes).toEqual([])
    expect(plan.result.ci).toMatchObject({ mode: 'none', requiredCi: [] })
    expect(plan.remaining.map((item) => item.id)).toContain('no_required_ci')
    const applied = await cli('pr-ci', '--apply')
    expect(applied.ok).toBe(true)
    expect(t.aws.mutations).toEqual([])
  })

  it('registers for GitHub the checks reported on every recent pull request, skipped ones included', async () => {
    const repo = await repository({ 'package.json': '{}' })
    const heads = ['a'.repeat(40), 'b'.repeat(40)]
    const runs: Record<string, { name: string; status: string; conclusion: string | null }[]> = {
      [heads[0]!]: [
        { name: 'build', status: 'completed', conclusion: 'success' },
        { name: 'lint', status: 'completed', conclusion: 'failure' },
        { name: 'docs', status: 'completed', conclusion: 'skipped' },
        { name: 'api', status: 'completed', conclusion: 'success' },
        { name: 'deploy', status: 'completed', conclusion: 'skipped' },
      ],
      [heads[1]!]: [
        { name: 'build', status: 'completed', conclusion: 'failure' },
        { name: 'e2e', status: 'in_progress', conclusion: null },
        // Skipped for a change unrelated to it, so it never leaves this pull request waiting.
        { name: 'api', status: 'completed', conclusion: 'skipped' },
        // Skipped on every recent pull request: it never ran on one.
        { name: 'deploy', status: 'completed', conclusion: 'skipped' },
      ],
    }
    const t = testIo({
      gh: (args) => {
        if (args[0] === 'auth') return { code: 0, stdout: '' }
        const path = args.at(-1)!
        if (path.startsWith('repos/team/agent/pulls?'))
          return { code: 0, stdout: JSON.stringify(heads.map((sha) => ({ head: { sha } }))) }
        const sha = /commits\/([0-9a-f]{40})\/check-runs/.exec(path)?.[1]
        return sha ? { code: 0, stdout: JSON.stringify({ check_runs: runs[sha] }) } : { code: 1, stdout: '' }
      },
    })
    const plan = await t.run('pr-ci', '--repo', repo.dir, '--region', REGION, '--plan')
    expect(plan.result.ci).toMatchObject({
      provider: 'github',
      via: 'gh',
      requiredCi: ['api', 'build'],
      partial: [
        { name: 'docs', ran: 1, of: 2 },
        { name: 'lint', ran: 1, of: 2 },
      ],
    })
    expect(plan.plan!.changes).toEqual([])
    expect(plan.remaining.map((item) => item.id)).toContain('github_partial_lint')
    expect(plan.remaining.map((item) => item.id)).not.toContain('github_partial_deploy')

    const none = testIo({
      gh: (args) => (args[0] === 'auth' ? { code: 0, stdout: '' } : { code: 0, stdout: '[]' }),
    })
    const empty = await none.run('pr-ci', '--repo', repo.dir, '--region', REGION, '--plan')
    expect(empty.result.ci).toMatchObject({ requiredCi: [] })
    expect(empty.remaining.map((item) => item.id)).toContain('github_no_checks')
  })
})

describe.concurrent('the pull request build environment', () => {
  it('creates the project on the environment the operator gave and shows it in the plan', async () => {
    const { t, cli } = await codecommit()
    const options = [
      '--ci-arch',
      'arm64',
      '--ci-image',
      'mcr.microsoft.com/playwright:v1.62.1-noble',
      '--ci-compute',
      'large',
      '--ci-privileged',
      'enabled',
      '--ci-env',
      'BUILD_DISPOSABLE=1',
      '--ci-env',
      'TOOL_CACHE=/tmp/cache',
      '--ci-timeout',
      '60',
    ]
    const plan = await cli('pr-ci', '--plan', ...options)
    const project = plan.plan!.changes.find((change) => change.target === 'CodeBuild project milo-pr-orders')!
    expect(project.detail).toContain('arm64')
    expect(project.detail).toContain('mcr.microsoft.com/playwright:v1.62.1-noble')
    expect(project.detail).toContain('privileged')
    expect(project.detail).toContain('BUILD_DISPOSABLE=1')
    expect((await cli('pr-ci', '--apply', '--confirmed', plan.plan!.digest!, ...options)).ok).toBe(true)
    expect(t.aws.projects.get('milo-pr-orders')).toMatchObject({
      environment: {
        type: 'ARM_CONTAINER',
        image: 'mcr.microsoft.com/playwright:v1.62.1-noble',
        computeType: 'BUILD_GENERAL1_LARGE',
        privilegedMode: true,
        environmentVariables: [
          { name: 'BUILD_DISPOSABLE', value: '1', type: 'PLAINTEXT' },
          { name: 'TOOL_CACHE', value: '/tmp/cache', type: 'PLAINTEXT' },
        ],
      },
      timeoutInMinutes: 60,
    })
  })

  it('builds on the default environment when the operator gives none', async () => {
    const { t, cli } = await codecommit()
    const plan = await cli('pr-ci', '--plan')
    expect((await cli('pr-ci', '--apply', '--confirmed', plan.plan!.digest!)).ok).toBe(true)
    const project = t.aws.projects.get('milo-pr-orders')!
    expect(project.environment).toEqual({
      type: 'LINUX_CONTAINER',
      image: 'aws/codebuild/amazonlinux-x86_64-standard:5.0',
      computeType: 'BUILD_GENERAL1_SMALL',
      privilegedMode: false,
    })
    expect(project).not.toHaveProperty('timeoutInMinutes')
  })

  it('changes only the given values of the project it created on a rerun, and nothing without them', async () => {
    const { t, cli } = await codecommit()
    const first = await cli('pr-ci', '--plan', '--ci-arch', 'arm64', '--ci-env', 'A=1')
    expect(
      (
        await cli(
          'pr-ci',
          '--apply',
          '--confirmed',
          first.plan!.digest!,
          '--ci-arch',
          'arm64',
          '--ci-env',
          'A=1'
        )
      ).ok
    ).toBe(true)

    const unchanged = await cli('pr-ci', '--plan')
    expect(unchanged.plan!.changes).toEqual([])

    const mutations = t.aws.mutations.length
    const plan = await cli('pr-ci', '--plan', '--ci-compute', 'medium')
    expect(plan.plan!.changes).toEqual([
      expect.objectContaining({ action: 'update', target: 'CodeBuild project milo-pr-orders environment' }),
    ])
    expect(t.aws.mutations).toHaveLength(mutations)
    expect(
      (await cli('pr-ci', '--apply', '--confirmed', plan.plan!.digest!, '--ci-compute', 'medium')).ok
    ).toBe(true)
    expect(t.aws.projects.get('milo-pr-orders')!.environment).toMatchObject({
      type: 'ARM_CONTAINER',
      image: 'aws/codebuild/amazonlinux-aarch64-standard:3.0',
      computeType: 'BUILD_GENERAL1_MEDIUM',
      environmentVariables: [{ name: 'A', value: '1', type: 'PLAINTEXT' }],
    })
    expect(t.aws.projects.size).toBe(1)
    expect(t.aws.rules.size).toBe(1)
  })

  it('recreates a lost trigger for the project it created and applies the given values to that project', async () => {
    const { t, cli } = await codecommit()
    const first = await cli('pr-ci', '--plan')
    expect((await cli('pr-ci', '--apply', '--confirmed', first.plan!.digest!)).ok).toBe(true)
    t.aws.rules.delete('milo-pr-orders')

    const plan = await cli('pr-ci', '--plan', '--ci-privileged', 'enabled')
    expect(plan.plan!.changes.map((change) => change.target)).toEqual([
      'CodeBuild project milo-pr-orders environment',
      'EventBridge rule milo-pr-orders',
      'EventBridge rule milo-pr-orders target',
    ])
    expect(
      (await cli('pr-ci', '--apply', '--confirmed', plan.plan!.digest!, '--ci-privileged', 'enabled')).ok
    ).toBe(true)
    expect(t.aws.projects.get('milo-pr-orders')!.environment).toMatchObject({
      type: 'LINUX_CONTAINER',
      computeType: 'BUILD_GENERAL1_SMALL',
      privilegedMode: true,
    })
    expect(t.aws.projects.size).toBe(1)
  })

  it('never changes a project it did not create, and says the options were not applied', async () => {
    const { t, cli } = await codecommit()
    const environment = { type: 'ARM_CONTAINER', image: 'team/ci:1', computeType: 'BUILD_GENERAL1_LARGE' }
    t.aws.projects.set('orders-ci', {
      name: 'orders-ci',
      arn: `arn:aws:codebuild:${REGION}:${ACCOUNT}:project/orders-ci`,
      region: REGION,
      source: { type: 'CODECOMMIT', location: CODECOMMIT },
      environment,
    })
    t.aws.rules.set('orders-pr', {
      name: 'orders-pr',
      arn: `arn:aws:events:${REGION}:${ACCOUNT}:rule/orders-pr`,
      region: REGION,
      state: 'ENABLED',
      pattern: JSON.stringify({
        source: ['aws.codecommit'],
        resources: [REPOSITORY_ARN],
        detail: { event: ['pullRequestCreated', 'pullRequestSourceBranchUpdated'] },
      }),
      targets: [
        {
          Id: '1',
          Arn: `arn:aws:codebuild:${REGION}:${ACCOUNT}:project/orders-ci`,
          InputTransformer: {
            InputPathsMap: { commit: '$.detail.sourceCommit' },
            InputTemplate: '{"sourceVersion": <commit>}',
          },
        },
      ],
    })
    const plan = await cli('pr-ci', '--plan', '--ci-compute', 'small')
    expect(plan.plan!.changes).toEqual([])
    expect(plan.remaining.map((item) => item.id)).toContain('ci_environment_not_changed')
    expect((await cli('pr-ci', '--apply', '--ci-compute', 'small')).ok).toBe(true)
    expect(t.aws.mutations).toEqual([])
    expect(t.aws.projects.get('orders-ci')!.environment).toEqual(environment)
  })

  it('refuses a credential-shaped variable, a private ECR image and unknown values before any call', async () => {
    const { t, cli } = await codecommit()
    for (const options of [
      ['--ci-env', 'TOKEN=ghp_0123456789abcdefghijklmnopqrstuvwxyz'],
      ['--ci-env', 'KEY=AKIAABCDEFGHIJKLMNOP'],
      ['--ci-env', 'CODEBUILD_SRC_DIR=/x'],
      ['--ci-image', `${ACCOUNT}.dkr.ecr.${REGION}.amazonaws.com/ci:1`],
      ['--ci-arch', 'riscv'],
      ['--ci-compute', 'huge'],
      ['--ci-privileged', 'yes'],
      ['--ci-timeout', '3'],
    ]) {
      const refused = await cli('pr-ci', '--plan', ...options)
      expect(refused.failure, options.join(' ')).toMatchObject({ category: 'invalid_input' })
      expect(refused.printed).not.toContain('ghp_0123456789')
    }
    expect(t.aws.calls).toEqual([])
  })
})

describe.concurrent('the remote to connect', () => {
  async function mirrored() {
    const repo = await repository({ 'buildspec.yml': 'version: 0.2\n' }, { remoteUrl: CODECOMMIT })
    gitAt(repo.dir, 'remote', 'rename', 'origin', 'codecommit')
    gitAt(repo.dir, 'remote', 'add', 'github', 'https://github.com/team/orders.git')
    const t = testIo()
    t.aws.codecommit('orders', REGION)
    return { repo, t }
  }

  it('asks which remote to use when a clone without origin mirrors the repository to several providers', async () => {
    const { repo, t } = await mirrored()
    const ambiguous = await t.run('preflight', '--repo', repo.dir, '--region', REGION)
    expect(ambiguous.failure).toMatchObject({
      category: 'remote_ambiguous',
      details: {
        remotes: [
          { name: 'codecommit', provider: 'codecommit', repository: 'orders' },
          { name: 'github', provider: 'github', repository: 'team/orders' },
        ],
      },
    })
    const chosen = await t.run('preflight', '--repo', repo.dir, '--region', REGION, '--remote', 'codecommit')
    expect(chosen.ok).toBe(true)
    expect(chosen.result.repository).toMatchObject({
      provider: 'codecommit',
      repository: 'orders',
      branch: 'main',
    })
  })

  it('uses the only repository remote of a clone without origin', async () => {
    const { repo, t } = await mirrored()
    gitAt(repo.dir, 'remote', 'remove', 'github')
    const found = await t.run('preflight', '--repo', repo.dir, '--region', REGION)
    expect(found.ok).toBe(true)
    expect(found.result.repository).toMatchObject({ provider: 'codecommit', repository: 'orders' })
  })
})

describe.concurrent('the CodeCommit delegation role', () => {
  it('trusts exactly the two Foundation roles with a generated external ID, scoped to the repository and its CI', async () => {
    const { t, cli } = await codecommit()
    t.aws.install(REGION)
    const plan = await cli('source-role', '--plan')
    expect(plan.plan!.changes.map((change) => change.action)).toEqual(['create', 'put-policy'])
    expect(plan.result.sourceRole).toEqual({ name: 'milo-source-orders', arn: ROLE_ARN })
    expect(t.aws.mutations).toEqual([])

    const applied = await cli('source-role', '--apply', '--confirmed', plan.plan!.digest!)
    expect(applied.ok).toBe(true)
    const role = t.aws.roles.get('milo-source-orders')!
    const trust = role.trust as {
      Statement: {
        Principal: { AWS: string[] }
        Action: string
        Condition: Record<string, Record<string, string>>
      }[]
    }
    expect(trust.Statement).toHaveLength(1)
    expect([...trust.Statement[0]!.Principal.AWS].sort()).toEqual([
      `arn:aws:iam::${ACCOUNT}:role/milo-api`,
      `arn:aws:iam::${ACCOUNT}:role/milo-worker`,
    ])
    expect(trust.Statement[0]!.Action).toBe('sts:AssumeRole')
    expect(Object.keys(trust.Statement[0]!.Condition)).toEqual(['StringEquals'])
    const externalId = trust.Statement[0]!.Condition.StringEquals!['sts:ExternalId']!
    expect(externalId).toMatch(/^[0-9a-f]{32}$/)
    const policy = role.policies.get('milo-source') as {
      Statement: { Sid: string; Resource: string | string[] }[]
    }
    expect(
      Object.fromEntries(policy.Statement.map((statement) => [statement.Sid, statement.Resource]))
    ).toEqual({
      OnlyMiloWorkBranches: REPOSITORY_ARN,
      Repository: REPOSITORY_ARN,
      RequiredCi: PROJECT_ARN,
      Reviewers: [
        `arn:aws:iam::${ACCOUNT}:user/*`,
        `arn:aws:iam::${ACCOUNT}:role/aws-reserved/sso.amazonaws.com/*`,
      ],
    })
    // The external ID went to the CLI in a private file, which is gone, and nowhere else.
    expect(t.aws.files.map((file) => file.operation)).toEqual(['create-role'])
    expect(t.aws.files[0]!.content).toContain(externalId)
    expect(t.calls.some((call) => call.args.join(' ').includes(externalId))).toBe(false)
    expect(t.printed()).not.toContain(externalId)
    expect(readdirSync(t.tmp)).toEqual([])
    expect(filesUnder(t.home).some((file) => file.text.includes(externalId))).toBe(false)

    // A rerun reuses the role as it is.
    const again = await cli('source-role', '--plan')
    expect(again.plan!.changes).toEqual([])
    expect(again.reused).toEqual([{ target: 'IAM role milo-source-orders' }])
    expect(t.aws.roles.size).toBe(1)
  })

  it('refuses every ref write outside the work branches, and one naming no ref, while pull request merges stay allowed', () => {
    const policy = permissionPolicy({
      partition: 'aws',
      account: ACCOUNT,
      repositoryArn: REPOSITORY_ARN,
      projectArns: [PROJECT_ARN],
    })
    const decide = (action: string, ref?: string) => evaluate(policy, action, REPOSITORY_ARN, ref)
    for (const action of [
      'codecommit:CreateBranch',
      'codecommit:CreateCommit',
      'codecommit:MergeBranchesByFastForward',
      'codecommit:DeleteBranch',
    ]) {
      expect(decide(action, 'refs/heads/milo/0123abcd')).toBe('allow')
      expect(decide(action, 'refs/heads/main')).toBe('deny')
      expect(decide(action, 'refs/heads/feature/milo/x')).toBe('deny')
      expect(decide(action, 'refs/heads/milo')).toBe('deny')
      expect(decide(action)).toBe('deny')
    }
    for (const action of [
      'codecommit:PutFile',
      'codecommit:DeleteFile',
      'codecommit:MergeBranchesBySquash',
      'codecommit:MergeBranchesByThreeWay',
      'codecommit:GitPush',
    ]) {
      // Not granted at all, and refused outright outside the work branches whatever else the role is given.
      expect(decide(action, 'refs/heads/milo/0123abcd')).toBe('implicit')
      expect(decide(action, 'refs/heads/main')).toBe('deny')
      expect(decide(action)).toBe('deny')
    }
    // The approved path: a pull request merge into the base branch, and the merge commit Milo builds first.
    expect(decide('codecommit:MergePullRequestByFastForward', 'refs/heads/main')).toBe('allow')
    expect(decide('codecommit:CreateUnreferencedMergeCommit')).toBe('allow')
    expect(decide('codecommit:CreatePullRequest')).toBe('allow')
    expect(decide('codecommit:GetBranch', 'refs/heads/main')).toBe('allow')
  })

  it("names the server's work-branch prefix in its deny", () => {
    const rules = readFileSync(
      join(import.meta.dirname, '../server/crates/connectors/src/source/rules.rs'),
      'utf8'
    )
    const prefix = /fn is_milo_branch\(.+\n\s+branch\.strip_prefix\("([^"]+)"\)/.exec(rules)?.[1]
    expect(prefix).toBe('milo/')
    expect(WORK_BRANCH_REFS).toBe(`refs/heads/${prefix}*`)
  })

  it('stops instead of changing a role of that name that trusts anyone else', async () => {
    const { t, cli } = await codecommit()
    t.aws.install(REGION)
    t.aws.roles.set('milo-source-orders', {
      arn: ROLE_ARN,
      trust: { Statement: [{ Effect: 'Allow', Principal: { AWS: '*' }, Action: 'sts:AssumeRole' }] },
      tags: [],
      policies: new Map(),
    })
    const plan = await cli('source-role', '--plan')
    expect(plan.plan).toMatchObject({ digest: null, blocked: { category: 'source_role_mismatch' } })
    const applied = await cli('source-role', '--apply', '--confirmed', 'anything')
    expect(applied.failure).toMatchObject({ category: 'source_role_mismatch' })
    expect(t.aws.mutations).toEqual([])
  })
})

describe.concurrent('installing from the plugin’s commit', () => {
  const deployed = (
    t: ReturnType<typeof testIo>,
    commits: Record<string, string>,
    parameters: Record<string, string> = {},
    namespace?: string
  ) =>
    t.aws.install(REGION, {
      namespace,
      parameters: {
        WorkerSourceCommit: commits.worker!,
        RuntimeSourceCommit: commits.runtime!,
        GoApiSourceCommit: commits['go-api']!,
        DeployStepsSourceCommit: commits['deploy-steps']!,
        ConfigurationSourceCommit: commits.configuration!,
        ...parameters,
      },
    })

  it('reads the deployed commit of every component a release has', () => {
    expect(Object.keys(deployedCommits({})).sort()).toEqual(Object.keys(COMPONENT_INPUTS).sort())
  })

  it('plans a first installation, changes nothing unconfirmed, and installs exactly the plugin commit once confirmed', async () => {
    const milo = await miloCheckout()
    const repo = await repository({ 'buildspec.yml': 'version: 0.2\n' }, { remoteUrl: CODECOMMIT })
    const bun: { args: string[]; cwd?: string; region?: string }[] = []
    const t = testIo({
      bun: (args, options) => {
        bun.push({ args, cwd: options.cwd, region: options.env?.MILO_REGION })
        if (args[1] === 'cloud:deploy') {
          const head = milo.head
          deployed(
            t,
            { worker: head, runtime: head, 'go-api': head, 'deploy-steps': head, configuration: head },
            { SourceRoleArns: ROLE_ARN }
          )
        }
        return { code: 0 }
      },
    })
    t.aws.codecommit('orders', REGION)
    const cli = (...argv: string[]) =>
      t.run(
        ...argv,
        '--repo',
        repo.dir,
        '--region',
        REGION,
        '--milo-source',
        milo.dir,
        '--operator',
        'ops@example.test'
      )
    const plan = await cli('install', '--plan')
    expect(plan.ok).toBe(true)
    expect(plan.result.milo).toMatchObject({ commit: milo.head, how: 'operator checkout' })
    expect(plan.plan!.changes).toEqual([
      {
        action: 'install',
        target: `Milo installation in ${REGION}`,
        detail: `commit ${milo.head}; --agent enabled --source-roles ${ROLE_ARN} --operator ops@example.test`,
      },
    ])
    // Declining is planning without applying: nothing ran, nothing changed.
    expect(bun).toEqual([])
    expect(t.aws.mutations).toEqual([])
    expect((await cli('install', '--apply')).failure).toMatchObject({ category: 'not_confirmed' })
    expect(bun).toEqual([])

    const applied = await cli('install', '--apply', '--confirmed', plan.plan!.digest!)
    expect(applied.ok).toBe(true)
    expect(bun).toEqual([
      { args: ['install', '--frozen-lockfile'], cwd: milo.dir, region: REGION },
      {
        args: [
          'run',
          'cloud:deploy',
          '--namespace',
          'milo',
          '--agent',
          'enabled',
          '--source-roles',
          ROLE_ARN,
          '--operator',
          'ops@example.test',
        ],
        cwd: milo.dir,
        region: REGION,
      },
    ])
    const waited = await cli('install', '--wait')
    expect(waited.failure).toBeNull()
    expect(waited.result.install).toMatchObject({ state: 'succeeded', commit: milo.head })
    const report = await cli('report')
    expect(report.result.changed).toEqual([
      expect.objectContaining({ step: 'install', action: 'installed', detail: `commit ${milo.head}` }),
    ])
  })

  it('stops before changing an installation of another commit, and updates it only when the operator allows', async () => {
    const milo = await miloCheckout()
    const repo = await repository({ 'package.json': '{}' })
    const bun: string[][] = []
    const t = testIo({ bun: (args) => (bun.push(args), { code: 0 }) })
    const old = milo.previous
    deployed(t, { worker: old, runtime: old, 'go-api': old, 'deploy-steps': old, configuration: old })
    const cli = (...argv: string[]) =>
      t.run(...argv, '--repo', repo.dir, '--region', REGION, '--milo-source', milo.dir)
    const plan = await cli('install', '--plan')
    expect(plan.plan).toMatchObject({
      changes: [],
      digest: null,
      blocked: { category: 'installation_commit_differs' },
    })
    expect(plan.plan!.blocked!.message).toContain(milo.head)
    expect(plan.plan!.blocked!.message).toContain(old.slice(0, 12))
    expect(plan.result.installation).toMatchObject({ exists: true, runsPluginCommit: false })
    const refused = await cli('install', '--apply', '--confirmed', 'anything')
    expect(refused.failure).toMatchObject({ category: 'installation_commit_differs' })
    expect(bun).toEqual([])
    expect(t.aws.mutations).toEqual([])

    await cli('preflight')
    const update = await cli('install', '--plan', '--allow-update')
    expect(update.plan!.changes).toEqual([
      expect.objectContaining({ action: 'update', detail: expect.stringContaining(`to ${milo.head}`) }),
    ])
    expect((await cli('install', '--apply', '--allow-update', '--confirmed', update.plan!.digest!)).ok).toBe(
      true
    )
    expect(bun.map((args) => args.join(' '))).toEqual([
      'install --frozen-lockfile',
      expect.stringMatching(/^run cloud:deploy /),
    ])
  })

  it('reuses an installation that already runs the plugin commit with what the project needs', async () => {
    const milo = await miloCheckout()
    const repo = await repository({ 'package.json': '{}' })
    const t = testIo()
    // Components the release did not touch keep their earlier commit; the installation still runs the release.
    deployed(t, {
      worker: milo.head,
      runtime: milo.head,
      'go-api': milo.head,
      'deploy-steps': milo.head,
      configuration: milo.previous,
    })
    const plan = await t.run(
      'install',
      '--plan',
      '--repo',
      repo.dir,
      '--region',
      REGION,
      '--milo-source',
      milo.dir
    )
    expect(plan.result.installation).toMatchObject({ runsPluginCommit: true })
    expect(plan.plan!.changes).toEqual([])
    expect(plan.reused).toEqual([{ target: `Milo installation in ${REGION}`, detail: `runs ${milo.head}` }])
  })

  it('reads the installation of the namespace it is given and leaves the default one alone', async () => {
    const milo = await miloCheckout()
    const repo = await repository({ 'package.json': '{}' })
    const t = testIo()
    deployed(t, {
      worker: milo.head,
      runtime: milo.head,
      'go-api': milo.head,
      'deploy-steps': milo.head,
      configuration: milo.head,
    })
    const options = ['--repo', repo.dir, '--region', REGION, '--milo-source', milo.dir]
    const plan = await t.run(
      'install',
      '--plan',
      ...options,
      '--namespace',
      'team-a',
      '--operator',
      'ops@example.test'
    )
    expect(plan.result.installation).toEqual({ exists: false, region: REGION, namespace: 'team-a' })
    expect(plan.plan!.changes).toMatchObject([
      { action: 'install', target: `Milo installation team-a in ${REGION}` },
    ])
    expect(
      t.aws.calls
        .filter(([, operation]) => operation === 'describe-stacks')
        .map((call) => call[call.indexOf('--stack-name') + 1])
    ).toEqual(['TeamAPlatform'])
    expect(t.aws.mutations).toEqual([])
    const refused = await t.run('install', '--plan', ...options, '--namespace', 'Team_A')
    expect(refused.failure).toMatchObject({ category: 'invalid_input' })
    // The plugin names the stacks exactly as the installation command does.
    for (const namespace of ['milo', 'team-a', 'prod-2', 'a1-b2-c3'])
      expect(stackNames(namespace)).toEqual(installedStackNames(namespace))
  })

  /** Installations by namespace, each at a commit, and an installation command that deploys the plugin's commit. */
  async function installations(
    commits: (milo: { previous: string; head: string }) => Record<string, string>
  ) {
    const milo = await miloCheckout()
    const repo = await repository({ 'package.json': '{}' })
    const everywhere = (commit: string) =>
      Object.fromEntries(Object.keys(COMPONENT_INPUTS).map((component) => [component, commit]))
    const deployments: string[] = []
    const t = testIo({
      bun: (args) => {
        if (args[1] === 'cloud:deploy') {
          const namespace = args[args.indexOf('--namespace') + 1]!
          deployments.push(namespace)
          deployed(t, everywhere(milo.head), {}, namespace)
        }
        return { code: 0 }
      },
    })
    for (const [namespace, commit] of Object.entries(commits(milo)))
      deployed(t, everywhere(commit), {}, namespace)
    const options = ['--repo', repo.dir, '--region', REGION, '--milo-source', milo.dir]
    const cli = (...argv: string[]) => t.run('install', ...argv, ...options, '--operator', 'ops@example.test')
    const stack = (name: string) => structuredClone(t.aws.stacks.get(`${REGION}/${name}`))
    return { milo, t, cli, deployments, stack }
  }

  it('updates only the installation of the namespace it is given', async () => {
    const { milo, t, cli, deployments, stack } = await installations(({ previous }) => ({
      milo: previous,
      'team-a': previous,
    }))
    const other = stack('MiloPlatform')
    const named = ['--namespace', 'team-a', '--allow-update']
    const plan = await cli('--plan', ...named)
    expect(plan.plan!.changes).toMatchObject([
      { action: 'update', target: `Milo installation team-a in ${REGION}` },
    ])
    const applied = await cli('--apply', '--confirmed', plan.plan!.digest!, ...named)
    expect(applied.failure).toBeNull()
    expect((await cli('--wait', ...named)).failure).toBeNull()
    expect(deployments).toEqual(['team-a'])
    expect(stack('TeamAPlatform')!.parameters.WorkerSourceCommit).toBe(milo.head)
    expect(stack('MiloPlatform')).toEqual(other)
    const reads = t.aws.calls.filter(([, operation]) => operation === 'describe-stacks')
    expect(reads).not.toEqual([])
    for (const call of reads) {
      expect(Object.values(installedStackNames('team-a'))).toContain(call[call.indexOf('--stack-name') + 1])
    }
  })

  it('shows a new default installation to confirm when the namespace is omitted, and leaves the other one alone', async () => {
    const { milo, cli, deployments, stack } = await installations(({ previous }) => ({ 'team-a': previous }))
    const other = stack('TeamAPlatform')
    const plan = await cli('--plan', '--allow-update')
    expect(plan.plan!.changes).toMatchObject([
      { action: 'install', target: `Milo installation in ${REGION}` },
    ])
    expect((await cli('--apply', '--allow-update')).failure).toMatchObject({ category: 'not_confirmed' })
    expect(deployments).toEqual([])
    expect(stack('MiloPlatform')).toBeUndefined()

    await cli('--apply', '--allow-update', '--confirmed', plan.plan!.digest!)
    expect(deployments).toEqual(['milo'])
    expect(stack('MiloPlatform')!.parameters.WorkerSourceCommit).toBe(milo.head)
    expect(stack('TeamAPlatform')).toEqual(other)
  })

  it('adds the origins and the delegation role to the deployed lists instead of replacing them', async () => {
    const milo = await miloCheckout()
    const repo = await repository(
      { 'buildspec.yml': '' },
      { remoteUrl: 'https://git-codecommit.us-west-2.amazonaws.com/v1/repos/orders' }
    )
    const t = testIo()
    t.aws.codecommit('orders', 'us-west-2')
    const other = `arn:aws:iam::${ACCOUNT}:role/milo-source-billing`
    deployed(
      t,
      {
        worker: milo.head,
        runtime: milo.head,
        'go-api': milo.head,
        'deploy-steps': milo.head,
        configuration: milo.head,
      },
      { SourceRoleArns: other, ProviderOrigins: 'https://api.github.com,https://example.atlassian.net' }
    )
    const plan = await t.run(
      'install',
      '--plan',
      '--repo',
      repo.dir,
      '--region',
      REGION,
      '--milo-source',
      milo.dir,
      '--tracker',
      'linear'
    )
    expect(plan.plan!.changes).toEqual([
      expect.objectContaining({
        action: 'update-parameters',
        detail: `commit ${milo.head}; --source-roles ${other},${ROLE_ARN} --provider-origins https://api.github.com,https://example.atlassian.net,https://codecommit.us-west-2.amazonaws.com,https://codebuild.us-west-2.amazonaws.com,https://api.linear.app`,
      }),
    ])
    expect(DEFAULT_PROVIDER_ORIGINS).toEqual(['https://api.github.com', 'https://api.linear.app'])
  })

  it('resolves the plugin’s own Milo checkout, and refuses one whose plugin differs or that is dirty', async () => {
    const milo = await miloCheckout()
    const repo = await repository({ 'package.json': '{}' })
    const own = testIo()
    own.io.pluginRoot = join(milo.dir, 'plugins/milo')
    const plan = await own.run(
      'install',
      '--plan',
      '--repo',
      repo.dir,
      '--region',
      REGION,
      '--operator',
      'ops@example.test'
    )
    expect(plan.result.milo).toMatchObject({ commit: milo.head, how: 'plugin checkout' })

    const other = await repository({
      'plugins/milo/skills/setup/SKILL.md': 'another plugin\n',
      'package.json': '{}',
    })
    const mismatch = await testIo().run(
      'install',
      '--plan',
      '--repo',
      repo.dir,
      '--region',
      REGION,
      '--milo-source',
      other.dir
    )
    expect(mismatch.failure).toMatchObject({ category: 'milo_source_mismatch' })
    writeFileSync(join(milo.dir, 'untracked.txt'), 'local change\n')
    const dirty = await testIo().run(
      'install',
      '--plan',
      '--repo',
      repo.dir,
      '--region',
      REGION,
      '--milo-source',
      milo.dir
    )
    expect(dirty.failure).toMatchObject({ category: 'milo_source_dirty' })
  })

  it('refuses a clean checkout whose plugin lacks a file of this plugin or has one more, running nothing', async () => {
    const repo = await repository({ 'package.json': '{}' })
    // Every plugin file the two commits share is byte-for-byte this plugin's.
    const lacking = await miloCheckout()
    rmSync(join(lacking.dir, 'plugins/milo/.codex-plugin'), { recursive: true })
    const extra = await miloCheckout()
    writeFileSync(join(extra.dir, 'plugins/milo/skills/setup/notes.md'), 'another plugin file\n')
    for (const [name, checkout] of Object.entries({ lacking, extra })) {
      gitAt(checkout.dir, 'add', '-A')
      gitAt(checkout.dir, 'commit', '--quiet', '-m', 'another plugin')
      const bun: string[][] = []
      const t = testIo({ bun: (args) => (bun.push(args), { code: 0 }) })
      const plan = await t.run(
        'install',
        '--plan',
        '--repo',
        repo.dir,
        '--region',
        REGION,
        '--milo-source',
        checkout.dir,
        '--operator',
        'ops@example.test'
      )
      expect(plan.failure, name).toMatchObject({ category: 'milo_source_mismatch' })
      expect(plan.result.milo).toBeUndefined()
      expect(bun).toEqual([])
      expect(t.aws.mutations).toEqual([])
    }
  })
  it('takes the commit of a plugin run from its install path where the agent host keeps session markers', async () => {
    const milo = await miloCheckout()
    const repo = await repository({ 'package.json': '{}' })
    const installed = join(temp('milo-plugin-cache-'), 'milo', 'milo', '0.1.0')
    mkdirSync(installed, { recursive: true })
    cpSync(PLUGIN_ROOT, installed, { recursive: true })
    mkdirSync(join(installed, '.in_use'))
    writeFileSync(join(installed, '.in_use', '4242'), 'a session marker\n')
    writeFileSync(join(installed, '.orphaned_at'), '1764000000000\n')
    for (const how of ['marketplace clone', 'operator checkout']) {
      const t = testIo()
      t.io.pluginRoot = installed
      mkdirSync(join(t.home, '.claude', 'plugins'), { recursive: true })
      writeFileSync(
        join(t.home, '.claude', 'plugins', 'known_marketplaces.json'),
        JSON.stringify({
          milo: { source: { source: 'github', repo: 'example/milo' }, installLocation: milo.dir },
        })
      )
      const plan = await t.run(
        'install',
        '--plan',
        '--repo',
        repo.dir,
        '--region',
        REGION,
        '--operator',
        'ops@example.test',
        ...(how === 'operator checkout' ? ['--milo-source', milo.dir] : [])
      )
      expect(plan.failure, how).toBeNull()
      expect(plan.result.milo, how).toMatchObject({ how, commit: milo.head })
    }
  })

  it('takes Milo from the subdirectory of a repository that holds other projects, judging only that directory', async () => {
    const milo = await miloCheckout({ within: 'tools/milo' })
    const repo = await repository({ 'package.json': '{}' })
    const plan = async (setup: (t: ReturnType<typeof testIo>) => void) => {
      const t = testIo()
      setup(t)
      return await t.run(
        'install',
        '--plan',
        '--repo',
        repo.dir,
        '--region',
        REGION,
        '--operator',
        'ops@example.test'
      )
    }
    const own = await plan((t) => (t.io.pluginRoot = join(milo.dir, 'plugins/milo')))
    expect(own.failure).toBeNull()
    expect(own.result.milo).toMatchObject({ how: 'plugin checkout', commit: milo.head, checkout: milo.dir })
    // A directory marketplace records the Milo directory itself as its install location; the plugin runs from
    // the agent host's copy outside any repository.
    const installed = join(temp('milo-plugin-cache-'), 'milo', 'milo', '0.1.0')
    mkdirSync(installed, { recursive: true })
    cpSync(PLUGIN_ROOT, installed, { recursive: true })
    const marketplace = await plan((t) => {
      t.io.pluginRoot = installed
      mkdirSync(join(t.home, '.claude', 'plugins'), { recursive: true })
      writeFileSync(
        join(t.home, '.claude', 'plugins', 'known_marketplaces.json'),
        JSON.stringify({
          milo: { source: { source: 'directory', path: milo.dir }, installLocation: milo.dir },
        })
      )
    })
    expect(marketplace.failure).toBeNull()
    expect(marketplace.result.milo).toMatchObject({ how: 'marketplace clone', commit: milo.head })

    // Work in progress in another project leaves the Milo directory clean; a change inside it does not.
    writeFileSync(join(milo.top, 'other/notes.md'), 'unrelated work\n')
    const elsewhere = await plan((t) => (t.io.pluginRoot = join(milo.dir, 'plugins/milo')))
    expect(elsewhere.failure).toBeNull()
    writeFileSync(join(milo.dir, 'untracked.txt'), 'local change\n')
    const inside = await plan((t) => (t.io.pluginRoot = join(milo.dir, 'plugins/milo')))
    expect(inside.failure).toMatchObject({ category: 'milo_source_dirty' })
  })

  it('reads a commit that changed only other projects of the repository as the release the installation runs', async () => {
    const milo = await miloCheckout({ within: 'tools/milo' })
    const repo = await repository({ 'package.json': '{}' })
    const release = milo.head
    writeFileSync(join(milo.top, 'other/package.json'), '{"name":"other","version":"2.0.0"}\n')
    gitAt(milo.top, 'add', '-A')
    gitAt(milo.top, 'commit', '--quiet', '-m', 'another project')
    const later = gitAt(milo.top, 'rev-parse', 'HEAD').trim()
    const t = testIo()
    deployed(t, {
      worker: release,
      runtime: release,
      'go-api': release,
      'deploy-steps': release,
      configuration: release,
    })
    const cli = (...argv: string[]) =>
      t.run(...argv, '--repo', repo.dir, '--region', REGION, '--milo-source', milo.dir)
    const plan = await cli('install', '--plan')
    expect(plan.result.milo).toMatchObject({ commit: later })
    expect(plan.result.installation).toMatchObject({ runsPluginCommit: true })
    expect(plan.plan!.changes).toEqual([])

    // A change to Milo's own API is still a release the installation does not run.
    const old = milo.previous
    const t2 = testIo()
    deployed(t2, { worker: old, runtime: old, 'go-api': old, 'deploy-steps': old, configuration: old })
    const stale = await t2.run(
      'install',
      '--plan',
      '--repo',
      repo.dir,
      '--region',
      REGION,
      '--milo-source',
      milo.dir
    )
    expect(stale.plan).toMatchObject({ blocked: { category: 'installation_commit_differs' } })
  })
})

describe.concurrent('plans, confirmations and failures', () => {
  it('refuses an apply whose plan changed since the operator confirmed it, changing nothing', async () => {
    const { t, cli } = await codecommit()
    const plan = await cli('pr-ci', '--plan')
    // Someone else created the build project in the meantime.
    t.aws.projects.set('milo-pr-orders', {
      name: 'milo-pr-orders',
      arn: PROJECT_ARN,
      region: REGION,
      source: { type: 'CODECOMMIT', location: CODECOMMIT },
    })
    const applied = await cli('pr-ci', '--apply', '--confirmed', plan.plan!.digest!)
    expect(applied.failure).toMatchObject({ category: 'plan_changed' })
    expect(t.aws.mutations).toEqual([])
  })

  it('stops at a failing step, reports what it changed and its category, rolls nothing back and runs no later step', async () => {
    const { t, cli } = await codecommit()
    t.aws.install(REGION)
    await cli('preflight')
    const plan = await cli('pr-ci', '--plan')
    t.aws.fail = (service, operation) =>
      service === 'codebuild' && operation === 'create-project' ? 'AccessDeniedException' : null
    const failed = await cli('pr-ci', '--apply', '--confirmed', plan.plan!.digest!)
    expect(failed.ok).toBe(false)
    expect(failed.failure).toMatchObject({
      category: 'aws_access_denied',
      details: { code: 'AccessDeniedException' },
    })
    expect(failed.changed.map((change) => change.target)).toEqual([
      'IAM role milo-pr-build-orders',
      'IAM role milo-pr-build-orders policy milo-pr-build',
      'IAM role milo-pr-start-orders',
      'IAM role milo-pr-start-orders policy milo-pr-start',
    ])
    expect(failed.remaining.map((item) => item.id)).toContain('after_failure')
    expect(t.printed()).not.toContain('RAW PROVIDER TEXT')
    // What was made stays; nothing is deleted.
    expect(t.aws.roles.size).toBe(2)
    expect(t.aws.calls.some(([, operation]) => /^delete-|^remove-/.test(operation ?? ''))).toBe(false)

    const mutations = t.aws.mutations.length
    t.aws.fail = () => null
    const source = await cli('source-role', '--plan')
    const later = await cli('source-role', '--apply', '--confirmed', source.plan!.digest!)
    expect(later.failure).toMatchObject({ category: 'earlier_step_failed', details: { step: 'pr-ci' } })
    expect(t.aws.mutations).toHaveLength(mutations)

    const report = await cli('report')
    expect(report.result.changed).toHaveLength(4)
    expect(report.result.failures).toEqual([
      expect.objectContaining({ step: 'pr-ci', category: 'aws_access_denied' }),
    ])
    expect(report.remaining.map((item) => item.id)).toContain('after_failure')
    expect(report.result.address).toBe('https://milo.example.test')
    for (const file of filesUnder(t.home)) expect(file.text).not.toContain('RAW PROVIDER TEXT')

    // A new session (preflight) runs again and reuses what the failed one made.
    await cli('preflight')
    const again = await cli('pr-ci', '--plan')
    expect(again.plan!.changes.map((change) => change.target)).toEqual([
      'CodeBuild project milo-pr-orders',
      'EventBridge rule milo-pr-orders',
      'EventBridge rule milo-pr-orders target',
    ])
  })

  it('changes nothing in AWS or Milo while the operator has only seen the plans', async () => {
    const milo = await miloCheckout()
    const repo = await repository(
      { 'buildspec.yml': 'version: 0.2\n', 'package.json': '{"scripts":{"test":"node --test"}}' },
      { remoteUrl: CODECOMMIT }
    )
    const milos: string[] = []
    const t = testIo({
      fetch: async (url, init = {}) => {
        milos.push(`${init.method ?? 'GET'} ${url}`)
        if (url.endsWith('/api/projects')) return Response.json({ projects: [] })
        if (url.endsWith('/api/users')) return Response.json({ users: [] })
        throw new Error('unexpected request ' + url)
      },
      bun: () => {
        throw new Error('no installation command while planning')
      },
    })
    t.aws.codecommit('orders', REGION)
    t.aws.install(REGION, { parameters: { GoApiSourceCommit: milo.previous } })
    const cli = (...argv: string[]) =>
      t.run(
        ...argv,
        '--repo',
        repo.dir,
        '--region',
        REGION,
        '--milo-source',
        milo.dir,
        '--operator',
        'ops@example.test'
      )
    for (const argv of [
      ['preflight'],
      ['install', '--plan', '--allow-update'],
      ['pr-ci', '--plan'],
      ['source-role', '--plan'],
      ['draft'],
      ['milo', 'setup', '--plan'],
    ]) {
      const output = await cli(...argv)
      expect(output.failure, argv.join(' ')).toBeNull()
      expect(output.changed, argv.join(' ')).toEqual([])
    }
    expect(t.aws.mutations).toEqual([])
    expect(milos.every((request) => request.startsWith('GET '))).toBe(true)
    expect(t.aws.roles.size + t.aws.projects.size + t.aws.rules.size).toBe(0)
  })

  it.each([
    ['1.4.2', true],
    ['1.10.0', true],
    ['1.4.1', false],
    ['1.3.14', false],
    ['2.0.0', false],
  ])('names Bun %s as remaining work unless the setup can run on it', async (bunVersion, fits) => {
    const t = testIo({ bunVersion })
    const repo = await repository({ 'package.json': '{}' })
    const output = await t.run('preflight', '--repo', repo.dir, '--region', REGION)
    expect(output.result.tools).toMatchObject({ bun: { version: bunVersion, ok: fits } })
    expect(output.remaining.some((item) => item.id === 'tool_bun')).toBe(!fits)
  })

  it('reads the repository and the installation in preflight without changing anything', async () => {
    const { t, cli } = await codecommit()
    const output = await cli('preflight')
    expect(output.ok).toBe(true)
    expect(output.result).toMatchObject({
      identity: { account: ACCOUNT },
      region: REGION,
      repository: { provider: 'codecommit', repository: 'orders', region: REGION, branch: 'main' },
      miloMd: false,
      buildspec: 'buildspec.yml',
      installation: { exists: false },
    })
    expect(t.aws.mutations).toEqual([])
  })
})
