import { Template } from 'aws-cdk-lib/assertions'
import { describe, expect, it } from 'vitest'
import { FoundationStack } from '../src/foundation-stack.js'
import { BASES, TOOLCHAINS } from '../src/toolchains.js'
import { testApp } from './support/app.js'

const app = testApp('builder')
const config = {
  namespace: 'milo',
  region: 'us-east-1',
  model: 'global.openai.gpt-6.1-sol',
}
const template = Template.fromStack(
  new FoundationStack(app, 'MiloFoundation', { config, env: { region: config.region } })
)

describe('the release image builder', () => {
  const [project] = Object.values(template.findResources('AWS::CodeBuild::Project'))
  const spec = JSON.stringify(project!.Properties.Source.BuildSpec)
  const phases = JSON.parse(project!.Properties.Source.BuildSpec as string).phases
  const build = (phases.build.commands as string[]).join('\n')

  it('builds natively on ARM64 with a Docker daemon of its own, never under emulation', () => {
    expect(project!.Properties.Environment).toMatchObject({ Type: 'ARM_CONTAINER', PrivilegedMode: true })
    expect(spec).not.toMatch(/qemu|binfmt|buildx/)
    expect(spec).toContain('--platform linux/arm64')
  })

  it('builds the Go executables once and runs the verified local build of each requested image from them', () => {
    const goBuild = build.indexOf(
      'bun context/scripts/cloud/build-go.mjs --context context --revision "$MILO_REVISION" --components "$MILO_COMPONENTS $MILO_ZIPS" --out executables'
    )
    expect(goBuild).toBeGreaterThan(build.indexOf('test -n "$MILO_COMPONENTS$MILO_ZIPS"'))
    // One Go build in the whole build, before any image or zip.
    expect(spec.match(/build-go\.mjs/g)).toHaveLength(1)
    expect(spec).not.toMatch(/go build|golang/)
    expect(goBuild).toBeLessThan(build.indexOf('build() {'))
    expect(build).toContain(
      'build-image.mjs --context context --executables executables --component "$1" --revision "$MILO_REVISION"'
    )
    expect(build).toContain('docker push "$MILO_REGISTRY/milo/$1:$MILO_REVISION"')
    expect(spec).toContain('--tools tools')
    expect(project!.Properties.Artifacts).toMatchObject({ Type: 'S3', Packaging: 'NONE' })
    expect(build).toContain('cp executables/.milo-executables.json proofs/executables.json')
  })

  it('logs to a group of its own that expires with the installation logs', () => {
    const groups = Object.entries(template.findResources('AWS::Logs::LogGroup'))
    const [entry] = groups.filter(([id]) => id.startsWith('ImageBuilderLogs'))
    const [id, group] = entry!
    expect(group!.Properties.RetentionInDays).toBe(30)
    // No fixed name: the group CodeBuild made by itself before it may still exist beside this one.
    expect(group!.Properties.LogGroupName).toBeUndefined()
    expect(project!.Properties.LogsConfig).toEqual({
      CloudWatchLogs: { GroupName: { Ref: id }, Status: 'ENABLED' },
    })
  })

  it('builds the Code Runtime alongside the control image', () => {
    expect(build).toContain('(build runtime > runtime.log 2>&1) & runtime=$!')
    expect(build).toContain('wait "$runtime"')
  })

  it('pulls only the pinned bases of the images it builds', () => {
    const pre = (phases.pre_build.commands as string[]).join('\n')
    for (const [component, bases] of Object.entries(BASES)) {
      for (const base of bases) expect(base).toMatch(/@sha256:[0-9a-f]{64}$/)
      // Every base of the component, and the build stops when one cannot be pulled.
      const pulls = bases.map((base) => `docker pull --platform linux/arm64 ${base}`).join(' && ')
      expect(pre).toContain(`case " $MILO_COMPONENTS " in *" ${component} "*) ${pulls} || exit 1 ;; esac`)
    }
    expect(pre.match(/docker pull/g)).toHaveLength(Object.values(BASES).flat().length)
    // A build of zips alone pulls nothing and signs in to no registry.
    expect(pre).toContain('if [ -n "$MILO_COMPONENTS" ]; then aws ecr get-login-password')
  })

  it('runs pinned toolchains and keeps them and the Go caches in its own bucket, keyed by go.sum', () => {
    const install = (phases.install.commands as string[]).join('\n')
    for (const { url, sha256, bin } of Object.values(TOOLCHAINS)) {
      expect(url).toMatch(/^https:\/\/(?:registry\.npmjs\.org|go\.dev)\//)
      expect(install).toContain(`${url.slice(url.lastIndexOf('/') + 1)} ${sha256} ${url} || exit 1`)
      expect(build).toContain(bin)
    }
    // A cached archive is used only with its pinned digest.
    expect(install).toContain('echo "$2  $1" | sha256sum -c --status 2>/dev/null && return 0')
    expect(install).toContain('curl -fsSL "$3" -o "$1" && echo "$2  $1" | sha256sum -c --status')
    const buildspec = JSON.parse(project!.Properties.Source.BuildSpec as string)
    // The cache key changes with go.sum and each toolchain; a new key starts from the most recent copy.
    const { key, 'fallback-keys': fallbacks, paths } = buildspec.cache
    expect(key).toMatch(/\$\(codebuild-hash-files context\/server\/go\.sum\)$/)
    for (const { version } of Object.values(TOOLCHAINS)) expect(key).toContain(version)
    for (const fallback of fallbacks) expect(key.startsWith(fallback)).toBe(true)
    // The Go module and build caches and the downloaded archives are all inside the cached paths.
    expect(paths).toHaveLength(1)
    const cached = paths[0].replace(/\/\*\*\/\*$/, '/')
    for (const name of ['GOMODCACHE', 'GOCACHE'])
      expect(buildspec.env.variables[name]).toMatch(new RegExp(`^${cached}`))
    expect(install).toContain(`mkdir -p ${cached}downloads`)
    // In the builder's own bucket, under a prefix of its own.
    expect(project!.Properties.Cache).toEqual({
      Type: 'S3',
      Location: { 'Fn::Join': ['/', [{ Ref: expect.stringMatching(/^BuildSources/) }, 'cache']] },
    })
  })

  it('packs each requested Lambda zip from the release executables and writes it once under its commit', () => {
    expect(build).toContain('test -n "$MILO_COMPONENTS$MILO_ZIPS"')
    expect(build).toContain('for component in $MILO_ZIPS; do lambda_zip "$component" || exit 1; done')
    // The same script a local build runs, from the verified context and executables.
    expect(build).toContain(
      'bun context/scripts/cloud/build-zip.mjs --context context --executables executables --component "$1" --revision "$MILO_REVISION"'
    )
    expect(build).toContain('key="lambda/$1/$MILO_REVISION.zip"')
    // S3 checks the zip's SHA-256 as it stores it, refuses to replace an existing zip, and a rebuild must match.
    expect(build).toMatch(
      /put-object --bucket "\$MILO_PACKAGE_BUCKET" --key "\$key" --body "zips\/\$1\.zip" --checksum-algorithm SHA256 --checksum-sha256 "\$digest" --if-none-match "\*"/
    )
    expect(build).toContain(
      '[ "$existing" = "$digest" ] || { echo "$key already holds a different build"; return 1; }'
    )
    expect(project!.Properties.Environment.EnvironmentVariables).toContainEqual({
      Name: 'MILO_PACKAGE_BUCKET',
      Type: 'PLAINTEXT',
      Value: { Ref: expect.stringMatching(/^BuildSources/) },
    })
    expect(phases.build.commands.join('\n')).not.toMatch(/GOARCH=amd64|qemu/)
  })

  it('may push only to the installation repositories', () => {
    const policies = Object.values(template.findResources('AWS::IAM::Policy')).filter((policy) =>
      JSON.stringify(policy.Properties.Roles).includes('ImageBuilderRole')
    )
    const statements = policies.flatMap((policy) => policy.Properties.PolicyDocument.Statement)
    const push = statements.filter((statement) => JSON.stringify(statement.Action).includes('ecr:PutImage'))
    // One grant per image repository, each naming only that repository; the retired API repository gets none.
    expect(
      push
        .map((statement) => JSON.stringify(statement.Resource).match(/(Api|Worker|Runtime)Repository/)?.[0])
        .sort()
    ).toEqual(['RuntimeRepository', 'WorkerRepository'])
    for (const statement of push) expect(JSON.stringify(statement.Resource)).not.toContain('"*"')
  })
})
