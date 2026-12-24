// CloudFormation custom resource: the installation's first operator, created once from an email address.
// No invitation is sent; the temporary password goes to a SecureString parameter only this account can read.
const https = require('node:https')
const { randomInt } = require('node:crypto')
const {
  AdminCreateUserCommand,
  AdminGetUserCommand,
  CognitoIdentityProviderClient,
  UserNotFoundException,
} = require('@aws-sdk/client-cognito-identity-provider')
const { PutParameterCommand, SSMClient } = require('@aws-sdk/client-ssm')

const subOf = (attributes) => attributes?.find((attribute) => attribute.Name === 'sub')?.Value

/** 24 characters with every class the pool's password policy requires. */
function temporaryPassword() {
  const classes = ['ABCDEFGHJKLMNPQRSTUVWXYZ', 'abcdefghijkmnopqrstuvwxyz', '23456789', '!#%+-=?@^_']
  const all = classes.join('')
  const chars = classes.map((set) => set[randomInt(set.length)])
  while (chars.length < 24) chars.push(all[randomInt(all.length)])
  for (let index = chars.length - 1; index > 0; index--) {
    const other = randomInt(index + 1)
    ;[chars[index], chars[other]] = [chars[other], chars[index]]
  }
  return chars.join('')
}

/** The operator's subject; an existing user keeps its password and nothing is written for it. */
async function ensure({ userPoolId, email, parameterName }) {
  const region = process.env.AWS_REGION
  const cognito = new CognitoIdentityProviderClient({ region })
  try {
    const existing = await cognito.send(new AdminGetUserCommand({ UserPoolId: userPoolId, Username: email }))
    return { Sub: subOf(existing.UserAttributes), Created: 'false' }
  } catch (error) {
    if (!(error instanceof UserNotFoundException)) throw error
  }
  const password = temporaryPassword()
  await new SSMClient({ region }).send(
    new PutParameterCommand({
      Name: parameterName,
      Value: password,
      Type: 'SecureString',
      Overwrite: true,
      Description:
        'Temporary password of the first Milo operator; Cognito asks for a new one at first login.',
    })
  )
  const created = await cognito.send(
    new AdminCreateUserCommand({
      UserPoolId: userPoolId,
      Username: email,
      TemporaryPassword: password,
      MessageAction: 'SUPPRESS',
      UserAttributes: [
        { Name: 'email', Value: email },
        { Name: 'email_verified', Value: 'true' },
      ],
    })
  )
  return { Sub: subOf(created.User?.Attributes), Created: 'true' }
}

function respond(event, status, data, reason) {
  const body = JSON.stringify({
    Status: status,
    Reason: reason ?? 'See the function log',
    PhysicalResourceId: event.PhysicalResourceId ?? `operator-${event.ResourceProperties?.email ?? 'none'}`,
    StackId: event.StackId,
    RequestId: event.RequestId,
    LogicalResourceId: event.LogicalResourceId,
    Data: data,
  })
  return new Promise((resolve, reject) => {
    const request = https.request(
      event.ResponseURL,
      { method: 'PUT', headers: { 'content-type': '', 'content-length': Buffer.byteLength(body) } },
      (response) => {
        response.resume()
        response.on('end', resolve)
      }
    )
    request.on('error', reject)
    request.end(body)
  })
}

exports.handler = async (event) => {
  // The pool is retained, and so is its operator: removing the resource deletes no user.
  if (event.RequestType === 'Delete') return respond(event, 'SUCCESS', {})
  try {
    const data = await ensure(event.ResourceProperties)
    if (!data.Sub) throw Object.assign(new Error('missing subject'), { name: 'MissingSubject' })
    return await respond(event, 'SUCCESS', data)
  } catch (error) {
    return respond(event, 'FAILED', {}, `Operator bootstrap failed: ${error?.name ?? 'Error'}`)
  }
}
