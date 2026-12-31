import { spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Template } from 'aws-cdk-lib/assertions'
import { afterAll, describe, expect, it } from 'vitest'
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

  it('has the memory for the server’s crates and the time for a cold build', () => {
    expect(project!.Properties.Environment.ComputeType).toBe('BUILD_GENERAL1_XLARGE')
    // Compiling the server may take 40 minutes (build-server.mjs), and the images follow.
    expect(project!.Properties.TimeoutInMinutes).toBe(60)
  })

  it('builds the executables once and runs the verified local build of each requested image from them', () => {
    const executables = build.indexOf(
      'bun context/scripts/cloud/build-server.mjs --context context --revision "$MILO_REVISION" --components "$MILO_COMPONENTS $MILO_ZIPS" --out executables'
    )
    expect(executables).toBeGreaterThan(build.indexOf('test -n "$MILO_COMPONENTS$MILO_ZIPS"'))
    // One build of them in the whole build, before any image or zip.
    expect(spec.match(/build-server\.mjs/g)).toHaveLength(1)
    expect(spec).not.toMatch(/cargo build|rustup/)
    expect(executables).toBeLessThan(build.indexOf('build() {'))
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

  it('runs pinned toolchains and keeps them and the crates in its own bucket, keyed by Cargo.lock', () => {
    const install = (phases.install.commands as string[]).join('\n')
    for (const { archives, directory, strip, bin } of Object.values(TOOLCHAINS)) {
      for (const { url, sha256 } of archives) {
        expect(url).toMatch(/^https:\/\/(?:registry\.npmjs\.org|static\.rust-lang\.org)\//)
        expect(sha256).toMatch(/^[0-9a-f]{64}$/)
        const archive = `/root/.cache/milo/downloads/${url.slice(url.lastIndexOf('/') + 1)}`
        expect(install).toContain(`fetch ${archive} ${sha256} ${url} || exit 1`)
        expect(install).toContain(
          `tar -xf ${archive} -C ${directory} --strip-components=${strip} --no-same-owner || exit 1`
        )
      }
      // Before any program of the same name the build image holds, such as its rustup's cargo.
      for (const commands of [install, build])
        expect(commands).toMatch(new RegExp(`export PATH=\\S*${bin}\\S*:\\$PATH`))
    }
    // The compiler, cargo and the libraries of the host and of the executables, and none of what only checks need.
    expect(TOOLCHAINS.rust.archives).toHaveLength(4)
    expect(install).not.toMatch(/clippy|rustfmt|wasm32|cargo-deny/)
    // A cached archive is used only with its pinned digest.
    expect(install).toContain('echo "$2  $1" | sha256sum -c --status 2>/dev/null && return 0')
    expect(install).toContain('curl -fsSL "$3" -o "$1" && echo "$2  $1" | sha256sum -c --status')
    const buildspec = JSON.parse(project!.Properties.Source.BuildSpec as string)
    // The cache key changes with Cargo.lock and each toolchain; a new key starts from the most recent copy.
    const { key, 'fallback-keys': fallbacks, paths } = buildspec.cache
    expect(key).toMatch(/\$\(codebuild-hash-files context\/server\/Cargo\.lock\)$/)
    for (const { version } of Object.values(TOOLCHAINS)) expect(key).toContain(version)
    for (const fallback of fallbacks) expect(key.startsWith(fallback)).toBe(true)
    // Only what a digest judges is cached: the archives, and the crate files with their index. No unpacked source
    // and nothing compiled, which cargo would take for this commit's by its time.
    const home = buildspec.env.variables.CARGO_HOME
    expect(paths).toEqual([
      '/root/.cache/milo/downloads/**/*',
      `${home}/registry/cache/**/*`,
      `${home}/registry/index/**/*`,
    ])
    expect(buildspec.env.variables).not.toHaveProperty('CARGO_TARGET_DIR')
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
    // S3 checks the zip's SHA-256 as it stores it and refuses to replace an existing zip.
    expect(build).toMatch(
      /put-object --bucket "\$MILO_PACKAGE_BUCKET" --key "\$key" --body "zips\/\$1\.zip" --checksum-algorithm SHA256 --checksum-sha256 "\$digest" --if-none-match "\*"/
    )
    expect(project!.Properties.Environment.EnvironmentVariables).toContainEqual({
      Name: 'MILO_PACKAGE_BUCKET',
      Type: 'PLAINTEXT',
      Value: { Ref: expect.stringMatching(/^BuildSources/) },
    })
    expect(phases.build.commands.join('\n')).not.toMatch(/x86_64|qemu/)
  })

  const rooms: string[] = []
  afterAll(() => rooms.forEach((room) => rmSync(room, { recursive: true, force: true })))

  /**
   * Runs the builder's own shell for one zip where S3 answers `head` for the commit's key, or nothing. The AWS CLI
   * and Bun are stand-ins that note their calls; Bun gives the packed zip's digest.
   */
  function storeZip(head: string | null) {
    const room = mkdtempSync(join(tmpdir(), 'milo-builder-'))
    rooms.push(room)
    const stand = (name: string, script: string) =>
      writeFileSync(join(room, name), `#!/bin/sh\necho "${name} $*" >> "${room}/calls"\n${script}\n`, {
        mode: 0o755,
      })
    mkdirSync(join(room, 'proofs'))
    const answer = head === null ? 'exit 254' : `echo '${head}'; exit 0`
    stand('aws', `case "$2" in head-object) ${answer} ;; esac`)
    stand('bun', 'case "$1" in -p) echo new-digest ;; esac')
    const definition = /lambda_zip\(\) \{\n[\s\S]*?\n\}/.exec(build)![0]
    const { status } = spawnSync('/bin/sh', ['-c', `${definition}\nlambda_zip go-api`], {
      cwd: room,
      env: { PATH: `${room}:/usr/bin:/bin`, MILO_PACKAGE_BUCKET: 'sources', MILO_REVISION: 'a'.repeat(40) },
    })
    const calls = existsSync(join(room, 'calls')) ? readFileSync(join(room, 'calls'), 'utf8') : ''
    return { status, calls }
  }

  it('keeps the zip a commit already has, whatever another build of it would give', () => {
    // A C compiler that this image updated meanwhile gives other bytes, and a rollback deploys the commit again.
    const kept = storeZip('stored-digest')
    expect(kept.status).toBe(0)
    expect(kept.calls).not.toMatch(/build-zip|put-object/)
    const made = storeZip(null)
    expect(made.status).toBe(0)
    expect(made.calls).toMatch(
      new RegExp(`put-object .*--key lambda/go-api/${'a'.repeat(40)}\\.zip .*--checksum-sha256 new-digest`)
    )
    // The release pins S3's digest, so a zip without one is never taken for a stored one.
    const unchecked = storeZip('None')
    expect(unchecked.status).not.toBe(0)
    expect(unchecked.calls).not.toContain('put-object')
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
