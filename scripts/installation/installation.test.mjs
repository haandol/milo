// What the installation test itself must get right to be believed: a check that fails ends it with a failure, and its
// own template changes keep what they stand in for.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test, vi } from 'vitest'
import { ADJUSTMENTS } from '../connections/template.mjs'
import { parseArguments, runScenario } from '../installation.mjs'
import { checkRoles, documentedActions } from './permissions.mjs'
import { SCENARIOS, totp } from './scenarios.mjs'

test('the command takes a release and a scenario, and refuses what it does not know', () => {
  assert.deepEqual(parseArguments([]), { from: 'HEAD', only: null })
  assert.deepEqual(parseArguments(['--from', 'abc1234', '--only', SCENARIOS[0].name]), {
    from: 'abc1234',
    only: SCENARIOS[0].name,
  })
  for (const wrong of [['--only'], ['--only', 'nothing'], ['--unknown', 'value'], ['HEAD']])
    assert.throws(() => parseArguments(wrong), /Usage: bun run test:installation/, wrong.join(' '))
})

test('a scenario goes on after a check that fails and stops after a need that fails, and names both', async () => {
  const reached = []
  const reported = []
  const scenario = {
    name: 'one',
    async run({ check, need }) {
      await check('holds', async () => {})
      await check('fails', async () => {
        throw Object.assign(new Error('not so'), { errors: 'what the program said\n' })
      })
      reached.push('after the check')
      await need('is needed', () => Promise.reject(new Error('missing')))
      reached.push('after the need')
    },
  }
  vi.spyOn(process.stdout, 'write').mockImplementation(() => true)
  const broken = await runScenario(scenario, {}, (_name, what, reason) =>
    reported.push([what, reason])
  ).finally(() => vi.restoreAllMocks())
  assert.deepEqual(reached, ['after the check'])
  assert.deepEqual(broken, [
    { scenario: 'one', what: 'fails', reason: 'not so\nwhat the program said' },
    { scenario: 'one', what: 'is needed', reason: 'missing' },
  ])
  assert.deepEqual(
    reported.map(([what, reason]) => [what, reason === null]),
    [
      ['holds', true],
      ['fails', false],
      ['is needed', false],
    ]
  )
})

test('a scenario that throws outside a check is broken', async () => {
  const run = async () => {
    throw new Error('unexpected')
  }
  const broken = await runScenario({ name: 'one', run }, {}, () => {})
  assert.deepEqual(broken, [{ scenario: 'one', what: 'the scenario runs to its end', reason: 'unexpected' }])
})

test('a role that may do too little or too much is named with the action and the resource', async () => {
  const decisions = {
    's3:GetObject': 'allowed',
    's3:PutObject': 'implicitDeny',
    's3:DeleteObject': 'allowed',
  }
  const asked = []
  const aws = async (...parts) => {
    asked.push(parts)
    const actions = parts.slice(parts.indexOf('--action-names') + 1, parts.indexOf('--resource-arns'))
    return {
      EvaluationResults: actions.map((name) => ({ EvalActionName: name, EvalDecision: decisions[name] })),
    }
  }
  const role = { name: 'API', role: 'arn:aws:iam::000000000000:role/api' }
  const bucket = 'arn:aws:s3:::artifacts'
  await checkRoles({ aws }, [
    {
      ...role,
      may: [[['s3:GetObject'], bucket, { 's3:prefix': 'jobs/' }]],
      mayNot: [[['s3:PutObject'], bucket]],
    },
  ])
  assert.ok(asked[0].includes('ContextKeyName=s3:prefix,ContextKeyType=string,ContextKeyValues=jobs/'))
  assert.ok(!asked[1].includes('--context-entries'))
  await assert.rejects(
    checkRoles({ aws }, [
      { ...role, may: [[['s3:GetObject', 's3:PutObject'], bucket]], mayNot: [[['s3:DeleteObject'], bucket]] },
    ]),
    {
      message: [
        `API may not s3:PutObject on ${bucket} (implicitDeny)`,
        `API may s3:DeleteObject on ${bucket} (allowed)`,
      ].join('\n'),
    }
  )
})

test("the principals of the commands get the guide's actions and no other", () => {
  const guide = (rows) =>
    ['# Guide', '## One', '| Service | Actions | Use |', '| --- | --- | --- |', ...rows, '## Two'].join('\n')
  const rows = [
    '| S3 | `s3:GetObject`; with `--delete-data` `DeleteObject` | The bucket `s3:NotAnAction` |',
    '| IAM | `iam:GetRole`, `s3:GetObject` | |',
  ]
  assert.deepEqual(documentedActions(guide(rows), '## One'), [
    's3:GetObject',
    's3:DeleteObject',
    'iam:GetRole',
  ])
  assert.throws(() => documentedActions(guide([]), '## One'), /no table of actions/)
  assert.throws(() => documentedActions(guide(['| S3 | `GetObject` | |']), '## One'), /: :GetObject/)
  assert.throws(() => documentedActions(guide(rows), '## Three'), /has no "## Three"/)
  const real = readFileSync(new URL('../../docs/installation.md', import.meta.url), 'utf8')
  assert.ok(
    !documentedActions(real, '### Permissions of the deploying principal').some((one) =>
      /:Delete(?!Object$)/.test(one)
    )
  )
})

test('the authenticator code is the one of RFC 6238', () => {
  // Appendix B's SHA-1 key, whose eight-digit codes end with these six.
  const secret = 'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ'
  for (const [seconds, code] of [
    [59, '287082'],
    [1111111109, '081804'],
    [2000000000, '279037'],
  ])
    assert.equal(totp(secret, seconds * 1000), code)
})

test('the user pool keeps its required authenticator app, set before anyone signs up', () => {
  const pool = {
    Type: 'AWS::Cognito::UserPool',
    Properties: { MfaConfiguration: 'ON', EnabledMfas: ['SOFTWARE_TOKEN_MFA'] },
  }
  const user = { Type: 'Custom::Operator', Properties: { userPoolId: { Ref: 'Pool' } } }
  const template = { Resources: { Pool: pool, User: user } }
  const adjustment = ADJUSTMENTS.find(({ what }) => what.includes('authenticator app'))
  assert.equal(adjustment.apply(template), 1)
  const { PoolMfa } = template.Resources
  assert.equal(PoolMfa.Properties.MfaConfiguration, 'ON')
  assert.deepEqual(PoolMfa.Properties.UserPoolId, { Ref: 'Pool' })
  assert.ok([user.DependsOn].flat().includes('PoolMfa'))
})
