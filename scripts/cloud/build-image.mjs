import { readFileSync, writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { COMMIT, DIGEST, DOCKERFILES, main, options, requireValue, run } from './common.mjs'
import { verifyContext } from './context.mjs'
import { verifyTools } from './tools-context.mjs'
import { COMMANDS as EXECUTABLES, verifyExecutables } from './build-go.mjs'
import { requireArm64 } from '../architecture.mjs'

/** The control image's Go commands, one per control-step function, each its function's image command. */
export const CONTROL_COMMANDS = Object.fromEntries(
  EXECUTABLES.worker.map((name) => [name, `/opt/milo/bin/${name}`])
)
/** The stage a release builds of a Dockerfile with more than one image; the others build their last stage. */
const TARGETS = { runtime: 'runtime' }

/**
 * The base images a Dockerfile names, each pinned by its digest: every `FROM` that is not one of its own
 * stages.
 */
export function dockerfileBases(text) {
  const stages = new Set()
  const bases = []
  for (const [, reference, stage] of text.matchAll(/^FROM (?:--platform=\S+ )?(\S+)(?: AS (\S+))?$/gm)) {
    if (!stages.has(reference) && !bases.includes(reference)) bases.push(reference)
    if (stage) stages.add(stage)
  }
  for (const reference of bases)
    requireValue(
      /^[a-z0-9./-]+(?::[\w.-]+)?@sha256:[a-f0-9]{64}$/.test(reference),
      `Base is not pinned by digest: ${reference}`
    )
  return bases
}
const PROBE = new URL('./probe-image.cjs', import.meta.url)
const COMMANDS = {
  worker: [CONTROL_COMMANDS.dispatcher],
  runtime: ['/opt/milo/bin/runtime'],
}

/**
 * The control image's probe, a shell script, since the image holds no Node.js: the baked revision, git, and each
 * Go command started under the Lambda runtime interface emulator the base image carries and invoked once. With no
 * installation to reach, each must answer a function error of type ControlStepFailure: it started, served the
 * Runtime API and failed closed. It prints one JSON line.
 */
export const CONTROL_PROBE = `set -eu
revision=$(cat /opt/milo/revision)
version=$(git --version)
answers=''
port=8080
for name in ${Object.keys(CONTROL_COMMANDS).join(' ')}; do
  # Each command has an emulator of its own, on ports of its own, so no answer can come from another one.
  port=$((port + 1))
  /usr/local/bin/aws-lambda-rie --runtime-interface-emulator-address "127.0.0.1:$port" \\
    --runtime-api-address "127.0.0.1:$((port + 1000))" "/opt/milo/bin/$name" >/dev/null 2>&1 &
  emulator=$!
  answer=null
  attempt=0
  while [ "$attempt" -lt 100 ]; do
    if answer=$(curl -s -f -m 20 -X POST -d '{}' "http://127.0.0.1:$port/2015-03-31/functions/function/invocations"); then break; fi
    answer=null
    attempt=$((attempt + 1))
    sleep 0.1
  done
  kill "$emulator" 2>/dev/null || true
  wait "$emulator" 2>/dev/null || true
  answers="$answers$(printf '"%s":%s,' "$name" "$answer")"
done
printf '{"revision":"%s","git":"%s","commands":{%s}}\\n' "$revision" "$version" "\${answers%,}"
`

/** Whether the control image's probe answer shows its revision, git and every command started and failing closed. */
export function validControlProbe(result, revision) {
  return (
    result?.revision === revision &&
    /^git version \d/.test(result.git ?? '') &&
    Object.keys(CONTROL_COMMANDS).every((name) => result.commands?.[name]?.errorType === 'ControlStepFailure')
  )
}

/**
 * Each image's OS package manager and the query that lists every installed package as name, version and
 * architecture, one per line. The control image is Amazon Linux (rpm; the epoch only when it has one), the Code
 * Runtime Debian (dpkg).
 */
export const PACKAGE_QUERIES = {
  worker: {
    manager: 'rpm',
    command: [
      'rpm',
      '-qa',
      '--queryformat',
      '%{NAME}\t%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\t%{ARCH}\n',
    ],
  },
  runtime: {
    manager: 'dpkg',
    command: ['dpkg-query', '-W', '-f', '${Package}\t${Version}\t${Architecture}\n'],
  },
}

/** The installed OS packages a package query printed, sorted by name, version and architecture. */
export function osPackages(manager, text) {
  const packages = text
    .split('\n')
    .filter((line) => line.trim())
    .map((line) => {
      const [name, version, architecture, ...rest] = line.split('\t')
      requireValue(name && version && architecture && !rest.length, 'Unreadable OS package list')
      return { name, version, architecture }
    })
    .sort((a, b) =>
      [a.name, a.version, a.architecture]
        .join('\t')
        .localeCompare([b.name, b.version, b.architecture].join('\t'))
    )
  requireValue(packages.length > 0, 'The image lists no OS packages')
  return { manager, packages }
}

export function validateImage(image, component, revision) {
  requireValue(image.Os === 'linux' && image.Architecture === 'arm64', 'Image must be Linux ARM64')
  requireValue(DIGEST.test(image.Id ?? ''), 'Local image digest is missing')
  requireValue(
    image.Config?.Labels?.['org.opencontainers.image.revision'] === revision,
    'Image revision label mismatch'
  )
  requireValue(
    JSON.stringify(image.Config.Cmd) === JSON.stringify(COMMANDS[component]),
    'Image command does not match the parent entrypoint'
  )
  requireValue(
    image.Config.WorkingDir === (component === 'runtime' ? '/opt/milo' : '/var/task'),
    'Image working directory mismatch'
  )
  // The control image's command is the Go executable itself, with no entrypoint in front of it.
  requireValue(
    component !== 'worker' || !image.Config.Entrypoint?.length,
    'The control image must run its command without an entrypoint'
  )
  requireValue(
    !image.Config.Env.some((entry) =>
      /^(?:AWS_ACCESS_KEY_ID|AWS_SECRET_ACCESS_KEY|AWS_SESSION_TOKEN|MILO_ENCRYPTION_KEY|OPENAI_API_KEY|MILO_MODEL_SECRET)=/.test(
        entry
      )
    ),
    'Credential values must not be baked into an image'
  )
  return image.Id
}

/**
 * Inspect the local daemon only. Missing bases fail instead of contacting a registry to acquire them. BuildKit
 * builds every image; no attestation is attached, so the image is a single manifest, never an index, which
 * Lambda refuses.
 */
export function buildArguments(context, component, revision, tag, { executables, tools }) {
  const file = DOCKERFILES[component]
  return [
    'build',
    '--platform',
    'linux/arm64',
    '--pull=false',
    '--provenance=false',
    '--sbom=false',
    '--build-arg',
    `MILO_REVISION=${revision}`,
    '--label',
    `org.opencontainers.image.revision=${revision}`,
    '--build-context',
    `milo-executables=${executables}`,
    ...(component === 'runtime' ? ['--build-context', `milo-tools=${tools}`] : []),
    ...(TARGETS[component] ? ['--target', TARGETS[component]] : []),
    '-f',
    resolve(context, file),
    '-t',
    tag,
    context,
  ]
}

export function buildImage(context, component, revision, proofPath, { executables, tools: toolsDirectory }) {
  requireArm64()
  requireValue(
    component in DOCKERFILES && COMMIT.test(revision ?? ''),
    'Choose worker|runtime and a 40-hex revision'
  )
  const source = verifyContext(context)
  requireValue(source.sourceCommit === revision, 'Image revision does not match the prepared source')
  requireValue(executables, 'Images need --executables pointing at the executables built from this context')
  const built = verifyExecutables(executables, source, EXECUTABLES[component])
  let toolsProof
  if (component === 'runtime') {
    requireValue(toolsDirectory, 'Runtime needs --tools pointing at a verified local tools context')
    toolsProof = verifyTools(toolsDirectory, resolve(context, 'tools.lock.json'))
  }
  const daemon =
    process.env.DOCKER_HOST ??
    JSON.parse(run('docker', ['context', 'inspect', '--format', '{{json .Endpoints.docker.Host}}']))
  requireValue(daemon.startsWith('unix://'), 'Cloud image builds require an explicitly local Docker daemon')
  const docker = (args, settings = {}) => run('docker', ['--host', daemon, ...args], settings)
  requireArm64(docker(['info', '--format', '{{.Architecture}}']).trim())
  const bases = dockerfileBases(readFileSync(resolve(context, DOCKERFILES[component]), 'utf8')).map(
    (name) => {
      let value
      try {
        value = JSON.parse(docker(['image', 'inspect', name]))[0]
      } catch {
        throw new Error(`Base image must already be cached locally; no pull performed: ${name}`)
      }
      requireValue(value.Architecture === 'arm64' && value.Os === 'linux', `Base must be ARM64: ${name}`)
      return { reference: name, imageId: value.Id }
    }
  )
  const tag = `milo-${component}:${revision}`
  // The default local BuildKit builder, which uses the daemon's own images: the cached, pinned bases. There is
  // no pull/push fallback.
  docker(buildArguments(context, component, revision, tag, { executables, tools: toolsDirectory }), {
    stdio: 'inherit',
    timeout: 1_800_000,
    env: { ...process.env, DOCKER_BUILDKIT: '1', BUILDX_BUILDER: 'default' },
  })
  const inspect = JSON.parse(docker(['image', 'inspect', tag]))[0]
  const imageId = validateImage(inspect, component, revision)
  // The probe runs from its source inside the image, which has no copy of the build scripts.
  const isolated = [
    'run',
    '--rm',
    '--network',
    'none',
    '--read-only',
    '--cap-drop',
    'ALL',
    '--security-opt',
    'no-new-privileges',
  ]
  const result = JSON.parse(
    component === 'worker'
      ? docker([...isolated, '--entrypoint', '/bin/sh', tag, '-c', CONTROL_PROBE], { timeout: 300_000 })
      : docker([
          ...isolated,
          '--entrypoint',
          'bun',
          tag,
          '-e',
          `${readFileSync(PROBE, 'utf8')}\nprobeImage(${JSON.stringify(component)}, ${JSON.stringify(toolsProof.toolsVersion)})\n`,
        ])
  )
  requireValue(
    component === 'worker'
      ? validControlProbe(result, revision)
      : result.revision === revision && result.packageProof.revision === revision,
    component === 'worker'
      ? 'The control image lacks its revision or git, or a command did not start and fail closed'
      : 'Baked image revision mismatch'
  )
  // What the release ships besides its own executables: every OS package installed in the image.
  const query = PACKAGE_QUERIES[component]
  const packages = osPackages(
    query.manager,
    docker([...isolated, '--entrypoint', query.command[0], tag, ...query.command.slice(1)])
  )
  const proof = {
    version: 1,
    component,
    sourceCommit: revision,
    sourceTreeSha256: source.sourceTreeSha256,
    localTag: tag,
    imageId,
    platform: 'linux/arm64',
    bases,
    // The executables the image holds, the same bytes the zips of this commit are built from.
    executables: Object.fromEntries(
      built.files
        .filter((file) => EXECUTABLES[component].includes(file.path))
        .map((file) => [file.path, file.sha256])
    ),
    ...(component === 'worker'
      ? { controlProof: { git: result.git, commands: Object.keys(result.commands) } }
      : { packageProof: result.packageProof }),
    osPackages: packages,
    ...(toolsProof
      ? {
          tools: {
            commit: toolsProof.commit,
            version: toolsProof.toolsVersion,
            lockSha256: toolsProof.lockSha256,
          },
        }
      : {}),
    registryDigest: null,
    verification: 'local-image-only',
    awsVerification: 'not-run',
  }
  writeFileSync(proofPath, JSON.stringify(proof, null, 2) + '\n', { flag: 'wx' })
  return proof
}

main(import.meta.url, (argv) => {
  const args = options(argv, ['context', 'executables', 'component', 'revision', 'proof'])
  const proof = buildImage(resolve(args.context), args.component, args.revision, resolve(args.proof), {
    executables: resolve(args.executables),
    tools: args.tools ? resolve(args.tools) : undefined,
  })
  console.log(
    JSON.stringify({ proof: resolve(args.proof), verification: proof.verification, imageId: proof.imageId })
  )
})
