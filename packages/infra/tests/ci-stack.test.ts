import { Template } from 'aws-cdk-lib/assertions'
import { describe, expect, it } from 'vitest'
import { REPOSITORY_NAME_PATTERN } from '../src/ci-config.js'
import { CiStack } from '../src/ci-stack.js'
import { CHECK_TOOLCHAINS, TOOLCHAINS } from '../src/toolchains.js'
import { testApp } from './support/app.js'

const stack = new CiStack(testApp('ci'), 'MiloCi')
const template = Template.fromStack(stack)
const json = template.toJSON()
const [projectId, project] = Object.entries(template.findResources('AWS::CodeBuild::Project'))[0]!
const buildspec = JSON.parse(project.Properties.Source.BuildSpec as string)
const build = (buildspec.phases.build.commands as string[]).join('\n')
const postBuild = (buildspec.phases.post_build.commands as string[]).join('\n')
const repositoryArn = {
  'Fn::Join': [
    '',
    [
      'arn:',
      { Ref: 'AWS::Partition' },
      ':codecommit:',
      { Ref: 'AWS::Region' },
      ':',
      { Ref: 'AWS::AccountId' },
      ':',
      { Ref: 'RepositoryName' },
    ],
  ],
}
const rules = Object.values(template.findResources('AWS::Events::Rule'))
const rule = (detailType: string) =>
  rules.find((item) => item.Properties.EventPattern['detail-type'][0] === detailType)!
const input = (item: (typeof rules)[number]) => {
  const { InputPathsMap: paths, InputTemplate: text } = item.Properties.Targets[0].InputTransformer
  // The template with each placeholder replaced by the event path it reads.
  return JSON.parse(
    (text as string).replace(/<([\w-]+)>/g, (_, name: string) => JSON.stringify(paths[name]))
  ) as { sourceVersion: string; environmentVariablesOverride?: { name: string; value: string }[] }
}
const policies = Object.values(template.findResources('AWS::IAM::Policy'))
const statementsOf = (role: string) =>
  policies
    .filter((policy) => JSON.stringify(policy.Properties.Roles).includes(role))
    .flatMap((policy) => policy.Properties.PolicyDocument.Statement)

describe('the Milo CI stack', () => {
  it('names no account, Region or repository: the repository is a parameter', () => {
    const text = JSON.stringify(json)
    expect(stack.resolve(stack.account)).toEqual({ Ref: 'AWS::AccountId' })
    expect(stack.resolve(stack.region)).toEqual({ Ref: 'AWS::Region' })
    expect(text).not.toMatch(/\b\d{12}\b/)
    expect(text).not.toMatch(/\b(?:us|eu|ap|sa|ca|me|af|il|mx)-[a-z]+-\d\b/)
    expect(json.Parameters.RepositoryName).toMatchObject({
      Type: 'String',
      AllowedPattern: REPOSITORY_NAME_PATTERN,
    })
    expect(json.Parameters.RepositoryName.Default).toBeUndefined()
  })

  it('creates the repository only on request, keeps it, and never refers to it but by name', () => {
    expect(json.Parameters.CreateRepository).toMatchObject({ AllowedValues: ['true', 'false'] })
    expect(json.Parameters.CreateRepository.Default).toBeUndefined()
    const repositories = template.findResources('AWS::CodeCommit::Repository')
    expect(Object.keys(repositories)).toEqual(['Repository'])
    expect(repositories.Repository).toMatchObject({
      Condition: 'CreatesRepository',
      DeletionPolicy: 'Retain',
      UpdateReplacePolicy: 'Retain',
      Properties: { RepositoryName: { Ref: 'RepositoryName' } },
    })
    expect(json.Conditions.CreatesRepository).toEqual({ 'Fn::Equals': [{ Ref: 'CreateRepository' }, 'true'] })
    // An adopted repository is no resource of the stack, so nothing may depend on the conditional one.
    const others = JSON.stringify({ ...json.Resources, Repository: undefined, Outputs: json.Outputs })
    expect(others).not.toMatch(
      /"Ref":"Repository"|"Fn::GetAtt":\["Repository"|"DependsOn":\[[^\]]*"Repository"/
    )
  })

  it('builds natively on ARM64 from the repository, with Docker, a bounded timeout and retained logs', () => {
    expect(project.Properties).toMatchObject({
      Environment: {
        Type: 'ARM_CONTAINER',
        Image: 'aws/codebuild/amazonlinux-aarch64-standard:3.0',
        PrivilegedMode: true,
      },
      Source: { Type: 'CODECOMMIT' },
      Artifacts: { Type: 'NO_ARTIFACTS' },
    })
    expect(JSON.stringify(project.Properties.Source.Location)).toContain('{"Ref":"RepositoryName"}')
    expect(project.Properties.TimeoutInMinutes).toBeGreaterThan(0)
    expect(project.Properties.TimeoutInMinutes).toBeLessThanOrEqual(120)
    expect(project.Properties.Environment.ComputeType).toBe('BUILD_GENERAL1_LARGE')
    const [logsId, group] = Object.entries(template.findResources('AWS::Logs::LogGroup'))[0]!
    expect(group.Properties.RetentionInDays).toBeGreaterThan(0)
    expect(project.Properties.LogsConfig.CloudWatchLogs).toEqual({
      GroupName: { Ref: logsId },
      Status: 'ENABLED',
    })
  })

  it('runs bun run verify itself after the compose services, the dependencies and the pinned tools', () => {
    // The checks are verify's own; the build lists none of them.
    const commands = build.match(/(?<![\w-])bun (?:--version|install [\w-]+|run [\w:-]+(?: --[\w-]+)?)/g)
    expect(commands).toEqual([
      'bun --version',
      'bun install --frozen-lockfile',
      'bun run tools:prepare',
      'bun run setup',
      'bun run verify --report',
    ])
    expect(build.indexOf('bun run verify')).toBeGreaterThan(build.indexOf('wait "$services"'))
    expect(build).toContain('docker compose up -d --build --wait dynamodb-test objects')
    // verify runs as an unprivileged user, since the Code Runtime sandbox refuses root.
    expect(build).toContain('runuser -u "$checker" -- env PATH="$PATH" bun run verify --report')
    // The sandbox tests need bubblewrap on the build host, installed before verify.
    expect(build.indexOf('dnf install -y --quiet bubblewrap')).toBeGreaterThan(-1)
    expect(build.indexOf('dnf install -y --quiet bubblewrap')).toBeLessThan(build.indexOf('bun run verify'))
    // The checks' toolchains, each archive by its pinned digest, first on PATH before verify. They are the release's
    // with what only checks need: the linter, the formatter, the checker module's library and cargo-deny.
    for (const { archives, bin } of Object.values(CHECK_TOOLCHAINS)) {
      for (const { url, sha256 } of archives) expect(build).toContain(`${sha256} ${url} || exit 1`)
      expect(build.lastIndexOf(bin)).toBeLessThan(build.indexOf('bun run verify'))
    }
    expect(CHECK_TOOLCHAINS.bun).toEqual(TOOLCHAINS.bun)
    expect(CHECK_TOOLCHAINS.rust.version).toBe(TOOLCHAINS.rust.version)
    expect(CHECK_TOOLCHAINS.rust.archives).toEqual(expect.arrayContaining(TOOLCHAINS.rust.archives))
    for (const only of ['clippy-', 'rustfmt-', 'wasm32-unknown-unknown', 'cargo-deny-'])
      expect(build).toContain(only)
    expect(build).toContain('echo "$2  $1" | sha256sum -c --status 2>/dev/null && return 0')
    expect(build).not.toMatch(/qemu|binfmt|--platform linux\/amd64/)
  })

  it('isolates the Code Runtime as a developer host does and skips no check', () => {
    const variables = buildspec.env.variables
    expect(variables).toMatchObject({ MILO_LOCAL_SANDBOX: 'unconfined', MILO_LOCAL_UID: '1000' })
    // No flag skips a check.
    expect(build).not.toMatch(/--skip|--serial/)
  })

  it('caches the toolchains, the crates and the packages of Bun in its own bucket, keyed by the toolchains and both lockfiles', () => {
    const { key, 'fallback-keys': fallbacks, paths } = buildspec.cache
    for (const { version } of Object.values(CHECK_TOOLCHAINS)) expect(key).toContain(version)
    expect(key).toContain('$(codebuild-hash-files server/Cargo.lock)')
    expect(key).toContain('$(codebuild-hash-files bun.lock)')
    for (const fallback of fallbacks) expect(key.startsWith(fallback)).toBe(true)
    // Nothing compiled is cached: cargo would take it for this commit's by its time.
    const { CARGO_HOME: home, BUN_INSTALL_CACHE_DIR: packages } = buildspec.env.variables
    expect(paths).toEqual([
      '/root/.cache/milo-ci/downloads/**/*',
      `${home}/registry/cache/**/*`,
      `${home}/registry/index/**/*`,
      `${packages}/**/*`,
    ])
    const [bucketId] = Object.keys(template.findResources('AWS::S3::Bucket'))
    expect(project.Properties.Cache).toEqual({
      Type: 'S3',
      Location: { 'Fn::Join': ['/', [{ Ref: bucketId }, 'cache']] },
    })
  })

  it('builds every commit pushed to a branch of the repository, by that commit', () => {
    const push = rule('CodeCommit Repository State Change')
    expect(push.Properties.EventPattern).toEqual({
      source: ['aws.codecommit'],
      'detail-type': ['CodeCommit Repository State Change'],
      resources: [repositoryArn],
      detail: { event: ['referenceCreated', 'referenceUpdated'], referenceType: ['branch'] },
    })
    expect(push.Properties.Targets[0].Arn).toEqual({ 'Fn::GetAtt': [projectId, 'Arn'] })
    expect(input(push)).toEqual({ sourceVersion: '$.detail.commitId' })
  })

  it('builds every pull request created or updated by its source commit and comments the result on it', () => {
    const pull = rule('CodeCommit Pull Request State Change')
    expect(pull.Properties.EventPattern).toEqual({
      source: ['aws.codecommit'],
      'detail-type': ['CodeCommit Pull Request State Change'],
      resources: [repositoryArn],
      detail: { event: ['pullRequestCreated', 'pullRequestSourceBranchUpdated'] },
    })
    const { sourceVersion, environmentVariablesOverride: overrides } = input(pull)
    expect(sourceVersion).toBe('$.detail.sourceCommit')
    expect(Object.fromEntries(overrides!.map(({ name, value }) => [name, value]))).toEqual({
      MILO_PULL_REQUEST_ID: '$.detail.pullRequestId',
      MILO_SOURCE_COMMIT: '$.detail.sourceCommit',
      MILO_DESTINATION_COMMIT: '$.detail.destinationCommit',
    })
    expect(rules).toHaveLength(2)
    // Only a pull request build comments, on that pull request, naming the result and the build.
    expect(postBuild).toContain('if [ -n "$MILO_PULL_REQUEST_ID" ]; then')
    expect(postBuild).toContain(
      'aws codecommit post-comment-for-pull-request --repository-name "$MILO_REPOSITORY" --pull-request-id "$MILO_PULL_REQUEST_ID" --before-commit-id "$MILO_DESTINATION_COMMIT" --after-commit-id "$MILO_SOURCE_COMMIT"'
    )
    expect(postBuild).toContain('$CODEBUILD_BUILD_SUCCEEDING')
    expect(postBuild).toContain('$CODEBUILD_BUILD_URL')
    expect(project.Properties.Environment.EnvironmentVariables).toContainEqual({
      Name: 'MILO_REPOSITORY',
      Type: 'PLAINTEXT',
      Value: { Ref: 'RepositoryName' },
    })
  })

  it('lets a build read the repository and comment on it, use its cache and logs, and nothing else', () => {
    const statements = statementsOf(project.Properties.ServiceRole['Fn::GetAtt'][0])
    for (const statement of statements) expect(JSON.stringify(statement.Resource)).not.toBe('"*"')
    const codecommit = statements.filter((statement) =>
      JSON.stringify(statement.Action).includes('codecommit:')
    )
    expect(codecommit.flatMap((statement) => statement.Action).sort()).toEqual([
      'codecommit:GitPull',
      'codecommit:PostCommentForPullRequest',
    ])
    for (const statement of codecommit) expect(statement.Resource).toEqual(repositoryArn)
    const services = new Set(
      statements
        .flatMap((statement) => [statement.Action].flat())
        .map((action: string) => action.split(':')[0])
    )
    expect([...services].sort()).toEqual(['codebuild', 'codecommit', 'logs', 's3'])
    // The rules may only start this project.
    const roles = rules.map((item) => item.Properties.Targets[0].RoleArn['Fn::GetAtt'][0])
    expect(new Set(roles).size).toBe(1)
    expect(statementsOf(roles[0])).toEqual([
      { Action: 'codebuild:StartBuild', Effect: 'Allow', Resource: { 'Fn::GetAtt': [projectId, 'Arn'] } },
    ])
  })
})
