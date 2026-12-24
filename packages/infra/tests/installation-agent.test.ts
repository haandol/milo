import { Template } from 'aws-cdk-lib/assertions'
import { beforeAll, describe, expect, it } from 'vitest'
import { EdgeStack } from '../src/edge-stack.js'
import { FoundationStack } from '../src/foundation-stack.js'
import { PlatformStack } from '../src/platform-stack.js'
import { testApp } from './support/app.js'

type Resource = { Type: string; Properties: Record<string, unknown>; Condition?: string }
type Statement = { Effect: string; Action?: string | string[]; Resource?: unknown; Principal?: unknown }
type Synthesized = {
  Resources: Record<string, Resource>
  Parameters: Record<string, Record<string, unknown>>
  Conditions?: Record<string, unknown>
  Outputs?: Record<string, { Value: unknown; Condition?: string; Export?: { Name: string } }>
}
const CONDITION = 'InstallationAgentIsEnabled'
const SECRET = 'InstallationAgentPassword'
let body: Synthesized
let edge: Synthesized

beforeAll(() => {
  const app = testApp('agent')
  const config = { namespace: 'milo', region: 'ap-northeast-1', model: 'global.openai.gpt-6.1-sol' }
  const foundation = new FoundationStack(app, 'MiloFoundation', { config, env: { region: config.region } })
  const platform = new PlatformStack(app, 'MiloPlatform', {
    config,
    foundation,
    env: { region: config.region },
  })
  const edgeStack = new EdgeStack(app, 'MiloEdge', { namespace: 'milo', env: { region: 'us-east-1' } })
  const foundationBody = Template.fromStack(foundation).toJSON() as Synthesized
  const exports = new Map(
    Object.values(foundationBody.Outputs ?? {})
      .filter((output) => output.Export)
      .map((output) => [output.Export!.Name, output.Value])
  )
  // Foundation's role ARNs, imported into Platform, resolve to the roles they name.
  const platformBody = JSON.parse(JSON.stringify(Template.fromStack(platform).toJSON()), (_key, value) =>
    value && typeof value === 'object' && 'Fn::ImportValue' in value
      ? exports.get((value as { 'Fn::ImportValue': string })['Fn::ImportValue'])
      : value
  ) as Synthesized
  body = {
    Resources: { ...foundationBody.Resources, ...platformBody.Resources },
    Parameters: { ...foundationBody.Parameters, ...platformBody.Parameters },
    Conditions: { ...foundationBody.Conditions, ...platformBody.Conditions },
    Outputs: platformBody.Outputs ?? {},
  }
  edge = Template.fromStack(edgeStack).toJSON() as Synthesized
})

const resources = (type: string) => Object.entries(body.Resources).filter(([, r]) => r.Type === type)
const list = (value: unknown) => (value === undefined ? [] : Array.isArray(value) ? value : [value])
const serialized = (value: unknown) => JSON.stringify(value)
const agentClient = () =>
  resources('AWS::Cognito::UserPoolClient').find(([id]) => id.startsWith('UserPoolInstallationAgent'))!
const writerRole = () =>
  resources('AWS::IAM::Role').find(([id]) => id.startsWith('InstallationAgentBootstrapFunction'))![0]

/** Every IAM statement of the template with the role it applies to: policies, inline role policies, managed policies. */
function statements(template: Synthesized): { owner: string; statement: Statement }[] {
  const found: { owner: string; statement: Statement }[] = []
  for (const [id, resource] of Object.entries(template.Resources)) {
    const documents =
      resource.Type === 'AWS::IAM::Policy' || resource.Type === 'AWS::IAM::ManagedPolicy'
        ? [resource.Properties.PolicyDocument]
        : resource.Type === 'AWS::IAM::Role'
          ? list(resource.Properties.Policies).map(
              (policy) => (policy as { PolicyDocument: unknown }).PolicyDocument
            )
          : []
    const owners =
      resource.Type === 'AWS::IAM::Role'
        ? [id]
        : list(resource.Properties.Roles).map((role) => serialized(role))
    for (const document of documents)
      for (const statement of (document as { Statement: Statement[] }).Statement)
        for (const owner of owners) found.push({ owner, statement })
  }
  return found
}

/** Whether an IAM action pattern covers the action, wildcards included. */
const covers = (pattern: string, action: string) =>
  new RegExp(
    '^' +
      pattern
        .split('*')
        .map((part) => part.replace(/[.?+^$()[\]{}|\\]/g, '\\$&'))
        .join('.*') +
      '$',
    'i'
  ).test(action)
/** Whether a resource could name the agent's secret: a wildcard, a reference to it, or a secret ARN pattern. */
const reaches = (resource: unknown) =>
  list(resource).some((value) => {
    const text = serialized(value)
    return text === '"*"' || text.includes(SECRET) || (text.includes(':secret:') && text.includes('*'))
  })

describe('the installation agent in the platform template', () => {
  it('exists only when the installation command enables it', () => {
    expect(body.Parameters.InstallationAgent).toMatchObject({
      Default: 'disabled',
      AllowedValues: ['enabled', 'disabled'],
    })
    expect(body.Conditions?.[CONDITION]).toEqual({ 'Fn::Equals': [{ Ref: 'InstallationAgent' }, 'enabled'] })
    const agent = Object.entries(body.Resources).filter(([id]) =>
      /^(UserPoolInstallationAgent|InstallationAgent)/.test(id)
    )
    expect(agent.map(([, resource]) => resource.Type).sort()).toEqual(
      [
        'AWS::Cognito::UserPoolClient',
        'AWS::IAM::Policy',
        'AWS::IAM::Role',
        'AWS::Lambda::Function',
        'AWS::Logs::LogGroup',
        'AWS::SecretsManager::ResourcePolicy',
        'AWS::SecretsManager::Secret',
        'Custom::MiloInstallationAgentBootstrap',
      ].sort()
    )
    for (const [id, resource] of agent) expect(resource.Condition, id).toBe(CONDITION)
    for (const id of ['InstallationAgentClientId', 'InstallationAgentUsername', 'InstallationAgentSecretArn'])
      expect(body.Outputs![id]!.Condition, id).toBe(CONDITION)
    // The API alone learns the agent's client and subject, and nothing at all without the agent.
    const api = (
      body.Resources.GoApiFunction!.Properties.Environment as { Variables: Record<string, unknown> }
    ).Variables
    expect(api.MILO_AGENT_CLIENT_ID).toEqual({ 'Fn::If': [CONDITION, { Ref: agentClient()[0] }, ''] })
    expect(api.MILO_AGENT_SUBJECT).toEqual({
      'Fn::If': [CONDITION, { 'Fn::GetAtt': ['InstallationAgentBootstrap', 'Sub'] }, ''],
    })
    for (const name of ['DispatcherFunction', 'ConductorStepFunction', 'SchemaMigrationFunction'])
      expect(serialized(body.Resources[name]!.Properties)).not.toContain('MILO_AGENT_')
  })

  it('gives the agent a client that only admin-password authentication and refresh can use', () => {
    const [, client] = agentClient()
    expect(client.Properties).toMatchObject({
      GenerateSecret: false,
      AllowedOAuthFlowsUserPoolClient: false,
      PreventUserExistenceErrors: 'ENABLED',
      EnableTokenRevocation: true,
    })
    expect([...(client.Properties.ExplicitAuthFlows as string[])].sort()).toEqual([
      'ALLOW_ADMIN_USER_PASSWORD_AUTH',
      'ALLOW_REFRESH_TOKEN_AUTH',
    ])
    for (const key of [
      'AllowedOAuthFlows',
      'AllowedOAuthScopes',
      'CallbackURLs',
      'LogoutURLs',
      'DefaultRedirectURI',
    ])
      expect(client.Properties[key], key).toBeUndefined()
    // The managed login page is branded for the browser client only.
    expect(serialized(resources('AWS::Cognito::ManagedLoginBranding'))).not.toContain(agentClient()[0])
  })

  it('creates the agent without an invitation through a step that may write its secret but never read it', () => {
    const [, step] = resources('Custom::MiloInstallationAgentBootstrap')[0]!
    expect(step.Properties).toMatchObject({
      username: 'installation-agent@milo.invalid',
      secretArn: { Ref: SECRET },
      // It signs in once through the agent's own client to register the TOTP the pool requires.
      clientId: { Ref: agentClient()[0] },
    })
    const writer = writerRole()
    const own = statements(body).filter(({ owner }) => owner === serialized({ Ref: writer }))
    const cognitoGrants = own.filter(({ statement }) =>
      list(statement.Action).some((a) => /^cognito-idp:/i.test(a))
    )
    expect(cognitoGrants).toHaveLength(1)
    expect([...list(cognitoGrants[0]!.statement.Action)].sort()).toEqual(
      [
        'cognito-idp:AdminCreateUser',
        'cognito-idp:AdminDeleteSoftwareToken',
        'cognito-idp:AdminDeleteUser',
        'cognito-idp:AdminGetUser',
        'cognito-idp:AdminInitiateAuth',
        'cognito-idp:AdminSetUserMFAPreference',
        'cognito-idp:AdminSetUserPassword',
      ].sort()
    )
    expect(serialized(cognitoGrants[0]!.statement.Resource)).toContain('UserPool6BA7E5F2')
    const secretGrants = own.filter(({ statement }) =>
      list(statement.Action).some((a) => /^secretsmanager:/i.test(a))
    )
    expect(secretGrants.map(({ statement }) => [statement.Action, statement.Resource])).toEqual([
      ['secretsmanager:PutSecretValue', { Ref: SECRET }],
    ])
  })

  it('lets none of Milo’s roles read the agent password, and the secret refuses its execution roles', () => {
    const readers = [...statements(body), ...statements(edge)].filter(
      ({ statement }) =>
        statement.Effect === 'Allow' &&
        list(statement.Action).some(
          (pattern) =>
            covers(pattern, 'secretsmanager:GetSecretValue') ||
            covers(pattern, 'secretsmanager:BatchGetSecretValue')
        ) &&
        reaches(statement.Resource)
    )
    expect(readers).toEqual([])
    // The managed policies attached are the Lambda basic execution policy and, on the canonical backup's own
    // role, AWS Backup's backup and restore service-role policies; none grants a Secrets Manager read.
    const managed = new Set(
      [...Object.values(body.Resources), ...Object.values(edge.Resources)]
        .filter((resource) => resource.Type === 'AWS::IAM::Role')
        .flatMap((resource) => list(resource.Properties.ManagedPolicyArns).map(serialized))
    )
    for (const arn of managed)
      expect(arn).toMatch(
        /service-role\/(AWSLambdaBasicExecutionRole|AWSBackupServiceRolePolicyForBackup|AWSBackupServiceRolePolicyForRestores)"/
      )
    const [, policy] = resources('AWS::SecretsManager::ResourcePolicy')[0]!
    expect(policy.Properties.SecretId).toEqual({ Ref: SECRET })
    const [deny] = (policy.Properties.ResourcePolicy as { Statement: Record<string, unknown>[] }).Statement
    expect(deny).toMatchObject({
      Effect: 'Deny',
      Action: ['secretsmanager:GetSecretValue', 'secretsmanager:BatchGetSecretValue'],
    })
    const refused = serialized(deny!.Condition)
    const roleOf = (prefix: string) => resources('AWS::IAM::Role').find(([id]) => id.startsWith(prefix))![0]
    for (const role of ['ApiRole', 'WorkerRole', 'CodeRuntimeRole', 'ImageBuilderRole'])
      expect(refused, role).toContain(serialized({ 'Fn::GetAtt': [roleOf(role), 'Arn'] }))
  })
})
