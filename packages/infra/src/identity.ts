import * as cdk from 'aws-cdk-lib'
import * as cognito from 'aws-cdk-lib/aws-cognito'
import * as iam from 'aws-cdk-lib/aws-iam'
import * as secrets from 'aws-cdk-lib/aws-secretsmanager'
import { AGENT_PASSWORD_RESOURCE, AGENT_VALUES } from './config.js'
import { deployStep } from './deploy-step.js'
import { optionalEmail } from './contracts.js'

/**
 * Public authorization-code client; the parent API owns S256 PKCE, state and secure session cookies. When the
 * installation agent is enabled, its user, dedicated client and password secret are created as well; `readers`
 * are Milo's own execution roles, which the secret's policy refuses outright.
 */
export function identity(stack: cdk.Stack, namespace: string, publicUrl: string, readers: string[]) {
  const domainPrefix = new cdk.CfnParameter(stack, 'CognitoDomainPrefix', {
    type: 'String',
    default: '',
    allowedPattern: '^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)?$',
    description:
      'Cognito Managed Login domain prefix. Empty derives a unique one from the namespace, account and Region.',
  })
  // Without a chosen prefix, the namespace, account and Region make one no other installation uses.
  const chosen = new cdk.CfnCondition(stack, 'CognitoDomainPrefixChosen', {
    expression: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(domainPrefix.valueAsString, '')),
  })
  const prefix = cdk.Fn.conditionIf(
    chosen.logicalId,
    domainPrefix.valueAsString,
    cdk.Fn.join('-', [namespace, stack.account, stack.region])
  ).toString()
  const pool = new cognito.UserPool(stack, 'UserPool', {
    userPoolName: `${namespace}-users`,
    featurePlan: cognito.FeaturePlan.ESSENTIALS,
    selfSignUpEnabled: false,
    signInAliases: { email: true },
    autoVerify: { email: true },
    standardAttributes: { email: { required: true, mutable: true } },
    accountRecovery: cognito.AccountRecovery.EMAIL_ONLY,
    // Every user signs in with a password and an authenticator app's code; managed login enrolls a user without
    // one at the next sign-in. No SMS or email factor (email already recovers the password) and no remembered
    // devices. Both settings change the retained pool in place.
    mfa: cognito.Mfa.REQUIRED,
    mfaSecondFactor: { otp: true, sms: false, email: false },
    passwordPolicy: {
      minLength: 14,
      requireLowercase: true,
      requireUppercase: true,
      requireDigits: true,
      requireSymbols: true,
      tempPasswordValidity: cdk.Duration.days(7),
    },
    deletionProtection: true,
    removalPolicy: cdk.RemovalPolicy.RETAIN,
  })
  const client = pool.addClient('Browser', {
    generateSecret: false,
    preventUserExistenceErrors: true,
    enableTokenRevocation: true,
    authFlows: { userPassword: false, userSrp: false, adminUserPassword: false, custom: false },
    supportedIdentityProviders: [cognito.UserPoolClientIdentityProvider.COGNITO],
    oAuth: {
      flows: { authorizationCodeGrant: true },
      scopes: [cognito.OAuthScope.OPENID, cognito.OAuthScope.EMAIL, cognito.OAuthScope.PROFILE],
      callbackUrls: [`${publicUrl}/api/auth/callback`],
      logoutUrls: [`${publicUrl}/`],
    },
  })
  const domain = pool.addDomain('ManagedLogin', {
    cognitoDomain: { domainPrefix: prefix },
    managedLoginVersion: cognito.ManagedLoginVersion.NEWER_MANAGED_LOGIN,
  })
  const branding = new cognito.CfnManagedLoginBranding(stack, 'ManagedLoginBranding', {
    userPoolId: pool.userPoolId,
    clientId: client.userPoolClientId,
    useCognitoProvidedValues: true,
  })
  branding.node.addDependency(domain)
  // The first operator comes from the installation command's email: created once, without an invitation.
  const { parameter: operatorEmail, given: bootstrapOperator } = optionalEmail(
    stack,
    'OperatorEmail',
    'Email of the first installation operator. Its temporary password is written to Parameter Store; empty creates none.'
  )
  const passwordParameter = `/${namespace}/operator/initial-password`
  const operator = deployStep(stack, 'OperatorBootstrap', {
    asset: 'operator-bootstrap',
    description: 'Creates the first Milo operator once and stores its temporary password in Parameter Store.',
    timeout: cdk.Duration.minutes(2),
    properties: {
      userPoolId: pool.userPoolId,
      email: operatorEmail.valueAsString,
      parameterName: passwordParameter,
    },
  })
  operator.handler.addToRolePolicy(
    new iam.PolicyStatement({
      actions: ['cognito-idp:AdminGetUser', 'cognito-idp:AdminCreateUser'],
      resources: [pool.userPoolArn],
    })
  )
  operator.handler.addToRolePolicy(
    new iam.PolicyStatement({
      actions: ['ssm:PutParameter'],
      resources: [
        stack.formatArn({ service: 'ssm', resource: 'parameter', resourceName: passwordParameter.slice(1) }),
      ],
    })
  )
  for (const node of [operator.resource, operator.handler, operator.handler.role!, operator.logs])
    for (const child of node.node.findAll())
      if (child instanceof cdk.CfnResource) child.cfnOptions.condition = bootstrapOperator
  const operatorSubject = cdk.Fn.conditionIf(
    bootstrapOperator.logicalId,
    operator.resource.getAttString('Sub'),
    ''
  ).toString()
  const agent = installationAgent(stack, namespace, pool, readers)
  return {
    pool,
    client,
    domain,
    operatorSubject,
    operatorPasswordParameter: passwordParameter,
    agent,
    environment: {
      MILO_COGNITO_ISSUER: `https://cognito-idp.${stack.region}.${stack.urlSuffix}/${pool.userPoolId}`,
      MILO_COGNITO_CLIENT_ID: client.userPoolClientId,
      MILO_COGNITO_DOMAIN: domain.baseUrl(),
    },
  }
}

/**
 * The installation agent, created only when the installation command enables it: a non-human user of this pool
 * created without an invitation, a dedicated client that allows nothing but server-side admin-password
 * authentication and refresh (no managed login, no OAuth flow, no callback), and a secret in this account holding
 * the user's random password and the TOTP secret the pool's required MFA asks it for. That TOTP is no second
 * factor: whoever reads the secret has both. Whoever may read that secret through IAM may act as the agent, so no execution role
 * Milo creates is granted it, and the secret's own policy refuses Milo's execution roles; only the deploy step
 * that writes it may put a value. The API receives the client and the user's subject and accepts the agent's ID
 * tokens only from them.
 */
function installationAgent(stack: cdk.Stack, namespace: string, pool: cognito.UserPool, readers: string[]) {
  const choice = new cdk.CfnParameter(stack, 'InstallationAgent', {
    type: 'String',
    allowedValues: [...AGENT_VALUES],
    default: 'disabled',
    description:
      'Create the installation agent: a non-human Cognito user, its admin-password-only client and its password and TOTP secret. Disabled creates none of them.',
  })
  const enabled = new cdk.CfnCondition(stack, 'InstallationAgentIsEnabled', {
    expression: cdk.Fn.conditionEquals(choice.valueAsString, 'enabled'),
  })
  const client = pool.addClient('InstallationAgent', {
    generateSecret: false,
    preventUserExistenceErrors: true,
    enableTokenRevocation: true,
    disableOAuth: true,
    authFlows: { adminUserPassword: true, userPassword: false, userSrp: false, custom: false },
    supportedIdentityProviders: [cognito.UserPoolClientIdentityProvider.COGNITO],
    // A short token bounds how long one obtained before the user was disabled in Cognito stays usable; Milo
    // refuses a user disabled in Milo from its next request whatever the token.
    idTokenValidity: cdk.Duration.minutes(15),
    accessTokenValidity: cdk.Duration.minutes(15),
    refreshTokenValidity: cdk.Duration.hours(12),
  })
  // No fixed name: enabling again after disabling never meets the earlier secret while it awaits deletion.
  const password = new secrets.CfnSecret(stack, AGENT_PASSWORD_RESOURCE, {
    description:
      "Password and TOTP secret of the Milo installation agent's Cognito user. Any principal that can read it can act as the agent.",
  })
  const policy = new secrets.CfnResourcePolicy(stack, 'InstallationAgentPasswordPolicy', {
    secretId: password.ref,
    blockPublicPolicy: true,
    resourcePolicy: {
      Version: '2012-10-17',
      Statement: [
        {
          Sid: 'MiloExecutionRolesNeverReadIt',
          Effect: 'Deny',
          Principal: { AWS: '*' },
          Action: ['secretsmanager:GetSecretValue', 'secretsmanager:BatchGetSecretValue'],
          Resource: '*',
          Condition: { ArnEquals: { 'aws:PrincipalArn': readers } },
        },
      ],
    },
  })
  // An email-shaped name under a reserved domain, as the pool requires: no person has it and no mail reaches it.
  const username = `installation-agent@${namespace}.invalid`
  const bootstrap = deployStep(stack, 'InstallationAgentBootstrap', {
    asset: 'installation-agent',
    description:
      'Creates the Milo installation agent without an invitation, registers its TOTP and writes its random password and TOTP secret to its secret only.',
    timeout: cdk.Duration.minutes(2),
    properties: {
      userPoolId: pool.userPoolId,
      clientId: client.userPoolClientId,
      username,
      secretArn: password.ref,
    },
  })
  // The pool requires MFA, so the step also registers the agent's TOTP: it signs in once through the agent's
  // client to receive the MFA setup challenge, whose session (not IAM) authorizes associating and verifying it.
  bootstrap.handler.addToRolePolicy(
    new iam.PolicyStatement({
      actions: [
        'cognito-idp:AdminGetUser',
        'cognito-idp:AdminCreateUser',
        'cognito-idp:AdminSetUserPassword',
        'cognito-idp:AdminDeleteUser',
        'cognito-idp:AdminDeleteSoftwareToken',
        'cognito-idp:AdminInitiateAuth',
        'cognito-idp:AdminSetUserMFAPreference',
      ],
      resources: [pool.userPoolArn],
    })
  )
  bootstrap.handler.addToRolePolicy(
    new iam.PolicyStatement({ actions: ['secretsmanager:PutSecretValue'], resources: [password.ref] })
  )
  for (const node of [
    client,
    password,
    policy,
    bootstrap.resource,
    bootstrap.handler,
    bootstrap.handler.role!,
    bootstrap.logs,
  ])
    for (const child of node.node.findAll())
      if (child instanceof cdk.CfnResource) child.cfnOptions.condition = enabled
  const output = (id: string, value: string, description: string) => {
    const result = new cdk.CfnOutput(stack, `${id}Output`, { value, description, condition: enabled })
    result.overrideLogicalId(id)
  }
  output('InstallationAgentClientId', client.userPoolClientId, "The installation agent's dedicated client.")
  output('InstallationAgentUsername', username, "The installation agent's user name.")
  output(
    'InstallationAgentSecretArn',
    password.ref,
    "The secret holding the installation agent's password; it is never printed."
  )
  const ifEnabled = (value: string) => cdk.Fn.conditionIf(enabled.logicalId, value, '').toString()
  return {
    client,
    password,
    username,
    enabled,
    /** The agent's client and subject, given to the API only, which accepts the agent's tokens from them alone. */
    environment: {
      MILO_AGENT_CLIENT_ID: ifEnabled(client.userPoolClientId),
      MILO_AGENT_SUBJECT: ifEnabled(bootstrap.resource.getAttString('Sub')),
    },
  }
}
