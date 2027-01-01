// What an operator does with an installation, each scenario in an emulated account of its own (./account.mjs). A
// scenario names what it checks as it goes; `need` ends it when what follows would have nothing to stand on.
import { createHmac } from 'node:crypto'
import { existsSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { requireValue } from '../cloud/common.mjs'
import { ciDeploy } from '../cloud/ci-deploy.mjs'
import { clients, command, pause } from '../cloud/deploy/shell.mjs'
import { COMPONENT_INPUTS, recordBreaks } from '../cloud/release-plan.mjs'
import { CI_ASSEMBLY, CI_STACK_NAME } from '../../packages/infra/src/ci-config.ts'
import { EMULATOR_ACCOUNT } from '../connections/emulator.mjs'
import { sharedObservability } from '../connections/observability.mjs'
import { canonicalRoles, checkRoles, installationRoles } from './permissions.mjs'

const OPERATOR = 'operator@example.com'
/** The roles of two repositories in another account, which need not exist when they are given. */
const SOURCE_ROLES = ['one', 'two'].map((name) => `arn:aws:iam::111111111111:role/milo-source-${name}`)
const STACKS = ['foundation', 'platform', 'edge']
const same = (left, right) => JSON.stringify(left) === JSON.stringify(right)

/** The command ended well; its output and the failures of Milo's own code say why it did not. */
const succeeded = ({ error, output, failed }) =>
  requireValue(!error, [error?.message, error?.errors, ...(failed ?? []), output].filter(Boolean).join('\n'))

/** The command ended with an error that `pattern` matches. */
const refused = ({ error, output }, pattern) =>
  requireValue(
    pattern.test(error?.message ?? ''),
    error ? `It ended with another error: ${error.message}` : `It was not refused:\n${output}`
  )

/** Every connection of the installation works. */
async function connected(account, release, namespace) {
  const broken = await account.brokenConnections(release, namespace)
  requireValue(
    broken.length === 0,
    broken.map(({ connection, failure }) => `${connection}\n${failure}`).join('\n')
  )
}

/** The stacks of a namespace with the Region of each. */
const stacksOf = (account, release, namespace = release.DEFAULT_NAMESPACE) => {
  const names = release.stackNames(namespace)
  return STACKS.map((role) => [names[role], role === 'edge' ? 'us-east-1' : account.region])
}

/** The stacks of a namespace as they are: the resources, the outputs and the parameters of each. */
const stateOf = async (account, release, namespace) =>
  Promise.all(
    stacksOf(account, release, namespace).map(async ([name, region]) => ({
      name,
      resources: await account.resources(name, region),
      outputs: await account.outputs(name, region),
      parameters: await account.parameters(name, region),
    }))
  )

/** The six-digit code an authenticator app shows for `secret` (RFC 6238), as the installation agent computes it. */
export function totp(secret, now = Date.now()) {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
  const bits = [...secret.replace(/=+$/, '')]
    .map((letter) => alphabet.indexOf(letter).toString(2).padStart(5, '0'))
    .join('')
  const key = Buffer.from(bits.match(/.{8}/g).map((byte) => Number.parseInt(byte, 2)))
  const counter = Buffer.alloc(8)
  counter.writeBigUInt64BE(BigInt(Math.floor(now / 30_000)))
  const mac = createHmac('sha1', key).update(counter).digest()
  const value = mac.readUInt32BE(mac[19] & 15) & 0x7fffffff
  return String(value % 1_000_000).padStart(6, '0')
}

/** What an update leaves of the first operator: the option that names them and the subject they sign in as. */
async function operatorOf({ aws, parameters }, stack, pool) {
  const user = ['--user-pool-id', pool, '--username', OPERATOR]
  const { UserAttributes } = await aws('cognito-idp', 'admin-get-user', ...user)
  const { OperatorEmail } = await parameters(stack)
  return { OperatorEmail, subject: UserAttributes.find(({ Name }) => Name === 'sub').Value }
}

/** The release each of Milo's functions serves: the commits and the options its live version was published for. */
const serving = async ({ aws, functions }, { DEFAULT_NAMESPACE }) =>
  Object.fromEntries(
    await Promise.all(
      functions(DEFAULT_NAMESPACE)
        .filter(({ command }) => command !== 'deploy-step')
        .map(async ({ name }) => {
          const live = ['--function-name', name, '--qualifier', 'live']
          return [name, (await aws('lambda', 'get-function-configuration', ...live)).Description]
        })
    )
  )

/** The data and the identities Foundation holds; its other outputs may change with what Platform uses of it. */
const DATA = [
  'CanonicalTableName',
  'CanonicalTableArn',
  'ArtifactBucket',
  'BuildSourceBucket',
  'DataSecretArn',
  'ApiRoleArn',
  'WorkerRoleArn',
  'workerRepositoryUri',
  'runtimeRepositoryUri',
]
const pick = (values, names) => Object.fromEntries(names.map((name) => [name, values[name]]))

/** The user the installation agent signs in as. */
const agentOf = (namespace) => `installation-agent@${namespace}.invalid`

/** What the account holds of each type an installation retains, by the ID its stack records. */
async function inventory({ aws }) {
  const named = async (key, of, ...call) => (await aws(...call))[key].map(of)
  const held = await Promise.all([
    named('TableNames', (name) => name, 'dynamodb', 'list-tables'),
    named('Buckets', ({ Name }) => Name, 's3api', 'list-buckets'),
    named('SecretList', ({ ARN }) => ARN, 'secretsmanager', 'list-secrets'),
    named('repositories', ({ repositoryName }) => repositoryName, 'ecr', 'describe-repositories'),
    named('UserPools', ({ Id }) => Id, 'cognito-idp', 'list-user-pools', '--max-results', '60'),
    named('logGroups', ({ logGroupName }) => logGroupName, 'logs', 'describe-log-groups'),
    named('agentRuntimes', (one) => one.agentRuntimeId, 'bedrock-agentcore-control', 'list-agent-runtimes'),
    named('Functions', ({ FunctionName }) => FunctionName, 'lambda', 'list-functions'),
    named('Roles', ({ RoleName }) => RoleName, 'iam', 'list-roles'),
  ])
  return new Set(held.flat())
}

/** The installation agent signs in as its skill does: with the password and the TOTP of its secret, in a file. */
async function agentSignsIn({ aws, outputs, resources, work }, namespace, stack) {
  const [{ CognitoUserPoolId: UserPoolId }, platform] = await Promise.all([outputs(stack), resources(stack)])
  const [, ClientId] = Object.entries(platform).find(([id]) => /^UserPoolInstallationAgent/.test(id))
  const { SecretString } = await aws(
    'secretsmanager',
    'get-secret-value',
    '--secret-id',
    platform.InstallationAgentPassword
  )
  const secret = JSON.parse(SecretString)
  const USERNAME = agentOf(namespace)
  const call = (action, input) => {
    const path = join(mkdtempSync(join(work, 'sign-in-')), 'input.json')
    writeFileSync(path, JSON.stringify({ UserPoolId, ClientId, ...input }), { mode: 0o600 })
    return aws('cognito-idp', action, '--cli-input-json', `file://${path}`)
  }
  const started = await call('admin-initiate-auth', {
    AuthFlow: 'ADMIN_USER_PASSWORD_AUTH',
    AuthParameters: { USERNAME, PASSWORD: secret.password },
  })
  requireValue(
    started.ChallengeName === 'SOFTWARE_TOKEN_MFA',
    `The password alone answered ${started.ChallengeName ?? 'tokens'} instead of asking for the authenticator code`
  )
  const answered = await call('admin-respond-to-auth-challenge', {
    ChallengeName: 'SOFTWARE_TOKEN_MFA',
    Session: started.Session,
    ChallengeResponses: { USERNAME, SOFTWARE_TOKEN_MFA_CODE: totp(secret.totp) },
  })
  requireValue(answered.AuthenticationResult?.IdToken, 'The authenticator code gave no ID token')
}

/** Keep the agent's user when an update turns the agent off, which the emulator cannot delete (STAND_INS). */
const keepAgentUser = (label, template) => {
  if (label === 'platform') template.Resources.InstallationAgentBootstrap.DeletionPolicy = 'Retain'
}

const setAlarmState = ({ aws }, name, state) => {
  const why = ['--state-value', state, '--state-reason', 'test']
  return aws('cloudwatch', 'set-alarm-state', '--alarm-name', name, ...why)
}

const scenarios = {}

scenarios['first installation'] = {
  /** Neither CDK environment nor shared observability exists. */
  bare: true,
  async run({ account, tree, check, need }) {
    const { aws } = account
    const stacks = tree.stackNames(tree.DEFAULT_NAMESPACE)
    const deploy = (argv, { change, ...options } = {}) =>
      account.deploy(tree, argv, {
        ...options,
        change: (label, template) => {
          keepAgentUser(label, template)
          change?.(label, template)
        },
      })
    const schedule = async () =>
      (await aws('scheduler', 'get-schedule', '--name', 'milo-dispatch', '--group-name', 'milo')).State

    const given = ['--operator', OPERATOR, '--agent', 'enabled', '--source-roles', SOURCE_ROLES.join()]
    await need('one command installs into an empty account', async () =>
      // The CDK environments it makes need more than the permissions of a deployment.
      succeeded(await deploy(given, { administrator: true }))
    )
    await check('every connection works', () => connected(account, tree))
    await check('each role may do what its code does, and not what the contract forbids it', async () =>
      checkRoles(
        account,
        await installationRoles({
          account,
          tree,
          accountId: EMULATOR_ACCOUNT,
          sourceRoles: SOURCE_ROLES,
        })
      )
    )
    await check(
      "the first operator's temporary password is a SecureString and the user must change it",
      async () => {
        const { Parameter } = await aws('ssm', 'get-parameter', '--name', '/milo/operator/initial-password')
        requireValue(Parameter.Type === 'SecureString', `The password is a ${Parameter.Type}`)
        const { CognitoUserPoolId: pool } = await account.outputs(stacks.platform)
        const user = await aws(
          'cognito-idp',
          'admin-get-user',
          '--user-pool-id',
          pool,
          '--username',
          OPERATOR
        )
        requireValue(user.UserStatus === 'FORCE_CHANGE_PASSWORD', `The user is ${user.UserStatus}`)
      }
    )
    await check('the installation agent signs in with its password and authenticator code', () =>
      agentSignsIn(account, tree.DEFAULT_NAMESPACE, stacks.platform)
    )
    const installed = await stateOf(account, tree)
    await check('the same command again builds nothing and changes no stack', async () => {
      const again = await deploy(given)
      succeeded(again)
      requireValue(again.builds.length === 0, `It built ${JSON.stringify(again.builds)}`)
      for (const [name] of stacksOf(account, tree))
        requireValue(again.output.includes(`${name}: no changes`), `${name} changed:\n${again.output}`)
    })
    await check(
      'a change that would replace the canonical table is refused before anything runs',
      async () => {
        const change = (label, template) => {
          if (label !== 'foundation') return
          for (const { Type, Properties } of Object.values(template.Resources))
            if (Type === 'AWS::DynamoDB::Table') Properties.TableName = 'another-canonical-table'
        }
        refused(await deploy([], { change }), /would lose retained data/)
        requireValue(same(await stateOf(account, tree), installed), 'The refused deployment changed a stack')
      }
    )
    await check('pausing stops the schedule, and a later deployment keeps every option', async () => {
      const options = ['--dispatch', 'disabled', '--agent', 'disabled', '--concurrency', '3']
      succeeded(await deploy(options))
      const kept = await deploy([])
      succeeded(kept)
      requireValue(
        kept.output.includes(`${stacks.platform}: no changes`),
        `Platform changed:\n${kept.output}`
      )
      requireValue((await schedule()) === 'DISABLED', 'The dispatcher schedule still runs')
      const { Concurrency, SourceRoleArns } = await account.parameters(stacks.platform)
      requireValue(Concurrency === '3', `Concurrency is ${Concurrency}`)
      requireValue(SourceRoleArns === SOURCE_ROLES.join(), `The source roles are ${SourceRoleArns}`)
      const agent = Object.keys(await account.resources(stacks.platform)).filter((id) =>
        /InstallationAgent/.test(id)
      )
      requireValue(agent.length === 0, `The disabled installation agent left ${agent.join(', ')}`)
      succeeded(await deploy(['--dispatch', 'enabled']))
      requireValue((await schedule()) === 'ENABLED', 'The dispatcher schedule did not start again')
    })
    await check(
      'a table restored to a point in time takes the place of the canonical one, which stays',
      async () => {
        const { CanonicalTableName: original, CanonicalTableArn: replaced } = await account.outputs(
          stacks.foundation
        )
        const restored = 'restored-canonical-table'
        await aws(
          'dynamodb',
          'restore-table-to-point-in-time',
          '--source-table-name',
          original,
          '--target-table-name',
          restored,
          '--use-latest-restorable-time'
        )
        await aws('dynamodb', 'wait', 'table-exists', '--table-name', restored)
        // A restored table has neither protection, and the command names what is missing.
        refused(await deploy(['--canonical-table', restored]), /deletion protection off/)
        await aws('dynamodb', 'update-table', '--table-name', restored, '--deletion-protection-enabled')
        refused(await deploy(['--canonical-table', restored]), /point-in-time recovery off/)
        await aws(
          'dynamodb',
          'update-continuous-backups',
          '--table-name',
          restored,
          '--point-in-time-recovery-specification',
          'PointInTimeRecoveryEnabled=true'
        )
        succeeded(await deploy(['--canonical-table', restored]))
        // The next deployment keeps it without the option.
        const later = await deploy([])
        succeeded(later)
        for (const name of [stacks.foundation, stacks.platform])
          requireValue(later.output.includes(`${name}: no changes`), `${name} changed:\n${later.output}`)
        const foundation = await account.outputs(stacks.foundation)
        requireValue(
          foundation.CanonicalTableName === restored,
          `The installation uses ${foundation.CanonicalTableName}`
        )
        await checkRoles(account, canonicalRoles(foundation, replaced))
        requireValue(
          (await aws('dynamodb', 'describe-table', '--table-name', original)).Table.DeletionProtectionEnabled,
          'The original table lost its protection'
        )
        await connected(account, tree)
      }
    )
  },
}

scenarios.update = {
  async run({ account, tree, previous, check, need }) {
    const { aws, find } = account
    const { platform, foundation } = tree.stackNames(tree.DEFAULT_NAMESPACE)
    const from = previous.revision.slice(0, 7)
    const alarm = `${tree.DEFAULT_NAMESPACE}-dispatcher-errors`
    /** The alarm is in ALARM at every read: CloudWatch evaluates it again and would find nothing wrong. */
    const calling = async (service, action) => {
      if (action === 'describe-alarms') await setAlarmState(account, alarm, 'ALARM')
    }
    const concurrency = async () => (await account.parameters(platform)).Concurrency
    /** What an update must leave as it is: the address, the data and who can sign in. */
    const kept = async () => {
      const [outputs, data] = await Promise.all([account.outputs(platform), account.outputs(foundation)])
      const names = ['PublicUrl', 'WebBucket', 'CodeRuntimeArn', 'CognitoUserPoolId', 'CognitoClientId']
      return {
        platform: pick(outputs, names),
        operator: await operatorOf(account, platform, outputs.CognitoUserPoolId),
        data: pick(data, DATA),
      }
    }

    await check(`${from} could still read its records after a rollback`, async () => {
      // `cloud:deploy` refuses this for commits, which the working tree is not (STAND_INS).
      const diff = ['diff', '--name-only', '--relative', previous.revision]
      const paths = (await command('git', diff, { errors: true })).split('\n').filter(Boolean)
      const breaks = recordBreaks({
        revision: tree.revision,
        deployed: Object.fromEntries(Object.keys(COMPONENT_INPUTS).map((one) => [one, previous.revision])),
        changed: () => paths,
        show: (commit, path) => {
          const file = join(commit === tree.revision ? tree.root : previous.root, path)
          return existsSync(file) ? readFileSync(file, 'utf8') : null
        },
      })
      requireValue(breaks.length === 0, breaks.join('\n'))
    })
    await need(`${from} installs`, async () =>
      succeeded(await account.deploy(previous, ['--operator', OPERATOR], { administrator: true }))
    )
    const [before, served] = [await kept(), await serving(account, tree)]
    const object = ['--bucket', before.data.ArtifactBucket, '--key', 'canonical/kept']
    const artifact = join(account.work, 'kept')
    writeFileSync(artifact, 'kept')
    await aws('s3api', 'put-object', ...object, '--body', artifact)

    await need(`the working tree updates an installation of ${from}`, async () =>
      succeeded(await account.deploy(tree))
    )
    await check('the address, the data, the users and the Code Runtime stay', async () => {
      const after = await kept()
      requireValue(same(after, before), `${JSON.stringify(before)}\nbecame ${JSON.stringify(after)}`)
      requireValue(await find('s3api', 'head-object', ...object), 'The artifact is gone')
    })
    await check('every function serves the working tree', async () => {
      for (const [name, release] of Object.entries(await serving(account, tree)))
        requireValue(
          release !== served[name] && release.includes(tree.revision),
          `${name} serves ${release} after ${served[name]}`
        )
    })
    await check('every connection of the updated installation works', () => connected(account, tree))
    await check('an alarm in ALARM stops an update before it starts', async () => {
      const stopped = await account.deploy(tree, ['--concurrency', '11'], { calling })
      refused(stopped, new RegExp(`${alarm} is already in ALARM`))
      requireValue((await concurrency()) === '10', 'The stopped update changed Platform')
      const forcing = ['--concurrency', '12', '--no-rollback-triggers']
      const forced = await account.deploy(tree, forcing, { calling })
      succeeded(forced)
      requireValue(
        forced.output.includes(`rollback alarms in ALARM before it: ${alarm}`),
        'The deployment without rollback triggers does not name the alarm'
      )
      requireValue((await concurrency()) === '12', 'The deployment without rollback triggers changed nothing')
    })
  },
}

scenarios.rollback = {
  async run({ account, tree, previous, check, need, skip }) {
    const { platform, foundation } = tree.stackNames(tree.DEFAULT_NAMESPACE)
    const from = previous.revision.slice(0, 7)
    const alarm = `${tree.DEFAULT_NAMESPACE}-dispatcher-errors`
    await need(`${from} installs`, async () =>
      succeeded(await account.deploy(previous, ['--operator', OPERATOR], { administrator: true }))
    )
    const state = async () => {
      const outputs = await account.outputs(platform)
      return {
        // A version's number may only grow, as the Code Runtime's does when its earlier release is put back.
        outputs: Object.fromEntries(Object.entries(outputs).filter(([name]) => !name.endsWith('Version'))),
        parameters: await account.parameters(platform),
        serving: await serving(account, tree),
        operator: await operatorOf(account, platform, outputs.CognitoUserPoolId),
        data: pick(await account.outputs(foundation), DATA),
      }
    }
    const [before, installed] = [await state(), Object.entries(await account.resources(platform))]
    // The log groups the working tree no longer has (STAND_INS).
    let gone = []
    const rolled = await account.deploy(tree, [], {
      monitoring: 1,
      change: (label, template) => {
        if (label !== 'platform') return
        gone = installed.filter(([id, name]) => /^\/aws\//.test(name) && !template.Resources[id])
        requireValue(gone.length === 0, 'Not run')
      },
      during: async () => {
        const { StackStatus } = await account.stack(platform)
        if (/^UPDATE_/.test(StackStatus)) await setAlarmState(account, alarm, 'ALARM')
      },
    })
    const what = 'an alarm during the update to the working tree rolls it back, and the command says why'
    if (gone.length) {
      skip(
        what,
        `the emulator cannot roll back an update that drops ${gone.map(([, name]) => name).join(', ')}`
      )
      return
    }
    await check(what, async () => {
      // The reason is CloudFormation's own, whether or not the alarm is back to OK by the time it is read.
      refused(rolled, new RegExp(`rolled back to its previous deployment.*CloudFormation: .*${alarm}`))
      const { StackStatus } = await account.stack(platform)
      requireValue(StackStatus === 'UPDATE_ROLLBACK_COMPLETE', `Platform is ${StackStatus}`)
    })
    await check(`the installation is the one of ${from} again, with its options and its data`, async () => {
      const after = await state()
      for (const [part, was] of Object.entries(before))
        requireValue(
          same(after[part], was),
          `The ${part}: ${JSON.stringify(was)}\nbecame ${JSON.stringify(after[part])}`
        )
    })
  },
}

scenarios['two installations and removal'] = {
  async run({ account, tree, check, need }) {
    const { aws, find } = account
    const other = 'team-a'
    const exists = async ([name, region]) =>
      Boolean(await find('cloudformation', 'describe-stacks', '--stack-name', name, '--region', region))
    /** What the installations of a Region share: one made it, or another application, and each uses it. */
    const settings = async () => ({
      spans: await aws('xray', 'get-trace-segment-destination'),
      indexing: await aws('xray', 'get-indexing-rules'),
      spansLogs: (
        await aws('logs', 'describe-log-groups', '--log-group-name-prefix', 'aws/spans')
      ).logGroups.map(({ logGroupName, retentionInDays }) => ({ logGroupName, retentionInDays })),
      environments: await Promise.all(
        [account.region, 'us-east-1'].map((region) => account.stack('CDKToolkit', region))
      ),
    })

    await need('two namespaces install into one account', async () => {
      succeeded(await account.deploy(tree, ['--operator', OPERATOR, '--agent', 'enabled']))
      succeeded(await account.deploy(tree, ['--namespace', other, '--operator', OPERATOR]))
    })
    for (const namespace of [tree.DEFAULT_NAMESPACE, other])
      await check(`every connection of ${namespace} works beside the other`, () =>
        connected(account, tree, namespace)
      )
    const [neighbour, shared] = [await stateOf(account, tree, other), await settings()]
    const recorded = (await stateOf(account, tree)).flatMap(({ resources }) => Object.values(resources))
    /** What the account still holds of the removed installation, whatever the command says of it. */
    const kept = async () => {
      const held = await inventory(account)
      return recorded.filter((id) => held.has(id))
    }
    const { CognitoUserPoolId: pool } = await account.outputs(
      tree.stackNames(tree.DEFAULT_NAMESPACE).platform
    )
    const agent = () =>
      find(
        'cognito-idp',
        'admin-get-user',
        '--user-pool-id',
        pool,
        '--username',
        agentOf(tree.DEFAULT_NAMESPACE)
      )
    let retained = []
    await need('removal deletes the stacks, and lists and keeps the data', async () => {
      requireValue(await agent(), 'The installation has no user for its agent')
      const removal = await account.destroy(tree)
      succeeded(removal)
      const deletion = removal.exchanges.find(
        ({ name, event }) => /InstallationAgentBootstrap/.test(name) && event.RequestType === 'Delete'
      )
      requireValue(
        deletion && !deletion.failed && !(await agent()),
        "The agent's user was not deleted by its step"
      )
      for (const stack of stacksOf(account, tree))
        requireValue(!(await exists(stack)), `${stack[0]} still exists`)
      retained = removal.left
      const types = new Set(retained.map((resource) => resource.type))
      for (const type of ['DynamoDB::Table', 'S3::Bucket', 'SecretsManager::Secret', 'ECR::Repository'])
        requireValue(types.has(`AWS::${type}`), `The removal kept no ${type}`)
      const left = await kept()
      for (const id of left) requireValue(removal.output.includes(id), `The list lacks ${id}`)
      for (const { physicalId, type } of retained)
        requireValue(
          // A version is gone once its function is; the command asks for each.
          left.includes(physicalId) || type === 'AWS::Lambda::Version',
          `The list has ${physicalId}, which is not there`
        )
    })
    await check('data deletion needs the namespace typed again', async () => {
      refused(await account.destroy(tree, ['--delete-data', '--confirm', other]), /not confirmed/)
      const table = retained.find((resource) => resource.type === 'AWS::DynamoDB::Table').physicalId
      requireValue(await find('dynamodb', 'describe-table', '--table-name', table), `${table} is gone`)
    })
    await need('confirmed data deletion leaves only what the telemetry space reads with', async () => {
      const removal = await account.destroy(tree, ['--delete-data', '--confirm', tree.DEFAULT_NAMESPACE])
      succeeded(removal)
      const left = removal.left.map((resource) => `${resource.type} ${resource.logicalId}`)
      requireValue(
        left.length === 1 && /^AWS::IAM::Role OmniDataAccess/.test(left[0]),
        `It left ${left.join(', ') || 'nothing'}`
      )
      requireValue(same(await kept(), [removal.left[0].physicalId]), `It left ${(await kept()).join(', ')}`)
    })
    await check('the other installation and the shared resources are unchanged', async () => {
      requireValue(same(await stateOf(account, tree, other), neighbour), `${other} changed`)
      requireValue(same(await settings(), shared), 'A shared resource changed')
      const stacks = tree.stackNames(other)
      const templates = {}
      for (const role of ['foundation', 'platform'])
        templates[role] = (
          await aws('cloudformation', 'get-template', '--stack-name', stacks[role])
        ).TemplateBody
      // The step of the other installation finds the Omni domain and space the removed one made.
      await Promise.all([
        connected(account, tree, other),
        sharedObservability({ aws, work: account.work, stacks, templates }),
      ])
    })
    await check(
      'the namespace installs again, and after an interruption the command continues it',
      async () => {
        const { platform } = tree.stackNames(tree.DEFAULT_NAMESPACE)
        const calling = (service, action, ...rest) => {
          if (action === 'execute-change-set' && rest.includes(platform)) throw new Error('interrupted')
        }
        refused(await account.deploy(tree, ['--operator', OPERATOR], { calling }), /^interrupted$/)
        const { StackStatus } = await account.stack(platform)
        requireValue(StackStatus === 'REVIEW_IN_PROGRESS', `Platform is ${StackStatus}`)
        succeeded(await account.deploy(tree, ['--operator', OPERATOR]))
        await connected(account, tree)
      }
    )
  },
}

scenarios['development CI'] = {
  async run({ account, check, need }) {
    const { aws, find, env, region, work } = account
    const repository = 'milo'
    const assembly = join(mkdtempSync(join(work, 'assembly-')), CI_ASSEMBLY)
    const deploy = async () => {
      const printed = []
      const answer = await ciDeploy(['--repository', repository], {
        clients: () => clients(env),
        run: (program, args, options = {}) =>
          command(
            program,
            args.map((part, index) => (args[index - 1] === '--app' ? assembly : part)),
            { ...options, capture: true, errors: true, env: { ...options.env, ...env, CDK_OUTDIR: assembly } }
          ),
        env: { AWS_REGION: region },
        wait: () => pause(1000),
        write: (text) => printed.push(text),
      }).then(
        (result) => ({ ...result, error: null }),
        (error) => ({ error })
      )
      return { ...answer, output: printed.join('') }
    }
    const builds = async (project) =>
      (await aws('codebuild', 'list-builds-for-project', '--project-name', project)).ids ?? []
    /** Wait for the builds the `count` events of `act` start, one each. */
    const started = async (project, what, count, act) => {
      const before = await builds(project)
      await act()
      const deadline = Date.now() + 30_000
      for (;;) {
        const fresh = (await builds(project)).filter((id) => !before.includes(id))
        if (fresh.length >= count) return
        requireValue(Date.now() < deadline, `${what} started ${fresh.length} builds instead of ${count}`)
        await pause(500)
      }
    }

    let project
    await need('the CI deploys and creates a missing repository', async () => {
      const first = await deploy()
      succeeded(first)
      project = first.outputs.ProjectName
      requireValue(
        first.create === 'true' &&
          (await find('codecommit', 'get-repository', '--repository-name', repository)),
        'The repository was not created'
      )
    })
    await check('the same command again changes nothing', async () => {
      const again = await deploy()
      succeeded(again)
      requireValue(again.output.includes(`${CI_STACK_NAME}: no changes`), again.output)
    })
    const source = join(work, 'source')
    const at = ['--repository-name', repository]
    const commit = async (branch, parent) => {
      writeFileSync(source, branch)
      const file = ['--file-path', `${branch}.txt`, '--file-content', `fileb://${source}`]
      const after = parent ? ['--parent-commit-id', parent] : []
      return (await aws('codecommit', 'put-file', ...at, '--branch-name', branch, ...file, ...after)).commitId
    }
    let head
    await need('a commit pushed to a branch starts a build', () =>
      started(project, 'The commit', 1, async () => (head = await commit('main')))
    )
    await check('a pull request starts a build', async () => {
      // Both builds of the branch first, so that the one after them is the pull request's.
      await started(project, 'The branch and its commit', 2, async () => {
        await aws('codecommit', 'create-branch', ...at, '--branch-name', 'topic', '--commit-id', head)
        await commit('topic', head)
      })
      const targets = `repositoryName=${repository},sourceReference=topic,destinationReference=main`
      await started(project, 'The pull request', 1, () =>
        aws('codecommit', 'create-pull-request', '--title', 'Topic', '--targets', targets)
      )
    })
  },
}

/** Every scenario by its name. */
export const SCENARIOS = Object.entries(scenarios).map(([name, scenario]) => ({ name, ...scenario }))
