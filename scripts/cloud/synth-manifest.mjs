import { readFileSync, readdirSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import {
  ROOT,
  COMMIT,
  RETAINED_ON_DELETE,
  hash,
  json,
  main,
  newDirectory,
  options,
  requireValue,
  run,
} from './common.mjs'

/** Hash the synthesized templates and record retained-resource intent without claiming deployed identity or readiness. */
export function assemblyManifest(directory, sourceCommit, configurationRevision, imageProofs = []) {
  requireValue(
    COMMIT.test(sourceCommit ?? '') && COMMIT.test(configurationRevision ?? ''),
    'Source/configuration revisions must be 40 hex'
  )
  const assembly = json(join(directory, 'manifest.json'))
  requireValue(!assembly.missing?.length, 'Synthesis must not require AWS context lookups')
  const templates = readdirSync(directory)
    .filter((name) => name.endsWith('.template.json'))
    .sort()
    .map((name) => {
      const bytes = readFileSync(join(directory, name))
      const template = JSON.parse(bytes.toString('utf8'))
      const retained = Object.entries(template.Resources ?? {}).filter(([, resource]) =>
        [
          'AWS::DynamoDB::Table',
          'AWS::S3::Bucket',
          'AWS::SecretsManager::Secret',
          'AWS::ECR::Repository',
        ].includes(resource.Type)
      )
      for (const [id, resource] of retained) {
        requireValue(
          RETAINED_ON_DELETE.has(resource.DeletionPolicy) && resource.UpdateReplacePolicy === 'Retain',
          `Missing retention: ${name}/${id}`
        )
        if (resource.Type === 'AWS::DynamoDB::Table')
          requireValue(
            resource.Properties.DeletionProtectionEnabled === true &&
              resource.Properties.PointInTimeRecoverySpecification?.PointInTimeRecoveryEnabled === true,
            'The canonical table requires deletion protection and point-in-time recovery'
          )
      }
      return {
        file: name,
        sha256: hash(bytes),
        retainedResources: retained.map(([logicalId, resource]) => ({ logicalId, type: resource.Type })),
      }
    })
  requireValue(templates.length >= 3, 'Expected Foundation, Platform and Edge templates')
  for (const proof of imageProofs)
    requireValue(
      proof.version === 1 && proof.verification === 'local-image-only' && proof.platform === 'linux/arm64',
      'Unverified local image proof'
    )
  return {
    version: 1,
    sourceCommit,
    configurationRevision,
    templates,
    images: imageProofs,
    existingResourceAdoption: 'not-verified',
    remotePublication: 'not-performed',
    deployment: 'not-performed',
    awsVerification: 'not-run',
  }
}

main(import.meta.url, (argv) => {
  const args = options(argv, ['out', 'revision', 'configuration'])
  const output = newDirectory(args.out)
  const assembly = join(output, 'assembly')
  run(process.execPath, ['--import', 'tsx', 'packages/infra/src/app.ts'], {
    cwd: ROOT,
    stdio: 'inherit',
    env: { ...process.env, CDK_OUTDIR: assembly },
  })
  const imageProofs = args.images ? json(resolve(args.images)) : []
  requireValue(Array.isArray(imageProofs), '--images must contain an array of local build proofs')
  const manifest = assemblyManifest(assembly, args.revision, args.configuration, imageProofs)
  const head = run('git', ['rev-parse', 'HEAD'], { cwd: ROOT }).trim()
  const clean =
    run('git', ['status', '--porcelain=v1', '--untracked-files=all', '--', '.'], { cwd: ROOT }).trim() === ''
  manifest.sourceEvidence = {
    head,
    clean,
    matchesRequestedCommit: head === args.revision,
    verified: clean && head === args.revision,
  }
  writeFileSync(join(output, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n')
  console.log(JSON.stringify({ manifest: join(output, 'manifest.json'), awsVerification: 'not-run' }))
})
