// One command installs or updates a Milo installation from a clean commit:
//   pnpm cloud:deploy [--namespace <name>] [--operator <email>] [--alarm-email <email>] [--space <omni space>]
//     [--emulator <endpoint>] [--source-roles <role ARN,...>] [--provider-origins <https origin,...>]
//     [--concurrency <1-50>] [--session-storage enabled|disabled] [--agent enabled|disabled]
//     [--dispatch enabled|disabled] [--canary-project <project id>|""] [--input-token-price <USD per 1M>|""]
//     [--cached-input-token-price <USD per 1M>|""] [--output-token-price <USD per 1M>|""]
//     [--runtime-hour-price <USD per hour>|""] [--backup-retention-days <days>]
//     [--canonical-cluster <restored DSQL cluster identifier>] [--no-rollback-triggers]
// The namespace (default `milo`) names the installation's stacks and fixed resource names, so installations of
// different namespaces share an account and Region; an update gives the namespace it was installed with, and the
// same MILO_REGION. The command first says whether it updates the namespace's installation in the Region or
// creates a new one, and stops when MILO_REGION is unset and the namespace looks installed in another Region. The
// work model is MILO_MODEL, else the one the deployed installation runs, else the default; the command prints
// which, and a change. It checks that the operating Region serves DSQL, AgentCore Runtime and the model. It then
// deploys Foundation and Edge, builds the changed images and Lambda zips in the account's ARM64 builder, deploys
// Platform with every parameter it can derive, the zips' digests included, initializes the schema and checks the
// Code Runtime. A change set that replaces or deletes retained data stops the command before anything is
// executed. Platform's core alarms are its rollback triggers: CloudFormation rolls a Platform update back when
// one alarms during the update or its monitoring time, and one already in ALARM stops the command first, unless
// `--no-rollback-triggers` deploys Platform without them, as for a fix while an unrelated alarm fires. AWS Backup
// backs the canonical cluster up daily, each backup kept `--backup-retention-days` (35 by default); after a
// restore into a new cluster, `--canonical-cluster` adopts it once the command has checked it, and the cluster the
// installation created is kept. Both are kept by later runs that do not give them. The
// steps live in ./deploy/: rules (pure), shell (AWS and CDK calls), stacks, images, packages and checks.
// `pnpm cloud:destroy` removes an installation.
import { spawnSync } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { ROOT, COMMIT, json, main, requireValue } from './common.mjs'
import { releasePlan } from './release-plan.mjs'
import {
  CANONICAL_CLUSTER,
  DEFAULT_MODEL,
  DEFAULT_REGION,
  stackNames,
} from '../../packages/infra/src/config.ts'
import { initializeSchema, platformCreated, preflightRegion, probeRuntime } from './deploy/checks.mjs'
import { buildImages, prepareImageInputs, unpublishedImages } from './deploy/images.mjs'
import { buildLocalPackages, packageDigests } from './deploy/packages.mjs'
import {
  COMMIT_PARAMETERS,
  EMULATOR_SKIPS,
  PARAMETER_OPTIONS,
  adoptedCluster,
  agentReport,
  canonicalReport,
  deployedModel,
  dispatchReport,
  foundationParameters,
  installationReport,
  noRollbackReport,
  optionParameters,
  outputResource,
  parseArguments,
  platformParameters,
  rollbackAlarmNames,
  rollbackReport,
  requireSettledStacks,
  rollbackTriggers,
  stackParameters,
  templateDefaults,
  templateParameters,
  workModel,
} from './deploy/rules.mjs'
import { clients, command } from './deploy/shell.mjs'
import { stacks } from './deploy/stacks.mjs'

export async function deploy(argv) {
  const args = parseArguments(argv)
  const { namespace } = args
  const names = stackNames(namespace)
  const emulator = args.emulator
  const { env, aws, probe, find, cdk } = clients(emulator)
  const skipped = []
  const started = Date.now()
  const elapsed = () => `+${Math.round((Date.now() - started) / 1000)}s`
  const step = (name) => process.stdout.write(`\n== ${name} (${elapsed()})\n`)
  // cdk.json holds only CDK feature flags; the installation's defaults are the CDK app's own.
  const region = process.env.MILO_REGION || DEFAULT_REGION

  step('Checking the source commit')
  // Only Milo's directory is built, so only its changes count: the repository may hold other projects beside it.
  const status = await command('git', ['status', '--porcelain', '--untracked-files=all', '--', '.'])
  requireValue(
    status.trim() === '',
    'Commit or stash local changes: an installation is built from one clean commit'
  )
  const revision = (await command('git', ['rev-parse', 'HEAD'])).trim()
  requireValue(COMMIT.test(revision), 'HEAD is not a commit')
  const account = (await aws('sts', 'get-caller-identity')).Account
  process.stdout.write(
    `commit ${revision}, account ${account}, region ${region}, namespace ${namespace}${emulator ? `, emulator ${emulator}` : ''}\n`
  )

  // Whether this updates the namespace's installation in the Region or creates one, read before anything is
  // created: only a stack CloudFormation answers does not exist counts as absent, any other failure stops here.
  step('Checking the installation')
  const described = async (name, at) =>
    (await find('cloudformation', 'describe-stacks', '--stack-name', name, '--region', at))?.Stacks?.[0] ??
    null
  const [foundationStack, platformStack, edgeStack] = await Promise.all([
    described(names.foundation, region),
    described(names.platform, region),
    described(names.edge, 'us-east-1'),
  ])
  for (const line of installationReport({
    namespace,
    region,
    explicit: Boolean(process.env.MILO_REGION),
    installed: Boolean(foundationStack || platformStack),
    edge: Boolean(edgeStack),
  }))
    process.stdout.write(line + '\n')
  // A stack another deployment or a removal is still changing stops the command before anything is built, and
  // Platform is read again just before it deploys, since a build takes minutes.
  requireSettledStacks([
    { name: names.foundation, region, stack: foundationStack },
    { name: names.edge, region: 'us-east-1', stack: edgeStack },
    { name: names.platform, region, stack: platformStack },
  ])
  // The work model is the installation's choice: MILO_MODEL, else the one the deployed Code Runtime runs, else
  // the CDK app's default. An emulator's Platform has no Code Runtime resource to read it from.
  const stack = stacks({ aws, cdk, revision, elapsed })
  const platformTemplate = platformStack ? await stack.template(names.platform, region) : null
  const { model, report: modelReport } = workModel({
    requested: process.env.MILO_MODEL,
    deployed: deployedModel(platformTemplate),
    installed: Boolean(platformStack) && !emulator,
    fallback: DEFAULT_MODEL,
  })
  for (const line of modelReport) process.stdout.write(line + '\n')
  if (!emulator) {
    step('Checking the operating Region')
    await preflightRegion({ aws: probe, region, model, installed: platformCreated(platformStack) })
  }
  // A cluster to adopt is checked before anything is built or deployed, and its endpoint read from Aurora DSQL.
  let adopted = null
  if (args.canonicalCluster) {
    step('Checking the cluster to adopt')
    adopted = adoptedCluster(
      await find('dsql', 'get-cluster', '--identifier', args.canonicalCluster, '--region', region),
      { identifier: args.canonicalCluster, account, region }
    )
    process.stdout.write(`adopting ${adopted.identifier} (${adopted.endpoint}) as the canonical cluster\n`)
  }
  const dist = resolve(ROOT, 'packages/web/dist')
  // An emulator's Lambda has no AWS CLI layer for the stack's console publication; the command uploads it.
  const context = [
    '-c',
    `milo:namespace=${namespace}`,
    '-c',
    `milo:region=${region}`,
    '-c',
    `milo:model=${model}`,
    ...(emulator ? ['-c', 'milo:emulator=true'] : ['-c', `milo:web=${dist}`]),
  ]
  if (emulator)
    skipped.push(
      ['observability', EMULATOR_SKIPS.observability],
      ['resources', EMULATOR_SKIPS.resources],
      ['alarms', EMULATOR_SKIPS.alarms]
    )

  step('Planning the release')
  const deployedParameters = stackParameters(platformStack)
  const deployed = Object.fromEntries(
    Object.entries(COMMIT_PARAMETERS).map(([component, key]) => [component, deployedParameters?.[key]])
  )
  const changed = (from) => {
    // Relative to Milo's directory and limited to it, which is the layout the planner reads.
    const result = spawnSync('git', ['diff', '--name-only', '--relative', `${from}..${revision}`], {
      cwd: ROOT,
      encoding: 'utf8',
    })
    return result.status === 0 ? result.stdout.split('\n').filter(Boolean) : null
  }
  const plan = releasePlan({ revision, deployed, changed })
  const building = (plan.images.length > 0 || plan.zips.length > 0) && !emulator
  if (emulator && plan.images.length) skipped.push(['images', EMULATOR_SKIPS.images])
  if (emulator && plan.zips.length) skipped.push(['zip builder', EMULATOR_SKIPS.zips])
  process.stdout.write(`images to build: ${plan.images.join(', ') || 'none'}\n`)
  process.stdout.write(`Lambda zips to build: ${plan.zips.join(', ') || 'none'}\n`)

  // The image inputs depend only on the commit, so they are prepared while the console builds.
  const work = mkdtempSync(join(tmpdir(), 'milo-release-'))
  const inputs = building ? prepareImageInputs({ work, revision, images: plan.images }) : Promise.resolve()
  inputs.catch(() => {})
  try {
    step('Building the console and preparing the CDK environments')
    await Promise.all([
      // The console imports the workspace packages through their built exports, which a fresh checkout lacks.
      command('pnpm', ['exec', 'tsc', '-b', 'packages/core', 'packages/runner'], { capture: false }).then(
        () => command('pnpm', ['--filter', '@milo/web', 'build'], { capture: false })
      ),
      ...[region, 'us-east-1'].map((target) =>
        aws('cloudformation', 'describe-stacks', '--stack-name', 'CDKToolkit', '--region', target).catch(() =>
          cdk('bootstrap', `aws://${account}/${target}`, ...context)
        )
      ),
    ])
    // The app is synthesized once; every stack deploys from that one assembly.
    await cdk('synth', '--quiet', ...context)
    const template = json(join(ROOT, 'packages/infra/cdk.out', `${names.platform}.template.json`))
    // Platform's rollback triggers are the core alarms that exist; one already in ALARM stops the release here,
    // before anything is deployed, and again just before Platform, since a build takes minutes.
    // `--no-rollback-triggers` skips both checks and deploys Platform without triggers.
    const alarmNames = emulator ? [] : rollbackAlarmNames(template)
    const describeAlarms = async () =>
      alarmNames.length
        ? (await aws('cloudwatch', 'describe-alarms', '--alarm-names', ...alarmNames, '--region', region))
            .MetricAlarms
        : []
    const triggers = async () =>
      args.noRollbackTriggers ? [] : rollbackTriggers(alarmNames, await describeAlarms())
    if (emulator) skipped.push(['rollback triggers', EMULATOR_SKIPS.rollbackTriggers])
    else await triggers()

    // Edge, the CloudFront web ACL in us-east-1, is independent of the images; Foundation holds the builder, so
    // the build follows it. Both deploy before Platform, whose distribution uses the web ACL.
    step('Deploying Foundation and Edge, building images')
    await Promise.all([
      (async () => {
        await stack.deploy(names.foundation, region, foundationParameters(args, adopted))
        if (!building) return
        const foundation = await stack.outputs(names.foundation, region)
        await inputs
        const images = await unpublishedImages({ find, foundation, region, revision, images: plan.images })
        for (const component of plan.images.filter((image) => !images.includes(image)))
          process.stdout.write(`${component} image already published for ${revision.slice(0, 7)}; kept\n`)
        if (images.length === 0 && plan.zips.length === 0) return
        await buildImages({ aws, foundation, region, work, revision, images, zips: plan.zips, elapsed })
      })(),
      stack.deploy(names.edge, 'us-east-1'),
    ])

    step('Deploying Platform')
    requireSettledStacks(
      [{ name: names.platform, region, stack: await described(names.platform, region) }],
      'Foundation and Edge are deployed and the images built for this commit are kept for the next run; ' +
        'Platform was not changed.'
    )
    // Both are read at once; Edge's failure is reported first, as when they were read one after the other.
    const reads = await Promise.allSettled([
      stack.outputs(names.edge, 'us-east-1'),
      stack.state(names.foundation, region),
    ])
    for (const read of reads) if (read.status === 'rejected') throw read.reason
    const [edge, { outputs: foundationOutputs, parameters: foundationDeployed }] = reads.map(
      (read) => read.value
    )
    // Each Lambda zip is pinned by the digest S3 checked when the builder stored it.
    const { BuildSourceBucket: bucket } = foundationOutputs
    for (const line of canonicalReport(foundationOutputs, foundationDeployed))
      process.stdout.write(line + '\n')
    const code = emulator
      ? await buildLocalPackages({ aws, bucket, work, revision, zips: plan.zips })
      : await packageDigests({ aws, bucket, region, plan })
    const parameters = platformParameters({
      plan,
      code,
      canonicalEndpoint: foundationOutputs[CANONICAL_CLUSTER.output],
      webAcl: edge.WebAclArn,
      operator: args.operator,
      alarmEmail: args.alarmEmail,
      options: optionParameters(args),
      deployed: deployedParameters,
      defaults: templateDefaults(template),
      declared: templateParameters(template),
    })
    for (const key of Object.values(PARAMETER_OPTIONS))
      process.stdout.write(`${key}: ${parameters[key] || '(none)'}\n`)
    for (const line of dispatchReport(parameters)) process.stdout.write(line + '\n')
    // A deployment without rollback triggers says so, and which alarms were in ALARM, here and at the end.
    let untriggered = []
    if (emulator) {
      await stack.deploy(names.platform, region, parameters)
      skipped.push(['schema', EMULATOR_SKIPS.schema])
    } else {
      const watched = await triggers()
      if (args.noRollbackTriggers) untriggered = noRollbackReport(alarmNames, await describeAlarms())
      const report = args.noRollbackTriggers ? untriggered : rollbackReport(watched, alarmNames)
      for (const line of report) process.stdout.write(line + '\n')
      // The new functions serve as soon as their aliases move, before the triggers stop being watched, so the
      // schema is initialized as soon as the update has deployed the new schema function, not after the stack.
      await stack.deploy(names.platform, region, parameters, {
        triggers: watched,
        whenDeployed: {
          resource: outputResource(template, 'SchemaMigrationAliasArn'),
          run: async (alias) => {
            await initializeSchema({ aws, alias, region, revision })
            process.stdout.write(`schema: initialized (${elapsed()})\n`)
          },
        },
      })
    }
    const platform = await stack.outputs(names.platform, region)
    if (emulator)
      await aws('s3', 'sync', dist, `s3://${platform.WebBucket}`, '--delete', '--only-show-errors')

    step('Checking the Code Runtime')
    if (emulator) skipped.push(['probe', EMULATOR_SKIPS.probe])
    else
      await probeRuntime({
        env,
        platform,
        region,
        revision,
        expectedRevision: plan.parameters.RuntimeSourceCommit,
      })

    step('Done')
    process.stdout.write(`console: ${platform.PublicUrl}\n`)
    const foundation = await stack.outputs(names.foundation, region)
    if (foundation.ApiRoleArn && foundation.WorkerRoleArn)
      process.stdout.write(
        `CodeCommit source roles (--source-roles) must trust: ${foundation.ApiRoleArn} ${foundation.WorkerRoleArn}\n`
      )
    if (args.operator)
      process.stdout.write(
        `operator ${args.operator}: temporary password in SecureString /${namespace}/operator/initial-password (${region}), unless the user already existed; the first sign-in sets a new password and registers an authenticator app (TOTP)\n`
      )
    for (const line of agentReport(platform, region)) process.stdout.write(line + '\n')
    if (args.alarmEmail)
      process.stdout.write(
        `alarms: notifications go to ${args.alarmEmail} once it confirms the subscription email from Amazon SNS\n`
      )
    for (const line of untriggered) process.stdout.write(line + '\n')
    for (const line of dispatchReport(parameters)) process.stdout.write(line + '\n')
    for (const [name, reason] of skipped) process.stdout.write(`skipped ${name}: ${reason}\n`)
    return { skipped }
  } finally {
    rmSync(work, { recursive: true, force: true })
  }
}

main(import.meta.url, deploy)
