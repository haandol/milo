// One command installs or updates a Milo installation from a clean commit:
//   bun run cloud:deploy [--namespace <name>] [--operator <email>] [--alarm-email <email>] [--space <omni space>]
//     [--source-roles <role ARN,...>] [--provider-origins <https origin,...>]
//     [--concurrency <1-50>] [--session-storage enabled|disabled] [--agent enabled|disabled]
//     [--dispatch enabled|disabled] [--canary-project <project id>|""] [--input-token-price <USD per 1M>|""]
//     [--cached-input-token-price <USD per 1M>|""] [--output-token-price <USD per 1M>|""]
//     [--runtime-hour-price <USD per hour>|""] [--backup-retention-days <days>]
//     [--canonical-table <restored DynamoDB table name>] [--no-rollback-triggers]
// The namespace (default `milo`) names the installation's stacks and fixed resource names, so installations of
// different namespaces share an account and Region; an update gives the namespace it was installed with, and the
// same MILO_REGION. The command first says whether it updates the namespace's installation in the Region or
// creates a new one, and stops when MILO_REGION is unset and the namespace looks installed in another Region. The
// work model is MILO_MODEL, else the one the deployed installation runs, else the default; the command prints
// which, and a change. It checks that the operating Region serves DynamoDB, AgentCore Runtime and the model. It then
// deploys Foundation and Edge, builds the changed images and Lambda zips in the account's ARM64 builder, deploys
// Platform with every parameter it can derive, the zips' digests included, and checks the
// Code Runtime. A change set that replaces or deletes retained data stops the command before anything is
// executed. Platform's core alarms are its rollback triggers: CloudFormation rolls a Platform update back when
// one alarms during the update or its monitoring time, and one already in ALARM stops the command first, unless
// `--no-rollback-triggers` deploys Platform without them, as for a fix while an unrelated alarm fires. The
// canonical table can be restored to any point in time of the last `--backup-retention-days` (35 by default);
// after a restore into a new table, `--canonical-table` adopts it once the command has checked it, and the table
// the installation created is kept. Both are kept by later runs that do not give them. The
// steps live in ./deploy/: rules (pure), shell (AWS and CDK calls), stacks, images, packages and checks.
// `bun run cloud:destroy` removes an installation.
import { spawnSync } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { ROOT, COMMIT, json, main, requireValue } from './common.mjs'
import { recordBreaks, releasePlan } from './release-plan.mjs'
import {
  CANONICAL_TABLE,
  DEFAULT_MODEL,
  DEFAULT_REGION,
  stackNames,
} from '../../packages/infra/src/config.ts'
import { ensureCdkEnvironment, preflightRegion, probeRuntime, stackCreated } from './deploy/checks.mjs'
import { buildImages, prepareImageInputs, unpublishedImages } from './deploy/images.mjs'
import { packageDigests, unpublishedZips } from './deploy/packages.mjs'
import {
  COMMIT_PARAMETERS,
  PARAMETER_OPTIONS,
  adoptedTable,
  agentReport,
  canonicalReport,
  deployedModel,
  dispatchReport,
  foundationParameters,
  installationReport,
  noRollbackReport,
  optionParameters,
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
import { stacks, templateOf } from './deploy/stacks.mjs'

/**
 * Installs or updates the installation `argv` names. Tests replace the AWS and CDK calls, the programs it runs, the
 * preparation of the build inputs, the reader of the synthesized template, its waits and its output.
 */
export async function deploy(
  argv,
  {
    makeClients = clients,
    run = command,
    prepare = prepareImageInputs,
    read = json,
    wait,
    write = (text) => process.stdout.write(text),
  } = {}
) {
  const args = parseArguments(argv)
  const { namespace } = args
  const names = stackNames(namespace)
  const { env, aws, probe, find, cdk } = makeClients()
  const started = Date.now()
  const elapsed = () => `+${Math.round((Date.now() - started) / 1000)}s`
  const step = (name) => write(`\n== ${name} (${elapsed()})\n`)
  // cdk.json holds only CDK feature flags; the installation's defaults are the CDK app's own.
  const region = process.env.MILO_REGION || DEFAULT_REGION

  step('Checking the source commit')
  // Only Milo's directory is built, so only its changes count: the repository may hold other projects beside it.
  const status = await run('git', ['status', '--porcelain', '--untracked-files=all', '--', '.'])
  requireValue(
    status.trim() === '',
    'Commit or stash local changes: an installation is built from one clean commit'
  )
  const revision = (await run('git', ['rev-parse', 'HEAD'])).trim()
  requireValue(COMMIT.test(revision), 'HEAD is not a commit')
  const account = (await aws('sts', 'get-caller-identity')).Account
  write(`commit ${revision}, account ${account}, region ${region}, namespace ${namespace}\n`)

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
    write(line + '\n')
  // A stack another deployment or a removal is still changing stops the command before anything is built, and
  // Platform is read again just before it deploys, since a build takes minutes.
  requireSettledStacks([
    { name: names.foundation, region, stack: foundationStack },
    { name: names.edge, region: 'us-east-1', stack: edgeStack },
    { name: names.platform, region, stack: platformStack },
  ])
  // The work model is the installation's choice: MILO_MODEL, else the one the deployed Code Runtime runs, else
  // the CDK app's default.
  const stack = stacks({ aws, cdk, revision, elapsed, write, ...(wait ? { wait } : {}) })
  const platformTemplate = platformStack ? await templateOf(aws, names.platform, region) : null
  const { model, report: modelReport } = workModel({
    requested: process.env.MILO_MODEL,
    deployed: deployedModel(platformTemplate),
    installed: stackCreated(platformStack),
    fallback: DEFAULT_MODEL,
  })
  for (const line of modelReport) write(line + '\n')
  step('Checking the operating Region')
  await preflightRegion({ aws: probe, region, model, installed: stackCreated(platformStack) })
  // A table to adopt is checked before anything is built or deployed.
  let adopted = null
  if (args.canonicalTable) {
    step('Checking the table to adopt')
    const table = ['--table-name', args.canonicalTable, '--region', region]
    const described = await find('dynamodb', 'describe-table', ...table)
    const backups = described && (await find('dynamodb', 'describe-continuous-backups', ...table))
    adopted = adoptedTable({ described, backups }, { name: args.canonicalTable, account, region })
    write(`adopting ${adopted} as the canonical table\n`)
  }
  const context = [
    '-c',
    `milo:namespace=${namespace}`,
    '-c',
    `milo:region=${region}`,
    '-c',
    `milo:model=${model}`,
  ]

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
  const show = (commit, path) => {
    const result = spawnSync('git', ['show', `${commit}:./${path}`], { cwd: ROOT, encoding: 'utf8' })
    return result.status === 0 ? result.stdout : null
  }
  const breaks = recordBreaks({ revision, deployed, changed, show })
  requireValue(
    breaks.length === 0,
    `The deployed release could not read this release's records after a rollback, so nothing was deployed. ` +
      `Deploy a release that writes the field as optional first:\n${breaks.join('\n')}`
  )
  const plan = releasePlan({ revision, deployed, changed })
  const building = plan.images.length > 0 || plan.zips.length > 0
  write(`images to build: ${plan.images.join(', ') || 'none'}\n`)
  write(`Lambda zips to build: ${plan.zips.join(', ') || 'none'}\n`)

  // The image inputs depend only on the commit, so they are prepared while the CDK environments are.
  const work = mkdtempSync(join(tmpdir(), 'milo-release-'))
  const inputs = building ? prepare({ work, revision, images: plan.images }) : Promise.resolve()
  inputs.catch(() => {})
  try {
    step('Preparing the CDK environments')
    // The app is synthesized once; the environments and every stack come from that one assembly.
    await cdk('synth', '--quiet', ...context)
    await Promise.all(
      [...new Set([region, 'us-east-1'])].map((target) =>
        ensureCdkEnvironment({ find, cdk, account, region: target })
      )
    )
    const template = read(join(ROOT, 'packages/infra/cdk.out', `${names.platform}.template.json`))
    // Platform's rollback triggers are the core alarms that exist; one already in ALARM stops the release here,
    // before anything is deployed, and again just before Platform, since a build takes minutes.
    // `--no-rollback-triggers` skips both checks and deploys Platform without triggers.
    const alarmNames = rollbackAlarmNames(template)
    const describeAlarms = async () =>
      alarmNames.length
        ? (await aws('cloudwatch', 'describe-alarms', '--alarm-names', ...alarmNames, '--region', region))
            .MetricAlarms
        : []
    const triggers = async () =>
      args.noRollbackTriggers ? [] : rollbackTriggers(alarmNames, await describeAlarms())
    await triggers()

    // Edge, the CloudFront web ACL in us-east-1, is independent of the images; Foundation holds the builder, so
    // the build follows it. Both deploy before Platform, whose distribution uses the web ACL.
    step('Deploying Foundation and Edge, building images')
    await Promise.all([
      (async () => {
        await stack.deploy(names.foundation, region, foundationParameters(args, adopted))
        if (!building) return
        const foundation = await stack.outputs(names.foundation, region)
        await inputs
        const bucket = foundation.BuildSourceBucket
        const [images, zips] = await Promise.all([
          unpublishedImages({ find, foundation, region, revision, images: plan.images }),
          unpublishedZips({ find, bucket, region, revision, zips: plan.zips }),
        ])
        for (const component of plan.images.filter((image) => !images.includes(image)))
          write(`${component} image already published for ${revision.slice(0, 7)}; kept\n`)
        for (const component of plan.zips.filter((zip) => !zips.includes(zip)))
          write(`${component} zip already stored for ${revision.slice(0, 7)}; kept\n`)
        if (images.length === 0 && zips.length === 0) return
        await buildImages({ aws, foundation, region, work, revision, images, zips, elapsed, write, wait })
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
    for (const line of canonicalReport(foundationOutputs, foundationDeployed)) write(line + '\n')
    const code = await packageDigests({ find, bucket, region, plan })
    const parameters = platformParameters({
      plan,
      code,
      canonicalTable: foundationOutputs[CANONICAL_TABLE.output],
      webAcl: edge.WebAclArn,
      operator: args.operator,
      alarmEmail: args.alarmEmail,
      options: optionParameters(args),
      deployed: deployedParameters,
      defaults: templateDefaults(template),
      declared: templateParameters(template),
    })
    for (const key of Object.values(PARAMETER_OPTIONS)) write(`${key}: ${parameters[key] || '(none)'}\n`)
    for (const line of dispatchReport(parameters)) write(line + '\n')
    // A deployment without rollback triggers says so, and which alarms were in ALARM, here and at the end.
    const watched = await triggers()
    const untriggered = args.noRollbackTriggers ? noRollbackReport(alarmNames, await describeAlarms()) : []
    const report = args.noRollbackTriggers ? untriggered : rollbackReport(watched, alarmNames)
    for (const line of report) write(line + '\n')
    await stack.deploy(names.platform, region, parameters, { triggers: watched })
    const platform = await stack.outputs(names.platform, region)

    step('Checking the Code Runtime')
    await probeRuntime({
      env,
      platform,
      region,
      revision,
      expectedRevision: plan.parameters.RuntimeSourceCommit,
      run,
    })

    step('Done')
    write(`address: ${platform.PublicUrl}\n`)
    write(
      `management screen: the files you put in the bucket ${platform.WebBucket}, served by the distribution ${platform.DistributionId} (SPEC.md, "Where the screen goes"); this command never changes them\n`
    )
    const foundation = await stack.outputs(names.foundation, region)
    if (foundation.ApiRoleArn && foundation.WorkerRoleArn)
      write(
        `CodeCommit source roles (--source-roles) must trust: ${foundation.ApiRoleArn} ${foundation.WorkerRoleArn}\n`
      )
    if (args.operator)
      write(
        `operator ${args.operator}: temporary password in SecureString /${namespace}/operator/initial-password (${region}), unless the user already existed; the first sign-in sets a new password and registers an authenticator app (TOTP)\n`
      )
    for (const line of agentReport(platform, region)) write(line + '\n')
    if (args.alarmEmail)
      write(
        `alarms: notifications go to ${args.alarmEmail} once it confirms the subscription email from Amazon SNS\n`
      )
    for (const line of untriggered) write(line + '\n')
    for (const line of dispatchReport(parameters)) write(line + '\n')
  } finally {
    rmSync(work, { recursive: true, force: true })
  }
}

main(import.meta.url, (argv) => deploy(argv))
