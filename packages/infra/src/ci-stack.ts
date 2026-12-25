import * as cdk from 'aws-cdk-lib'
import * as codebuild from 'aws-cdk-lib/aws-codebuild'
import * as codecommit from 'aws-cdk-lib/aws-codecommit'
import * as events from 'aws-cdk-lib/aws-events'
import * as targets from 'aws-cdk-lib/aws-events-targets'
import * as iam from 'aws-cdk-lib/aws-iam'
import * as logs from 'aws-cdk-lib/aws-logs'
import * as s3 from 'aws-cdk-lib/aws-s3'
import type { Construct } from 'constructs'
import { REPOSITORY_NAME_PATTERN } from './ci-config.js'
import { toolchainCommands } from './image-builder.js'
import { TOOLCHAINS } from './toolchains.js'

/**
 * The official Playwright image of the `@playwright/test` version the repository locks, pinned by digest: the
 * browser checks run in it (scripts/browser-container.mjs), since Playwright installs no browser dependencies on
 * Amazon Linux.
 */
export const BROWSER_IMAGE =
  'mcr.microsoft.com/playwright:v1.62.1-noble@sha256:dcc5531e97840b9b5e794f2814476b21571c5124a3fca2267d73041f56e7580e'
/** The verification report `pnpm verify` writes, which the pull request comment names the failed checks from. */
const REPORT = '/tmp/milo-verify.json'
const CACHE = '/root/.cache/milo-ci'
const CACHE_PREFIX = 'cache'

/**
 * Runs `pnpm verify` (scripts/verify.mjs) on every commit pushed to a branch of the Milo source repository and on
 * every pull request created or updated in it, in an ARM64 CodeBuild project, and comments the result on the pull
 * request. The repository is the deployment's `RepositoryName`: the stack creates it only with
 * `CreateRepository=true`, which the deployment command passes only when no repository of that name exists, and
 * keeps it when the stack goes. An existing repository is used as it is.
 */
export class CiStack extends cdk.Stack {
  constructor(scope: Construct, id: string, props: cdk.StackProps = {}) {
    super(scope, id, {
      description: 'Milo development CI: pnpm verify on every pushed commit and pull request in CodeCommit.',
      ...props,
    })
    const name = new cdk.CfnParameter(this, 'RepositoryName', {
      type: 'String',
      allowedPattern: REPOSITORY_NAME_PATTERN,
      description: 'The CodeCommit repository holding the Milo source.',
    }).valueAsString
    const create = new cdk.CfnCondition(this, 'CreatesRepository', {
      expression: cdk.Fn.conditionEquals(
        new cdk.CfnParameter(this, 'CreateRepository', {
          type: 'String',
          allowedValues: ['true', 'false'],
          description: 'true only when no repository of that name exists; an existing one is never owned.',
        }).valueAsString,
        'true'
      ),
    })
    const created = new codecommit.CfnRepository(this, 'Repository', {
      repositoryName: name,
      repositoryDescription: 'Milo source',
    })
    created.cfnOptions.condition = create
    // The repository holds the source: leaving the stack, or a replacement, keeps it.
    created.applyRemovalPolicy(cdk.RemovalPolicy.RETAIN)
    // Created here or adopted, the repository is known by its name alone.
    const repository = codecommit.Repository.fromRepositoryName(this, 'Source', name)

    const cache = new s3.Bucket(this, 'Cache', {
      blockPublicAccess: s3.BlockPublicAccess.BLOCK_ALL,
      enforceSSL: true,
      encryption: s3.BucketEncryption.S3_MANAGED,
      objectOwnership: s3.ObjectOwnership.BUCKET_OWNER_ENFORCED,
      removalPolicy: cdk.RemovalPolicy.RETAIN,
      // A cache copy is never updated once made, so an unused one expires; the next build starts a new one.
      lifecycleRules: [{ prefix: `${CACHE_PREFIX}/`, expiration: cdk.Duration.days(30) }],
    })
    const logGroup = new logs.LogGroup(this, 'BuildLogs', {
      retention: logs.RetentionDays.ONE_MONTH,
      removalPolicy: cdk.RemovalPolicy.DESTROY,
    })
    const path = `export PATH=${TOOLCHAINS.node.bin}:${TOOLCHAINS.go.bin}:$PATH`
    const project = new codebuild.Project(this, 'Verify', {
      description: 'Runs pnpm verify natively on ARM64 for a commit of the Milo source repository.',
      source: codebuild.Source.codeCommit({ repository }),
      environment: {
        buildImage: codebuild.LinuxArmBuildImage.AMAZON_LINUX_2023_STANDARD_3_0,
        computeType: codebuild.ComputeType.LARGE,
        // Docker runs the compose services, the Code Runtime's development image and the browser image.
        privileged: true,
      },
      timeout: cdk.Duration.minutes(90),
      cache: codebuild.Cache.bucket(cache, { prefix: CACHE_PREFIX }),
      logging: { cloudWatch: { logGroup } },
      environmentVariables: { MILO_REPOSITORY: { value: name } },
      buildSpec: codebuild.BuildSpec.fromObject({
        version: '0.2',
        env: {
          variables: {
            GOMODCACHE: `${CACHE}/go-mod`,
            GOCACHE: `${CACHE}/go-build`,
            // The release's Go; go.mod never switches it to another toolchain.
            GOTOOLCHAIN: 'local',
            // The build host has no AppArmor; Docker's masked /proc still stops bubblewrap's new proc mount, so the
            // runtime service takes the runtime-only override (compose.unconfined.yaml). The repository seccomp
            // profile, cap_drop ALL and no-new-privileges stay.
            MILO_LOCAL_SANDBOX: 'unconfined',
            // The runtime service runs as the image's unprivileged user, as on a developer's host, not as root.
            MILO_LOCAL_UID: '1000',
            MILO_LOCAL_GID: '1000',
            MILO_BROWSER_IMAGE: BROWSER_IMAGE,
          },
        },
        phases: {
          // Everything runs in the build phase, so post_build reports any failure on the pull request.
          build: {
            commands: [
              ...toolchainCommands(CACHE),
              // The Code Runtime's sandbox tests run commands through bubblewrap on the build host, which has none.
              'dnf install -y --quiet bubblewrap util-linux && /usr/bin/bwrap --version',
              // The pnpm release package.json's packageManager names.
              `npm install --global --no-fund --no-audit "$(node -p "require('./package.json').packageManager")" && pnpm --version`,
              [
                // The local DynamoDB and object store exactly as compose.yaml defines them, and the browser
                // image, while the dependencies install.
                'docker compose up -d --build --wait dynamodb-test objects > /tmp/milo-services.log 2>&1 & services=$!',
                'docker pull --quiet "$MILO_BROWSER_IMAGE" > /tmp/milo-browser.log 2>&1 & browser=$!',
                `pnpm install --frozen-lockfile --store-dir ${CACHE}/pnpm-store || exit 1`,
                // The pinned tools the ontology test and the runtime image read; the runtime's local secret files.
                'pnpm tools:prepare || exit 1',
                'pnpm run setup || exit 1',
                'wait "$services" || { cat /tmp/milo-services.log; exit 1; }',
                'wait "$browser" || { cat /tmp/milo-browser.log; exit 1; }',
              ].join('\n'),
              path,
              [
                // The checks run as an unprivileged user: the Code Runtime sandbox refuses to isolate as root,
                // as it is refused in the image. The user reaches the build's Docker daemon, sources and caches.
                // The build image may already hold a user of the compose runtime's uid; that one is used.
                'getent passwd 1000 > /dev/null || useradd --create-home --uid 1000 milo',
                'checker=$(getent passwd 1000 | cut -d: -f1) && mkdir -p "$(getent passwd 1000 | cut -d: -f6)"',
                'chmod 755 /root && chmod 666 /var/run/docker.sock',
                `chown -R 1000:"$(id -g "$checker")" "$CODEBUILD_SRC_DIR" ${CACHE} "$(getent passwd 1000 | cut -d: -f6)"`,
                `runuser -u "$checker" -- env PATH="$PATH" pnpm verify --report ${REPORT}`,
              ].join('\n'),
            ],
          },
          post_build: {
            commands: [
              'if [ "$CODEBUILD_BUILD_SUCCEEDING" != 1 ]; then docker compose logs --no-color --tail 100 dynamodb-test objects || true; fi',
              [
                // A pull request build answers on the pull request; a push build's result is the build's status.
                'if [ -n "$MILO_PULL_REQUEST_ID" ]; then',
                '  if [ "$CODEBUILD_BUILD_SUCCEEDING" = 1 ]; then result=passed; else result=failed; fi',
                `  failed=$(node -e 'const report = JSON.parse(require("node:fs").readFileSync(process.argv[1], "utf8")); console.log(report.results.filter((item) => item.status === "failed").map((item) => item.check).join(", "))' ${REPORT} 2>/dev/null)`,
                '  content="Milo CI $result: pnpm verify on $MILO_SOURCE_COMMIT${failed:+ (failed: $failed)}. Build: $CODEBUILD_BUILD_URL"',
                '  aws codecommit post-comment-for-pull-request --repository-name "$MILO_REPOSITORY" --pull-request-id "$MILO_PULL_REQUEST_ID" --before-commit-id "$MILO_DESTINATION_COMMIT" --after-commit-id "$MILO_SOURCE_COMMIT" --client-request-token "$CODEBUILD_BUILD_ID" --content "$content" > /dev/null || echo "The result could not be commented on pull request $MILO_PULL_REQUEST_ID."',
                'fi',
              ].join('\n'),
            ],
          },
        },
        // Keyed by the toolchains, go.sum and the lockfile; a new key starts from the most recent copy of any key.
        cache: {
          key: `milo-ci-node${TOOLCHAINS.node.version}-go${TOOLCHAINS.go.version}-$(codebuild-hash-files server/go.sum)-$(codebuild-hash-files pnpm-lock.yaml)`,
          'fallback-keys': ['milo-ci-'],
          paths: [`${CACHE}/**/*`],
        },
      }),
    })
    // A build may comment on the repository's pull requests and nothing else of it besides reading it.
    project.addToRolePolicy(
      new iam.PolicyStatement({
        actions: ['codecommit:PostCommentForPullRequest'],
        resources: [repository.repositoryArn],
      })
    )

    const variable = (name: string, path: string) => ({
      name,
      value: events.EventField.fromPath(path),
      type: 'PLAINTEXT',
    })
    // Every commit a branch receives, by the commit itself.
    new events.Rule(this, 'BranchCommits', {
      description: 'Verifies every commit pushed to a branch of the Milo source repository.',
      eventPattern: {
        source: ['aws.codecommit'],
        detailType: ['CodeCommit Repository State Change'],
        resources: [repository.repositoryArn],
        detail: { event: ['referenceCreated', 'referenceUpdated'], referenceType: ['branch'] },
      },
      targets: [
        new targets.CodeBuildProject(project, {
          event: events.RuleTargetInput.fromObject({
            sourceVersion: events.EventField.fromPath('$.detail.commitId'),
          }),
        }),
      ],
    })
    // Every pull request created or updated, by its source commit, with what the comment names.
    new events.Rule(this, 'PullRequests', {
      description:
        'Verifies the source commit of every pull request created or updated in the Milo source repository.',
      eventPattern: {
        source: ['aws.codecommit'],
        detailType: ['CodeCommit Pull Request State Change'],
        resources: [repository.repositoryArn],
        detail: { event: ['pullRequestCreated', 'pullRequestSourceBranchUpdated'] },
      },
      targets: [
        new targets.CodeBuildProject(project, {
          event: events.RuleTargetInput.fromObject({
            sourceVersion: events.EventField.fromPath('$.detail.sourceCommit'),
            environmentVariablesOverride: [
              variable('MILO_PULL_REQUEST_ID', '$.detail.pullRequestId'),
              variable('MILO_SOURCE_COMMIT', '$.detail.sourceCommit'),
              variable('MILO_DESTINATION_COMMIT', '$.detail.destinationCommit'),
            ],
          }),
        }),
      ],
    })

    const output = (id: string, value: string) => new cdk.CfnOutput(this, id, { value })
    output('ProjectName', project.projectName)
    output('LogGroupName', logGroup.logGroupName)
    output('RepositoryCloneUrlGrc', `codecommit::${this.region}://${name}`)
  }
}
