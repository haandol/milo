import { Template } from 'aws-cdk-lib/assertions'
import { describe, expect, it } from 'vitest'
import { FoundationStack } from '../src/foundation-stack.js'
import { PlatformStack } from '../src/platform-stack.js'
import { testApp } from './support/app.js'

describe("the place of the user's management screen", () => {
  const app = testApp('screen')
  const config = { namespace: 'milo', region: 'us-east-1', model: 'global.openai.gpt-6.1-sol' }
  const env = { region: config.region }
  const foundation = new FoundationStack(app, 'MiloFoundation', { config, env })
  const template = Template.fromStack(new PlatformStack(app, 'MiloPlatform', { config, foundation, env }))
  const bucket = template.findOutputs('WebBucket').WebBucket!.Value.Ref as string

  it('is a private bucket that stays when its stack changes or goes', () => {
    const place = template.toJSON().Resources[bucket]
    expect(place).toMatchObject({
      Type: 'AWS::S3::Bucket',
      DeletionPolicy: 'Retain',
      UpdateReplacePolicy: 'Retain',
    })
    expect(place.Properties.PublicAccessBlockConfiguration).toEqual({
      BlockPublicAcls: true,
      BlockPublicPolicy: true,
      IgnorePublicAcls: true,
      RestrictPublicBuckets: true,
    })
  })

  it('is written by nothing the installation holds', () => {
    // Only its own policy, which lets the distribution read, and the distribution refer to it.
    const references = Object.entries(template.toJSON().Resources as Record<string, { Type: string }>)
      .filter(([id, resource]) => id !== bucket && JSON.stringify(resource).includes(`"${bucket}"`))
      .map(([, resource]) => resource.Type)
    expect(references.toSorted()).toEqual(['AWS::CloudFront::Distribution', 'AWS::S3::BucketPolicy'])
    const [policy] = Object.values(
      template.findResources('AWS::S3::BucketPolicy', { Properties: { Bucket: { Ref: bucket } } })
    )
    const allowed = policy!.Properties.PolicyDocument.Statement.filter(
      (one: { Effect: string }) => one.Effect === 'Allow'
    )
    expect(allowed.map((one: { Action: string }) => one.Action)).toEqual(['s3:GetObject'])
  })

  it('is named by the outputs a user needs to fill it', () => {
    for (const name of ['PublicUrl', 'DistributionId', 'WebBucket'])
      expect(Object.keys(template.findOutputs(name)), name).toEqual([name])
  })
})
