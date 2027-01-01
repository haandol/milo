// The changes the connection test makes to its own copy of the synthesized templates, each for something AWS
// Emulator does not do as AWS does. The templates an installation deploys are never changed for the emulator, and
// everything not listed here is deployed as synthesized.
import { requireValue } from '../cloud/common.mjs'
import { FUNCTION_URL, USER_POOL_MFA, forwarding } from './functions.mjs'

/** Milo's functions by logical ID: the executable each runs and whether it answers a stream. */
export const SERVER_FUNCTIONS = {
  ApiFunction: { command: 'api', streaming: true },
  DispatcherFunction: { command: 'dispatcher', streaming: false },
  ConductorStepFunction: { command: 'conductor-step', streaming: false },
}
/** The custom resources that run Milo's deploy-step executable, each through a function of its own. */
const DEPLOY_STEPS = [
  'OperatorBootstrap',
  'InstallationAgentBootstrap',
  'CodeRuntimeLogRetention',
  'SharedObservability',
]

const ofType = (template, type) =>
  Object.entries(template.Resources).filter(([, resource]) => resource.Type === type)

/** The logical ID of the function a custom resource calls. */
function functionOf(template, id) {
  requireValue(template.Resources[id], `The Platform template has no ${id}`)
  return template.Resources[id].Properties.ServiceToken['Fn::GetAtt'][0]
}

/** Every one of Milo's functions of the adjusted Platform template by logical ID: its name and the executable it runs. */
export const serverFunctions = (template) => ({
  ...Object.fromEntries(
    Object.entries(SERVER_FUNCTIONS).map(([id, { command }]) => [
      id,
      { command, name: template.Resources[id].Properties.FunctionName },
    ])
  ),
  ...Object.fromEntries(
    DEPLOY_STEPS.map((step) => {
      const id = functionOf(template, step)
      return [id, { command: 'deploy-step', name: template.Resources[id].Properties.FunctionName }]
    })
  ),
})

/**
 * Add a custom resource of the test's own to `template`: a function that runs `code` and may call `actions`. Answers
 * the resource's service token.
 */
function addStep(template, name, code, actions) {
  template.Resources[`${name}Role`] = {
    Type: 'AWS::IAM::Role',
    Properties: {
      AssumeRolePolicyDocument: {
        Version: '2012-10-17',
        Statement: [
          { Effect: 'Allow', Principal: { Service: 'lambda.amazonaws.com' }, Action: 'sts:AssumeRole' },
        ],
      },
      Policies: [
        {
          PolicyName: name,
          PolicyDocument: {
            Version: '2012-10-17',
            Statement: [{ Effect: 'Allow', Action: actions, Resource: '*' }],
          },
        },
      ],
    },
  }
  template.Resources[`${name}Function`] = {
    Type: 'AWS::Lambda::Function',
    Properties: {
      Runtime: 'nodejs22.x',
      Handler: 'index.handler',
      Timeout: 60,
      Role: { 'Fn::GetAtt': [`${name}Role`, 'Arn'] },
      Environment: { Variables: { AWS_LAMBDA_NODEJS_NO_GLOBAL_AWSLAMBDA: '1' } },
      Code: { ZipFile: code },
    },
  }
  return { 'Fn::GetAtt': [`${name}Function`, 'Arn'] }
}

/** A template parameter's default as the number CloudFormation would convert its reference to. */
function numberOf(template, value) {
  return value?.Ref ? Number(template.Parameters[value.Ref].Default) : value
}

/**
 * Every change with its reason, which the command prints. `apply` changes the template in place and answers how
 * many places it changed, so that one that no longer finds its place is noticed (see `adjust`).
 */
export const ADJUSTMENTS = [
  {
    stack: 'foundation',
    what: 'the recovery period of the canonical table is written as a number',
    why: "the emulator's CloudFormation does not convert a Number parameter to the table's integer property",
    apply(template) {
      const tables = ofType(template, 'AWS::DynamoDB::Table')
      for (const [, { Properties }] of tables) {
        const recovery = Properties.PointInTimeRecoverySpecification
        recovery.RecoveryPeriodInDays = numberOf(template, recovery.RecoveryPeriodInDays)
      }
      return tables.length
    },
  },
  {
    stack: 'edge',
    what: 'the web ACL only counts requests to a loopback host',
    why: "the emulator's distribution is at 127.0.0.1, which the managed rule Host_localhost_HEADER blocks",
    apply(template) {
      const groups = ofType(template, 'AWS::WAFv2::WebACL')
        .flatMap(([, { Properties }]) => Properties.Rules)
        .map((rule) => rule.Statement.ManagedRuleGroupStatement)
        .filter((group) => group.Name === 'AWSManagedRulesKnownBadInputsRuleSet')
      for (const group of groups)
        group.RuleActionOverrides = [
          ...(group.RuleActionOverrides ?? []),
          { Name: 'Host_localhost_HEADER', ActionToUse: { Count: {} } },
        ]
      return groups.length
    },
  },
  {
    stack: 'platform',
    what: "the user pool's required authenticator app is set through the Cognito API",
    why: "the emulator's CloudFormation refuses MFA without SMS, which AWS accepts for authenticator apps",
    apply(template) {
      const pools = ofType(template, 'AWS::Cognito::UserPool').filter(
        ([, { Properties }]) => JSON.stringify(Properties.EnabledMfas) === '["SOFTWARE_TOKEN_MFA"]'
      )
      if (!pools.length) return 0
      const ServiceToken = addStep(template, 'ConnectionsUserPoolMfa', USER_POOL_MFA, [
        'cognito-idp:SetUserPoolMfaConfig',
      ])
      for (const [id, { Properties }] of pools) {
        const { MfaConfiguration } = Properties
        delete Properties.MfaConfiguration
        delete Properties.EnabledMfas
        const step = `${id}Mfa`
        template.Resources[step] = {
          Type: 'Custom::ConnectionsUserPoolMfa',
          Properties: { ServiceToken, UserPoolId: { Ref: id }, MfaConfiguration },
        }
        // A step that signs a user in finds the pool as AWS would have created it.
        for (const resource of Object.values(template.Resources))
          if (resource.Properties?.userPoolId?.Ref === id)
            resource.DependsOn = [resource.DependsOn ?? [], step].flat()
      }
      return pools.length
    },
  },
  {
    stack: 'platform',
    what: "Milo's functions pass each event to Milo's executable, which runs beside the emulator with the function's environment and role",
    why: 'the emulator runs only Node.js and Python functions, neither provided.al2023 nor container images',
    apply(template) {
      const steps = DEPLOY_STEPS.map((step) => {
        const id = functionOf(template, step)
        // The relay finds a function's events by its name, which CloudFormation would choose.
        template.Resources[id].Properties.FunctionName = `connections-${step}`
        return [id, { streaming: false }]
      })
      const functions = [...Object.entries(SERVER_FUNCTIONS), ...steps]
      for (const [id, { streaming }] of functions) {
        const properties = template.Resources[id]?.Properties
        requireValue(properties, `The Platform template has no ${id}`)
        delete properties.PackageType
        delete properties.ImageConfig
        properties.Runtime = 'nodejs22.x'
        properties.Handler = 'index.handler'
        properties.Code = { ZipFile: forwarding(streaming) }
      }
      for (const [, { Properties }] of ofType(template, 'AWS::Lambda::Version')) delete Properties.CodeSha256
      return functions.length
    },
  },
  {
    stack: 'platform',
    what: "the API's Function URL is created through the Lambda API",
    why: "the emulator's CloudFormation reports a Function URL as created without creating it",
    apply(template) {
      const urls = ofType(template, 'AWS::Lambda::Url')
      if (!urls.length) return 0
      const ServiceToken = addStep(template, 'ConnectionsFunctionUrl', FUNCTION_URL, [
        'lambda:CreateFunctionUrlConfig',
        'lambda:UpdateFunctionUrlConfig',
      ])
      for (const [, url] of urls) {
        url.Type = 'Custom::ConnectionsFunctionUrl'
        url.Properties = { ServiceToken, ...url.Properties }
      }
      return urls.length
    },
  },
  {
    stack: 'platform',
    what: "CloudFront's invoke permission does not say that it holds only through the Function URL",
    why: 'the emulator does not apply InvokedViaFunctionUrl',
    apply(template) {
      const permissions = ofType(template, 'AWS::Lambda::Permission').filter(
        ([, { Properties }]) => 'InvokedViaFunctionUrl' in Properties
      )
      for (const [, { Properties }] of permissions) delete Properties.InvokedViaFunctionUrl
      return permissions.length
    },
  },
]

/** Apply every adjustment of one stack to its template, in place; one that finds nothing to change is an error. */
export function adjust(stack, template) {
  for (const adjustment of ADJUSTMENTS.filter((one) => one.stack === stack))
    requireValue(
      adjustment.apply(template) > 0,
      `The ${stack} template has nothing left to adjust for: ${adjustment.what}. Remove the adjustment.`
    )
  return template
}
