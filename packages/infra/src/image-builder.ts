import * as cdk from 'aws-cdk-lib'
import * as codebuild from 'aws-cdk-lib/aws-codebuild'
import type * as ecr from 'aws-cdk-lib/aws-ecr'
import * as logs from 'aws-cdk-lib/aws-logs'
import { LAMBDA_PACKAGE_PREFIX } from './lambda-packages.js'
import { retainedBucket } from './retained-bucket.js'
import { BASES, TOOLCHAINS } from './toolchains.js'

/**
 * The build cache: the downloaded toolchains and Go's module and build caches. A key names one immutable cache
 * copy; a new go.sum or toolchain starts a new copy from the most recent one.
 */
const CACHE = '/root/.cache/milo'
const CACHE_PREFIX = 'cache/'
const file = (url: string) => url.slice(url.lastIndexOf('/') + 1)

/** A toolchain as `toolchains.ts` pins it. */
type Toolchain = { version: string; url: string; sha256: string; directory: string; bin: string }

/** The PATH setting that puts `toolchains` first. */
export const toolchainPath = (toolchains: Toolchain[]) =>
  `export PATH=${toolchains.map(({ bin }) => bin).join(':')}:$PATH`

/**
 * The install phase of a build that runs `toolchains`: each archive from the build cache's `downloads/` under
 * `cache`, used only with its pinned digest and otherwise downloaded again, unpacked into /opt and first on PATH.
 * The archives of earlier toolchains leave the cache.
 */
export function toolchainCommands(cache: string, toolchains: Toolchain[] = Object.values(TOOLCHAINS)) {
  const archive = (url: string) => `${cache}/downloads/${file(url)}`
  return [
    [
      'fetch() {',
      '  echo "$2  $1" | sha256sum -c --status 2>/dev/null && return 0',
      '  curl -fsSL "$3" -o "$1" && echo "$2  $1" | sha256sum -c --status',
      '}',
      `mkdir -p ${cache}/downloads`,
      ...toolchains.map(({ url, sha256 }) => `fetch ${archive(url)} ${sha256} ${url} || exit 1`),
      `find ${cache}/downloads -type f ${toolchains.map(({ url }) => `! -name ${file(url)}`).join(' ')} -delete`,
      'rm -rf /opt/go',
      ...toolchains.map(
        ({ url, directory }) =>
          `mkdir -p ${directory} && tar -xf ${archive(url)} -C ${directory} --no-same-owner || exit 1`
      ),
    ].join('\n'),
    toolchainPath(toolchains),
    'bun --version && go version',
  ]
}

/**
 * The installation's ARM64 image builder. The installation command uploads the reviewed source context of one
 * commit (and the tools context) and starts a build. The builder verifies both and builds the Go executables of
 * every requested component once, with the same script as a local build. It builds each requested image
 * natively on ARM64 from those executables with the same checks as a local build and pushes it under its commit
 * tag, and packs each requested Lambda zip from them and writes it once under its commit.
 */
export function imageBuilder(
  stack: cdk.Stack,
  namespace: string,
  repositories: Record<'worker' | 'runtime', ecr.Repository>
) {
  // Uploaded source contexts and build proofs are needed only while a release runs.
  const sources = retainedBucket(stack, 'BuildSources')
  for (const [id, prefix] of [
    ['BuildInputs', 'releases/'],
    ['BuildProofs', 'proofs/'],
  ])
    sources.addLifecycleRule({
      id,
      prefix,
      expiration: cdk.Duration.days(7),
      noncurrentVersionExpiration: cdk.Duration.days(1),
    })
  // A cache copy is never updated once made, so an unused one expires; the next build starts a new one.
  sources.addLifecycleRule({
    id: 'BuildCache',
    prefix: CACHE_PREFIX,
    expiration: cdk.Duration.days(30),
    noncurrentVersionExpiration: cdk.Duration.days(1),
  })
  // A deployed function names its zip, and a rollback deploys an earlier one again, so the zips are kept.
  sources.addLifecycleRule({
    id: 'LambdaPackages',
    prefix: LAMBDA_PACKAGE_PREFIX,
    noncurrentVersionExpiration: cdk.Duration.days(1),
  })
  const registry = `${stack.account}.dkr.ecr.${stack.region}.${stack.urlSuffix}`
  // A group of its own, kept as long as the installation's component logs and deleted with the stack; the
  // group CodeBuild would create by itself (`/aws/codebuild/<project>`) would never expire.
  const logGroup = new logs.LogGroup(stack, 'ImageBuilderLogs', {
    retention: logs.RetentionDays.ONE_MONTH,
    removalPolicy: cdk.RemovalPolicy.DESTROY,
  })
  const project = new codebuild.Project(stack, 'ImageBuilder', {
    projectName: `${namespace}-image-builder`,
    description: 'Builds Milo release images natively on ARM64 from a verified source context.',
    source: codebuild.Source.s3({ bucket: sources, path: 'releases/' }),
    environment: {
      buildImage: codebuild.LinuxArmBuildImage.AMAZON_LINUX_2023_STANDARD_3_0,
      computeType: codebuild.ComputeType.LARGE,
      privileged: true,
    },
    timeout: cdk.Duration.minutes(30),
    logging: { cloudWatch: { logGroup } },
    // The cache lives in the builder's own bucket, so any build host reuses it.
    cache: codebuild.Cache.bucket(sources, { prefix: CACHE_PREFIX.slice(0, -1) }),
    environmentVariables: {
      MILO_REGISTRY: { value: registry },
      MILO_PACKAGE_BUCKET: { value: sources.bucketName },
    },
    buildSpec: codebuild.BuildSpec.fromObject({
      version: '0.2',
      env: { variables: { GOMODCACHE: `${CACHE}/go-mod`, GOCACHE: `${CACHE}/go-build` } },
      phases: {
        install: { commands: toolchainCommands(CACHE) },
        pre_build: {
          commands: [
            'if [ -n "$MILO_COMPONENTS" ]; then aws ecr get-login-password | docker login --username AWS --password-stdin "$MILO_REGISTRY"; fi',
            // Only the bases of the images this build makes, each by its pinned digest.
            ...Object.entries(BASES).map(
              ([component, bases]) =>
                `case " $MILO_COMPONENTS " in *" ${component} "*) ${bases
                  .map((base) => `docker pull --platform linux/arm64 ${base}`)
                  .join(' && ')} || exit 1 ;; esac`
            ),
          ],
        },
        build: {
          commands: [
            toolchainPath(Object.values(TOOLCHAINS)),
            'test -n "$MILO_REVISION" && test -n "$MILO_COMPONENTS$MILO_ZIPS"',
            'mkdir -p proofs zips',
            // Every zip and image of the release takes its executables from this one build.
            'bun context/scripts/cloud/build-go.mjs --context context --revision "$MILO_REVISION" --components "$MILO_COMPONENTS $MILO_ZIPS" --out executables',
            'cp executables/.milo-executables.json proofs/executables.json',
            [
              // The Code Runtime builds alongside the control image; every image is verified exactly as a local
              // build would.
              'build() {',
              '  tools=""; if [ "$1" = runtime ]; then tools="--tools tools"; fi',
              '  bun context/scripts/cloud/build-image.mjs --context context --executables executables --component "$1" --revision "$MILO_REVISION" --proof "proofs/$1.json" $tools || return 1',
              `  docker tag "milo-$1:$MILO_REVISION" "$MILO_REGISTRY/${namespace}/$1:$MILO_REVISION" || return 1`,
              `  docker push "$MILO_REGISTRY/${namespace}/$1:$MILO_REVISION" || return 1`,
              '}',
              // A commit's zip is written once, with its SHA-256 for S3 to check: another build of the same commit
              // must have made the same bytes.
              'lambda_zip() {',
              `  key="${LAMBDA_PACKAGE_PREFIX}$1/$MILO_REVISION.zip"`,
              '  bun context/scripts/cloud/build-zip.mjs --context context --executables executables --component "$1" --revision "$MILO_REVISION" --out "zips/$1.zip" --proof "proofs/$1.json" || return 1',
              `  digest=$(bun -p "JSON.parse(require('node:fs').readFileSync(process.argv[1], 'utf8')).codeSha256" "proofs/$1.json") || return 1`,
              '  if existing=$(aws s3api head-object --bucket "$MILO_PACKAGE_BUCKET" --key "$key" --checksum-mode ENABLED --query ChecksumSHA256 --output text 2>/dev/null); then',
              '    [ "$existing" = "$digest" ] || { echo "$key already holds a different build"; return 1; }',
              '  else',
              '    aws s3api put-object --bucket "$MILO_PACKAGE_BUCKET" --key "$key" --body "zips/$1.zip" --checksum-algorithm SHA256 --checksum-sha256 "$digest" --if-none-match "*" > /dev/null || return 1',
              '  fi',
              '}',
              'runtime=""',
              'case " $MILO_COMPONENTS " in *" runtime "*) (build runtime > runtime.log 2>&1) & runtime=$! ;; esac',
              'for component in $MILO_ZIPS; do lambda_zip "$component" || exit 1; done',
              'for component in $MILO_COMPONENTS; do',
              '  if [ "$component" != runtime ]; then build "$component" || exit 1; fi',
              'done',
              'if [ -n "$runtime" ]; then status=0; wait "$runtime" || status=$?; cat runtime.log; [ "$status" = 0 ] || exit 1; fi',
            ].join('\n'),
          ],
        },
      },
      // Keyed by the toolchains and go.sum; a new key starts from the most recent copy of any key.
      cache: {
        key: `milo-bun${TOOLCHAINS.bun.version}-go${TOOLCHAINS.go.version}-$(codebuild-hash-files context/server/go.sum)`,
        'fallback-keys': ['milo-'],
        paths: [`${CACHE}/**/*`],
      },
      artifacts: { files: ['proofs/*.json'], 'discard-paths': 'yes' },
    }),
    artifacts: codebuild.Artifacts.s3({
      bucket: sources,
      path: 'proofs',
      includeBuildId: true,
      packageZip: false,
    }),
  })
  sources.grantReadWrite(project)
  for (const repository of Object.values(repositories)) repository.grantPullPush(project)
  return { sources, project }
}
