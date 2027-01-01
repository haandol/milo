import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { devNull, tmpdir } from 'node:os'
import { join } from 'node:path'
import { compileFunction } from 'node:vm'
import { test } from 'vitest'
import { rewriteTemplate } from './assembly.mjs'
import { CHECKS, brokenConnections, refusals, requireConnections } from './checks.mjs'
import { emulatorEnvironment, withoutAwsIdentity } from './emulator.mjs'
import { FUNCTION_URL, USER_POOL_MFA, forwarding } from './functions.mjs'
import { ADJUSTMENTS, adjust } from './template.mjs'

test('the emulator environment takes away every credential source of the machine', () => {
  const environment = emulatorEnvironment({
    endpoint: 'https://127.0.0.1:20000',
    files: '/run/emulator',
    region: 'ap-northeast-1',
  })
  assert.equal(environment.AWS_ENDPOINT_URL, 'https://127.0.0.1:20000')
  assert.equal(environment.AWS_SHARED_CREDENTIALS_FILE, '/run/emulator/emulator_credentials')
  assert.equal(environment.AWS_CONFIG_FILE, '/run/emulator/config')
  for (const name of [
    'AWS_PROFILE',
    'AWS_ACCESS_KEY_ID',
    'AWS_SECRET_ACCESS_KEY',
    'AWS_SESSION_TOKEN',
    'AWS_WEB_IDENTITY_TOKEN_FILE',
    // It would make a client ignore the endpoint and call AWS.
    'AWS_IGNORE_CONFIGURED_ENDPOINT_URLS',
  ]) {
    assert.ok(Object.hasOwn(environment, name), name)
    assert.equal(environment[name], undefined, name)
  }
})

test('a call that misses the emulator environment finds no identity of this machine', () => {
  const env = {
    HOME: '/home/someone',
    AWS_REGION: 'ap-northeast-1',
    AWS_PROFILE: 'production',
    AWS_ACCESS_KEY_ID: 'a key',
    AWS_SECRET_ACCESS_KEY: 'a secret',
    AWS_SESSION_TOKEN: 'a token',
    AWS_WEB_IDENTITY_TOKEN_FILE: '/run/token',
    AWS_CONTAINER_CREDENTIALS_FULL_URI: 'http://169.254.170.23/v1/credentials',
    AWS_SHARED_CREDENTIALS_FILE: '/home/someone/.aws/credentials',
  }
  withoutAwsIdentity(env)
  // Neither the variables, the two files (the default ones included) nor the instance metadata give one.
  assert.deepEqual(env, {
    HOME: '/home/someone',
    AWS_REGION: 'ap-northeast-1',
    AWS_SHARED_CREDENTIALS_FILE: devNull,
    AWS_CONFIG_FILE: devNull,
    AWS_EC2_METADATA_DISABLED: 'true',
  })
})

test('an adjustment that finds nothing to change stops the check instead of passing unnoticed', () => {
  assert.throws(() => adjust('edge', { Resources: {} }), /nothing left to adjust.*Remove the adjustment/)
  const group = { Name: 'AWSManagedRulesKnownBadInputsRuleSet', VendorName: 'AWS' }
  const template = {
    Resources: {
      Acl: {
        Type: 'AWS::WAFv2::WebACL',
        Properties: { Rules: [{ Statement: { ManagedRuleGroupStatement: group } }] },
      },
    },
  }
  adjust('edge', template)
  assert.deepEqual(group.RuleActionOverrides, [{ Name: 'Host_localhost_HEADER', ActionToUse: { Count: {} } }])
  for (const { what, why } of ADJUSTMENTS) assert.ok(what && why)
})

test('the inline functions compile and fit in a template', () => {
  for (const code of [forwarding(true), forwarding(false), FUNCTION_URL, USER_POOL_MFA]) {
    assert.ok(code.length <= 4096)
    compileFunction(code, ['require', 'exports', 'awslambda'])
  }
})

test('a changed template is published under its own digest', () => {
  const assembly = mkdtempSync(join(tmpdir(), 'milo-assembly-'))
  try {
    const write = (name, value) => writeFileSync(join(assembly, name), JSON.stringify(value))
    write('Stack.template.json', { Resources: {} })
    write('Stack.assets.json', {
      files: {
        before: { source: { path: 'Stack.template.json' }, objectKey: 'before.json' },
        other: { source: { path: 'asset.other' }, objectKey: 'other.zip' },
      },
    })
    write('manifest.json', { template: 'before.json' })
    const changed = rewriteTemplate(assembly, 'Stack', (template) => ({ ...template, Description: 'x' }))
    assert.deepEqual(changed, { Resources: {}, Description: 'x' })
    const read = (name) => JSON.parse(readFileSync(join(assembly, name), 'utf8'))
    const { files } = read('Stack.assets.json')
    const [digest] = Object.keys(files)
    assert.match(digest, /^[a-f0-9]{64}$/)
    assert.equal(files[digest].objectKey, `${digest}.json`)
    assert.equal(files.other.objectKey, 'other.zip')
    assert.equal(read('manifest.json').template, `${digest}.json`)
  } finally {
    rmSync(assembly, { recursive: true, force: true })
  }
})

test('a refused call is reported once, and other log lines are not', () => {
  const refused = JSON.stringify({
    fields: { message: 'iam does not allow this caller to perform this action', operation: 'StartExecution' },
    target: 'states::service',
  })
  assert.deepEqual(refusals([refused, 'starting', refused, ''].join('\n')), ['StartExecution (states)'])
  assert.deepEqual(refusals('starting\n'), [])
})

test('a broken connection fails the command and is named', async () => {
  const reported = []
  const broken = await brokenConnections(
    [
      { connection: 'schedule to dispatcher', run: async () => {} },
      {
        connection: 'alarm to topic',
        run: async () => {
          throw Object.assign(new Error('no message'), { errors: ' AccessDenied ' })
        },
      },
    ],
    {},
    (connection, failure) => reported.push([connection, Boolean(failure)])
  )
  assert.deepEqual(broken, [{ connection: 'alarm to topic', failure: 'no message\nAccessDenied' }])
  assert.deepEqual(Object.fromEntries(reported), { 'schedule to dispatcher': false, 'alarm to topic': true })
  assert.throws(() => requireConnections(broken), /alarm to topic/)
  requireConnections([])
})

test('every check names a connection of its own', () => {
  assert.equal(new Set(CHECKS.map((one) => one.connection)).size, CHECKS.length)
})
