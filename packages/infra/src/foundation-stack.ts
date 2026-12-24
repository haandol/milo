import * as cdk from 'aws-cdk-lib'
import type { Construct } from 'constructs'
import type * as iam from 'aws-cdk-lib/aws-iam'
import { CANONICAL_CLUSTER, INSTALLATION_TAG, type PlatformConfig } from './config.js'
import { foundation, type Foundation } from './foundation.js'

/** Create retained state and ECR repositories before publishing images or creating compute. */
export class FoundationStack extends cdk.Stack {
  readonly data: Foundation

  constructor(scope: Construct, id: string, props: cdk.StackProps & { config: PlatformConfig }) {
    super(scope, id, props)
    cdk.Tags.of(this).add(INSTALLATION_TAG, props.config.namespace)
    this.data = foundation(this, props.config.namespace, props.config.model, props.config.emulator)
    const output = (id: string, value: string) => new cdk.CfnOutput(this, id, { value })
    output('DsqlEndpoint', this.data.cluster.attrEndpoint)
    output('DsqlClusterArn', this.data.cluster.attrResourceArn)
    // The cluster in use, the created one or an adopted one; the installation command gives Platform this
    // endpoint, never through an export, which CloudFormation would refuse to change while Platform imports it.
    output(CANONICAL_CLUSTER.output, this.data.canonicalStore.endpoint)
    output('CanonicalClusterArn', this.data.canonicalStore.arn)
    if (this.data.backup) {
      output('CanonicalBackupVaultName', this.data.backup.vault.backupVaultName)
      // The role AWS Backup backs the cluster up with; it may also restore, so a restore job can use it.
      output('CanonicalBackupRoleArn', (this.data.backup.selection.grantPrincipal as iam.IRole).roleArn)
    }
    output('ArtifactBucket', this.data.artifacts.bucketName)
    output('DataSecretArn', this.data.dataSecret.ref)
    output('ImageBuilderProject', this.data.builder.project.projectName)
    output('BuildSourceBucket', this.data.builder.sources.bucketName)
    // A CodeCommit source role's trust policy names these two: only they may assume a role in SourceRoleArns.
    output('ApiRoleArn', this.data.roles.api.roleArn)
    output('WorkerRoleArn', this.data.roles.worker.roleArn)
    for (const [component, repository] of Object.entries(this.data.repositories)) {
      output(`${component}RepositoryUri`, repository.repositoryUri)
    }
  }
}
