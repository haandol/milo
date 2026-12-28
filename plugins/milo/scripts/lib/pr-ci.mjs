// The CI Milo waits for before a pull request may merge. CodeCommit: a CodeBuild project that builds the head
// of every pull request — an existing one is reused; with a buildspec and none, the skill creates one with an
// EventBridge trigger; without a buildspec it creates nothing. GitHub: the checks that actually ran on recent
// pull requests. The build environment of the project the skill creates is the operator's (`--ci-*`): a
// repository's buildspec is often written for one environment (an architecture, Docker, variables). The skill
// never attaches pull request builds to another project, whose success may start a deployment.
import { SetupError, missing, sha256 } from './io.mjs'
import { githubReader, recentCheckNames } from './github.mjs'
import { SECRET_SHAPE } from './draft.mjs'

export const BUILDSPECS = ['buildspec.yml', 'buildspec.yaml']
export const PR_EVENTS = ['pullRequestCreated', 'pullRequestSourceBranchUpdated']
const DETAIL_TYPE = 'CodeCommit Pull Request State Change'
/** The CodeBuild image a created project builds on by default, per architecture. */
export const BUILD_IMAGES = {
  x86_64: 'aws/codebuild/amazonlinux-x86_64-standard:5.0',
  arm64: 'aws/codebuild/amazonlinux-aarch64-standard:3.0',
}
export const BUILD_IMAGE = BUILD_IMAGES.x86_64
const CONTAINER_TYPES = { x86_64: 'LINUX_CONTAINER', arm64: 'ARM_CONTAINER' }
const COMPUTE = /^BUILD_GENERAL1_(SMALL|MEDIUM|LARGE|XLARGE|2XLARGE)$/
const IMAGE = /^[a-z0-9][a-z0-9._/:@-]{0,254}$/
const ENV_NAME = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/
const ENV_MAX = 50
const TAG = ['Key=milo-setup,Value=pr-ci']

/**
 * The build environment the operator asked for with `--ci-arch`, `--ci-image`, `--ci-compute`,
 * `--ci-privileged`, `--ci-env NAME=VALUE` (repeatable; a given list replaces the whole list) and
 * `--ci-timeout <minutes>`: only the given fields, validated. Values are plain text, never secrets.
 * @param {Record<string, any>} options
 */
export function requestedEnvironment(options) {
  /** @type {{ arch?: string, image?: string, compute?: string, privileged?: boolean, env?: { name: string, value: string }[], timeout?: number }} */
  const wanted = {}
  const invalid = (message) => new SetupError('invalid_input', message)
  if (options.ciArch !== undefined) {
    if (!(options.ciArch in CONTAINER_TYPES)) throw invalid('--ci-arch is x86_64 or arm64')
    wanted.arch = options.ciArch
  }
  if (options.ciImage !== undefined) {
    const image = String(options.ciImage)
    if (!IMAGE.test(image))
      throw invalid('--ci-image is an image reference such as aws/codebuild/... or a public registry image')
    if (/\.dkr\.ecr\./.test(image))
      throw invalid(
        '--ci-image names a private ECR image, which needs pull permissions the skill does not grant; use a public image'
      )
    wanted.image = image
  }
  if (options.ciCompute !== undefined) {
    const compute = String(options.ciCompute).toUpperCase()
    const full = compute.startsWith('BUILD_GENERAL1_') ? compute : `BUILD_GENERAL1_${compute}`
    if (!COMPUTE.test(full)) throw invalid('--ci-compute is small, medium, large, xlarge or 2xlarge')
    wanted.compute = full
  }
  if (options.ciPrivileged !== undefined) {
    if (!['enabled', 'disabled'].includes(options.ciPrivileged))
      throw invalid('--ci-privileged is enabled or disabled')
    wanted.privileged = options.ciPrivileged === 'enabled'
  }
  if (options.ciEnv !== undefined) {
    const entries = /** @type {string[]} */ ([options.ciEnv].flat())
    if (entries.length > ENV_MAX) throw invalid(`--ci-env takes at most ${ENV_MAX} variables`)
    const env = []
    for (const entry of entries) {
      const at = entry.indexOf('=')
      const name = at > 0 ? entry.slice(0, at) : ''
      const value = at > 0 ? entry.slice(at + 1) : ''
      if (!ENV_NAME.test(name) || name.startsWith('CODEBUILD_'))
        throw invalid('--ci-env is NAME=VALUE with a variable name that does not start with CODEBUILD_')
      if (SECRET_SHAPE.test(value) || /AKIA[0-9A-Z]{16}/.test(value))
        throw invalid(`--ci-env ${name} looks like a credential; the skill sets plain-text variables only`)
      if (env.some((item) => item.name === name)) throw invalid(`--ci-env names ${name} twice`)
      env.push({ name, value })
    }
    wanted.env = env
  }
  if (options.ciTimeout !== undefined) {
    const minutes = Number(options.ciTimeout)
    if (!Number.isInteger(minutes) || minutes < 5 || minutes > 2160)
      throw invalid('--ci-timeout is a whole number of minutes from 5 to 2160')
    wanted.timeout = minutes
  }
  return wanted
}

/** A project's build environment in the skill's terms. */
function currentEnvironment(project) {
  const environment = project?.environment ?? {}
  const arch = environment.type === 'ARM_CONTAINER' ? 'arm64' : 'x86_64'
  return {
    arch,
    image: String(environment.image ?? BUILD_IMAGES[arch]),
    compute: String(environment.computeType ?? 'BUILD_GENERAL1_SMALL'),
    privileged: Boolean(environment.privilegedMode),
    env: (environment.environmentVariables ?? [])
      .filter((item) => (item.type ?? 'PLAINTEXT') === 'PLAINTEXT')
      .map((item) => ({ name: String(item.name), value: String(item.value ?? '') })),
    timeout: typeof project?.timeoutInMinutes === 'number' ? project.timeoutInMinutes : null,
  }
}

/** The environment that results from `wanted` over `base`; a default image follows a changed architecture. */
export function resultingEnvironment(base, wanted) {
  const arch = wanted.arch ?? base.arch
  const image =
    wanted.image ??
    (arch !== base.arch && Object.values(BUILD_IMAGES).includes(base.image) ? BUILD_IMAGES[arch] : base.image)
  return {
    arch,
    image,
    compute: wanted.compute ?? base.compute,
    privileged: wanted.privileged ?? base.privileged,
    env: wanted.env ?? base.env,
    timeout: wanted.timeout ?? base.timeout,
  }
}

/** The environment of a project the skill creates when the operator gave only `wanted`. */
export const createdEnvironment = (wanted) =>
  resultingEnvironment(
    {
      arch: 'x86_64',
      image: BUILD_IMAGES.x86_64,
      compute: 'BUILD_GENERAL1_SMALL',
      privileged: false,
      env: [],
      timeout: null,
    },
    wanted
  )

const sameEnvironment = (a, b) => JSON.stringify(a) === JSON.stringify(b)

/** One line naming an environment, values included: they are plain text the operator gave. */
export function describeEnvironment(environment) {
  const parts = [
    environment.arch,
    `image ${environment.image}`,
    environment.compute.replace('BUILD_GENERAL1_', '').toLowerCase(),
    environment.privileged ? 'privileged' : 'not privileged',
    environment.env.length
      ? `env ${environment.env.map((item) => `${item.name}=${item.value}`).join(' ')}`
      : 'no env',
    environment.timeout ? `timeout ${environment.timeout} min` : 'default timeout',
  ]
  return parts.join(', ')
}

/** The CodeBuild input of an environment. */
const environmentInput = (environment) => ({
  environment: {
    type: CONTAINER_TYPES[environment.arch],
    image: environment.image,
    computeType: environment.compute,
    privilegedMode: environment.privileged,
    ...(environment.env.length
      ? { environmentVariables: environment.env.map((item) => ({ ...item, type: 'PLAINTEXT' })) }
      : {}),
  },
  ...(environment.timeout ? { timeoutInMinutes: environment.timeout } : {}),
})

/** A resource name from a prefix and the repository name, within `max` characters. */
export function resourceName(prefix, repository, max) {
  const name = prefix + repository.replace(/[^A-Za-z0-9-]/g, '-')
  return name.length <= max ? name : `${name.slice(0, max - 9)}-${sha256(repository).slice(0, 8)}`
}

/** The names of the resources the skill creates for a CodeCommit repository's pull request builds. */
export function ciNames(repository) {
  return {
    project: resourceName('milo-pr-', repository, 100),
    rule: resourceName('milo-pr-', repository, 64),
    buildRole: resourceName('milo-pr-build-', repository, 64),
    startRole: resourceName('milo-pr-start-', repository, 64),
  }
}

/** The event pattern of pull request openings and source branch updates of one repository. */
export const prPattern = (repositoryArn) => ({
  source: ['aws.codecommit'],
  'detail-type': [DETAIL_TYPE],
  resources: [repositoryArn],
  detail: { event: PR_EVENTS },
})

/** The target that builds the pull request's source commit. */
export const prTarget = (projectArn, roleArn) => ({
  Id: 'milo-pr-build',
  Arn: projectArn,
  RoleArn: roleArn,
  InputTransformer: {
    InputPathsMap: { sourceCommit: '$.detail.sourceCommit' },
    InputTemplate: '{"sourceVersion": <sourceCommit>}',
  },
})

/** Whether a rule's pattern selects this repository's pull request openings and source branch updates. */
export function selectsPullRequests(pattern, repositoryArn) {
  let value
  try {
    value = typeof pattern === 'string' ? JSON.parse(pattern) : pattern
  } catch {
    return false
  }
  const allows = (list, item) => list === undefined || (Array.isArray(list) && list.includes(item))
  return (
    Array.isArray(value?.source) &&
    value.source.includes('aws.codecommit') &&
    allows(value['detail-type'], DETAIL_TYPE) &&
    allows(value.resources, repositoryArn) &&
    PR_EVENTS.every((event) => allows(value.detail?.event, event))
  )
}

/** Whether a target starts `projectArn` with the event's source commit as the source version. */
export function buildsSourceCommit(target, projectArn) {
  if (target?.Arn !== projectArn) return false
  const transformer = target.InputTransformer
  if (!transformer) return false
  const key = Object.entries(transformer.InputPathsMap ?? {}).find(
    ([, path]) => path === '$.detail.sourceCommit'
  )?.[0]
  return (
    Boolean(key) &&
    new RegExp(`"sourceVersion"\\s*:\\s*"?<${key}>"?`).test(String(transformer.InputTemplate ?? ''))
  )
}

/** The CodeCommit repository's ARN, account and clone URL in its region. */
export async function codecommitRepository(run, facts) {
  try {
    const found = await run.aws('codecommit', 'get-repository', ['--repository-name', facts.name], {
      region: facts.region,
    })
    const metadata = found?.repositoryMetadata ?? {}
    return {
      arn: String(metadata.Arn),
      account: String(metadata.accountId),
      cloneUrl: String(metadata.cloneUrlHttp ?? ''),
    }
  } catch (error) {
    if (missing(error))
      throw new SetupError(
        'repository_unreadable',
        `CodeCommit repository ${facts.name} is not readable in ${facts.region} with this AWS identity`
      )
    throw error
  }
}

const normalized = (url) =>
  String(url ?? '')
    .replace(/\.git$/, '')
    .replace(/\/+$/, '')

/** Existing CodeBuild projects that build this repository and an enabled rule that builds its pull requests. */
async function existingPrBuilds(run, facts, repository) {
  const region = facts.region
  const listed = (await run.aws('codebuild', 'list-projects', [], { region }))?.projects ?? []
  const locations = new Set(
    [`https://git-codecommit.${region}.amazonaws.com/v1/repos/${facts.name}`, repository.cloneUrl].map(
      normalized
    )
  )
  const found = []
  for (let index = 0; index < listed.length; index += 100) {
    const batch = await run.aws(
      'codebuild',
      'batch-get-projects',
      ['--names', ...listed.slice(index, index + 100)],
      {
        region,
      }
    )
    for (const project of batch?.projects ?? [])
      if (project?.source?.type === 'CODECOMMIT' && locations.has(normalized(project.source.location)))
        found.push(project)
  }
  const builds = []
  for (const project of found) {
    const rules = (
      await run.aws('events', 'list-rule-names-by-target', ['--target-arn', project.arn], { region })
    )?.RuleNames
    for (const rule of rules ?? []) {
      const described = await run.aws('events', 'describe-rule', ['--name', rule], { region })
      if (described?.State !== 'ENABLED' || !selectsPullRequests(described.EventPattern, repository.arn))
        continue
      const targets =
        (await run.aws('events', 'list-targets-by-rule', ['--rule', rule], { region }))?.Targets ?? []
      if (targets.some((target) => buildsSourceCommit(target, project.arn)))
        builds.push({
          project: String(project.name),
          projectArn: String(project.arn),
          rule: String(rule),
          details: project,
        })
    }
  }
  return builds.sort((a, b) => a.project.localeCompare(b.project))
}

/** Whether a role exists, and whether it carries the inline policy. */
async function roleState(run, role, policy) {
  try {
    await run.aws('iam', 'get-role', ['--role-name', role])
  } catch (error) {
    if (missing(error)) return { role: false, policy: false }
    throw error
  }
  try {
    await run.aws('iam', 'get-role-policy', ['--role-name', role, '--policy-name', policy])
    return { role: true, policy: true }
  } catch (error) {
    if (missing(error)) return { role: true, policy: false }
    throw error
  }
}

/**
 * The repository's pull request CI as it is and as the skill would make it.
 * @param {import('./run.mjs').Run} run
 * @param {any} facts repository facts
 * @param {{ tree: Awaited<ReturnType<typeof import('./repo.mjs').commitTree>>, partition: string }} context
 * @returns {Promise<any>}
 */
export async function pullRequestCi(run, facts, { tree, partition }) {
  if (facts.provider === 'github') {
    const token = run.options.sourceTokenEnv ? run.io.env[run.options.sourceTokenEnv] : undefined
    const reader = await githubReader(run, token)
    const checks = reader ? await recentCheckNames(reader, facts) : null
    return {
      provider: 'github',
      via: reader?.via ?? null,
      read: checks !== null,
      requiredCi: checks?.names ?? [],
      partial: checks?.partial ?? [],
      pulls: checks?.pulls ?? 0,
    }
  }
  const buildspec = BUILDSPECS.find((path) => tree.has(path)) ?? null
  const repository = await codecommitRepository(run, facts)
  const existing = await existingPrBuilds(run, facts, repository)
  const names = ciNames(facts.name)
  const arn = (service, resource) =>
    `arn:${partition}:${service}:${facts.region}:${repository.account}:${resource}`
  const base = {
    provider: 'codecommit',
    region: facts.region,
    account: repository.account,
    repositoryArn: repository.arn,
    buildspec,
  }
  const wanted = requestedEnvironment(run.options)
  if (existing.length) {
    // The skill's own project, when it is among them, is the one it keeps; another project is only reused.
    const chosen = existing.find((build) => build.project === names.project) ?? existing[0]
    const owned =
      chosen.project === names.project &&
      (chosen.details?.tags ?? []).some((tag) => tag?.key === 'milo-setup' && tag?.value === 'pr-ci')
    const current = currentEnvironment(chosen.details)
    return {
      ...base,
      mode: 'existing',
      requiredCi: [chosen.project],
      projectArns: [chosen.projectArn],
      owned,
      wanted,
      ...(owned ? { environment: resultingEnvironment(current, wanted), current } : {}),
      existing,
    }
  }
  if (!buildspec) return { ...base, mode: 'none', requiredCi: [], projectArns: [], wanted }
  return {
    ...base,
    mode: 'create',
    environment: createdEnvironment(wanted),
    wanted,
    names,
    requiredCi: [names.project],
    projectArns: [arn('codebuild', `project/${names.project}`)],
    ruleArn: arn('events', `rule/${names.rule}`),
    buildRoleArn: `arn:${partition}:iam::${repository.account}:role/${names.buildRole}`,
    startRoleArn: `arn:${partition}:iam::${repository.account}:role/${names.startRole}`,
  }
}

const buildTrust = (account) => ({
  Version: '2012-10-17',
  Statement: [
    {
      Effect: 'Allow',
      Principal: { Service: 'codebuild.amazonaws.com' },
      Action: 'sts:AssumeRole',
      Condition: { StringEquals: { 'aws:SourceAccount': account } },
    },
  ],
})
const buildPermissions = (ci, partition) => ({
  Version: '2012-10-17',
  Statement: [
    { Sid: 'Source', Effect: 'Allow', Action: ['codecommit:GitPull'], Resource: ci.repositoryArn },
    {
      Sid: 'Logs',
      Effect: 'Allow',
      Action: ['logs:CreateLogGroup', 'logs:CreateLogStream', 'logs:PutLogEvents'],
      Resource: [
        `arn:${partition}:logs:${ci.region}:${ci.account}:log-group:/aws/codebuild/${ci.names.project}`,
        `arn:${partition}:logs:${ci.region}:${ci.account}:log-group:/aws/codebuild/${ci.names.project}:*`,
      ],
    },
  ],
})
const startTrust = (ci) => ({
  Version: '2012-10-17',
  Statement: [
    {
      Effect: 'Allow',
      Principal: { Service: 'events.amazonaws.com' },
      Action: 'sts:AssumeRole',
      Condition: {
        StringEquals: { 'aws:SourceAccount': ci.account },
        ArnEquals: { 'aws:SourceArn': ci.ruleArn },
      },
    },
  ],
})
const startPermissions = (ci) => ({
  Version: '2012-10-17',
  Statement: [
    { Sid: 'StartOnly', Effect: 'Allow', Action: ['codebuild:StartBuild'], Resource: ci.projectArns[0] },
  ],
})

/** What is missing of the resources a `create` CI makes, in creation order. */
async function missingResources(run, ci) {
  const region = ci.region
  const build = await roleState(run, ci.names.buildRole, 'milo-pr-build')
  const start = await roleState(run, ci.names.startRole, 'milo-pr-start')
  const projects = await run.aws('codebuild', 'batch-get-projects', ['--names', ci.names.project], { region })
  const found = (projects?.projects ?? []).find((item) => item?.name === ci.names.project)
  const project = Boolean(found)
  // A project the skill made earlier, whose trigger is gone: the given values change it, the rest stay.
  const owned = (found?.tags ?? []).some((tag) => tag?.key === 'milo-setup' && tag?.value === 'pr-ci')
  const current = found ? currentEnvironment(found) : null
  if (current && owned) ci.environment = resultingEnvironment(current, ci.wanted)
  if (found && !owned && Object.keys(ci.wanted).length)
    run.remain(
      'ci_environment_not_changed',
      `CodeBuild project ${ci.names.project} exists without the skill's tag; the skill does not change its environment, so the --ci-* options were not applied.`
    )
  let rule = true
  try {
    await run.aws('events', 'describe-rule', ['--name', ci.names.rule], { region })
  } catch (error) {
    if (!missing(error)) throw error
    rule = false
  }
  const targets = rule
    ? ((await run.aws('events', 'list-targets-by-rule', ['--rule', ci.names.rule], { region }))?.Targets ??
      [])
    : []
  const target = targets.some((item) => buildsSourceCommit(item, ci.projectArns[0]))
  const items = []
  if (!build.role)
    items.push({
      action: 'create',
      target: `IAM role ${ci.names.buildRole}`,
      detail: 'CodeBuild service role: pull this repository, write the project log',
    })
  if (!build.policy)
    items.push({
      action: 'put-policy',
      target: `IAM role ${ci.names.buildRole} policy milo-pr-build`,
      detail: `codecommit:GitPull on ${ci.repositoryArn}; logs of the project`,
    })
  if (!start.role)
    items.push({
      action: 'create',
      target: `IAM role ${ci.names.startRole}`,
      detail: 'EventBridge target role, assumable by the rule only',
    })
  if (!start.policy)
    items.push({
      action: 'put-policy',
      target: `IAM role ${ci.names.startRole} policy milo-pr-start`,
      detail: `codebuild:StartBuild on ${ci.projectArns[0]} only`,
    })
  if (!project)
    items.push({
      action: 'create',
      target: `CodeBuild project ${ci.names.project}`,
      detail: `${ci.buildspec} of the pull request head on ${describeEnvironment(ci.environment)}, no artifacts`,
    })
  else if (owned && current && !sameEnvironment(ci.environment, current))
    items.push({
      action: 'update',
      target: `CodeBuild project ${ci.names.project} environment`,
      detail: `${describeEnvironment(current)} -> ${describeEnvironment(ci.environment)}`,
    })
  if (!rule)
    items.push({
      action: 'create',
      target: `EventBridge rule ${ci.names.rule}`,
      detail: `${PR_EVENTS.join(', ')} of ${ci.repositoryArn}`,
    })
  if (!target)
    items.push({
      action: 'put-target',
      target: `EventBridge rule ${ci.names.rule} target`,
      detail: `start ${ci.names.project} with sourceVersion = detail.sourceCommit`,
    })
  return items
}

/** Create one missing resource. */
async function create(run, ci, item, partition) {
  const region = ci.region
  const json = (value) => JSON.stringify(value)
  const target = item.target
  if (target === `IAM role ${ci.names.buildRole}`)
    return run.aws('iam', 'create-role', [
      '--role-name',
      ci.names.buildRole,
      '--assume-role-policy-document',
      json(buildTrust(ci.account)),
      '--description',
      'Milo setup: builds pull request heads of one CodeCommit repository',
      '--tags',
      ...TAG,
    ])
  if (target === `IAM role ${ci.names.buildRole} policy milo-pr-build`)
    return run.aws('iam', 'put-role-policy', [
      '--role-name',
      ci.names.buildRole,
      '--policy-name',
      'milo-pr-build',
      '--policy-document',
      json(buildPermissions(ci, partition)),
    ])
  if (target === `IAM role ${ci.names.startRole}`)
    return run.aws('iam', 'create-role', [
      '--role-name',
      ci.names.startRole,
      '--assume-role-policy-document',
      json(startTrust(ci)),
      '--description',
      'Milo setup: lets one EventBridge rule start one CodeBuild project',
      '--tags',
      ...TAG,
    ])
  if (target === `IAM role ${ci.names.startRole} policy milo-pr-start`)
    return run.aws('iam', 'put-role-policy', [
      '--role-name',
      ci.names.startRole,
      '--policy-name',
      'milo-pr-start',
      '--policy-document',
      json(startPermissions(ci)),
    ])
  if (target === `CodeBuild project ${ci.names.project}`) {
    const input = {
      name: ci.names.project,
      description: 'Milo setup: builds the head of every pull request with the repository buildspec',
      source: {
        type: 'CODECOMMIT',
        location: `https://git-codecommit.${region}.amazonaws.com/v1/repos/${ci.repositoryArn.split(':').pop()}`,
        ...(ci.buildspec === 'buildspec.yml' ? {} : { buildspec: ci.buildspec }),
      },
      artifacts: { type: 'NO_ARTIFACTS' },
      ...environmentInput(ci.environment),
      serviceRole: ci.buildRoleArn,
      tags: [{ key: 'milo-setup', value: 'pr-ci' }],
    }
    // A role created a moment ago may not be assumable by CodeBuild yet.
    for (let attempt = 1; ; attempt++) {
      try {
        return await run.aws('codebuild', 'create-project', ['--cli-input-json', json(input)], { region })
      } catch (error) {
        if (attempt >= 8 || /** @type {any} */ (error)?.code !== 'InvalidInputException') throw error
        await run.io.sleep(5_000)
      }
    }
  }
  if (target === `EventBridge rule ${ci.names.rule}`)
    return run.aws(
      'events',
      'put-rule',
      [
        '--name',
        ci.names.rule,
        '--event-pattern',
        json(prPattern(ci.repositoryArn)),
        '--state',
        'ENABLED',
        '--description',
        `Milo setup: build pull request heads with ${ci.names.project}`,
      ],
      { region }
    )
  if (target === `CodeBuild project ${ci.names.project} environment`)
    return run.aws(
      'codebuild',
      'update-project',
      ['--cli-input-json', json({ name: ci.names.project, ...environmentInput(ci.environment) })],
      { region }
    )
  if (target === `EventBridge rule ${ci.names.rule} target`)
    return run.aws(
      'events',
      'put-targets',
      ['--rule', ci.names.rule, '--targets', json([prTarget(ci.projectArns[0], ci.startRoleArn)])],
      { region }
    )
  throw new SetupError('internal_error', 'unknown CI resource')
}

/**
 * The `pr-ci` subcommand.
 * @param {import('./run.mjs').Run} run
 * @param {{ facts: any, tree: any, identity: { partition: string } }} context
 */
export async function prCiStep(run, { facts, tree, identity }) {
  const ci = await pullRequestCi(run, facts, { tree, partition: identity.partition })
  run.result.ci = summary(ci)
  if (ci.provider === 'github') {
    run.confirm([])
    if (!ci.read)
      run.remain(
        'github_checks_unread',
        'Recent pull request checks could not be read (sign in with gh or name a token with --source-token-env); register required CI in the project settings on your management screen.'
      )
    else if (!ci.requiredCi.length)
      run.remain(
        'github_no_checks',
        'No check was reported on every recent pull request and ran on one of them, so no required CI is registered and apply mode cannot rely on CI; add a pull request check and rerun.'
      )
    for (const item of ci.partial)
      run.remain(
        `github_partial_${item.name}`,
        `Check ${item.name} was reported on only ${item.ran} of ${item.of} recent pull requests, so it is not registered as required CI.`
      )
    return
  }
  if (ci.mode === 'existing') {
    const chosen = ci.existing.find((build) => build.project === ci.requiredCi[0])
    const asked = Object.keys(ci.wanted).length > 0
    const update =
      ci.owned && !sameEnvironment(ci.environment, ci.current)
        ? [
            {
              action: 'update',
              target: `CodeBuild project ${ci.requiredCi[0]} environment`,
              detail: `${describeEnvironment(ci.current)} -> ${describeEnvironment(ci.environment)}`,
            },
          ]
        : []
    if (asked && !ci.owned)
      run.remain(
        'ci_environment_not_changed',
        `Pull requests are already built by CodeBuild project ${ci.requiredCi[0]}, which the skill did not create; the skill does not change its environment, so the --ci-* options were not applied.`
      )
    run.reuse(
      `CodeBuild project ${ci.requiredCi[0]}`,
      `built by EventBridge rule ${chosen?.rule ?? ci.existing[0].rule} for every pull request`
    )
    if (!run.confirm(update)) return
    for (const item of update) {
      await run.aws(
        'codebuild',
        'update-project',
        ['--cli-input-json', JSON.stringify({ name: ci.requiredCi[0], ...environmentInput(ci.environment) })],
        { region: ci.region }
      )
      run.change(item.action, item.target, item.detail)
    }
    return
  }
  if (ci.mode === 'none') {
    run.confirm([])
    run.remain(
      'no_required_ci',
      'The repository has no buildspec, so no pull request CI was created and no required CI is registered: the project stays in manual review and cannot use apply mode until a pull request build exists.'
    )
    return
  }
  const items = await missingResources(run, ci)
  if (!run.confirm(items)) return
  for (const item of items) {
    await create(run, ci, item, identity.partition)
    run.change(item.action, item.target, item.detail)
  }
}

/** What the report shows of a CI result. */
export function summary(ci) {
  const { existing: _existing, current: _current, wanted: _wanted, owned: _owned, ...rest } = ci
  return rest
}
