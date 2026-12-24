// CloudFormation custom resource: the installation agent, a non-human user of the installation's Cognito pool.
// No invitation is sent. The pool requires MFA, so the step registers a TOTP for the agent as well. Its random
// password and the TOTP secret are written to the agent's secret and nowhere else: not to the response, the log
// or any other resource, and this step can write the secret but never read it back.
const https = require('node:https')
const { createHmac, randomInt } = require('node:crypto')
const {
  AdminCreateUserCommand,
  AdminDeleteSoftwareTokenCommand,
  AdminDeleteUserCommand,
  AdminGetUserCommand,
  AdminInitiateAuthCommand,
  AdminSetUserMFAPreferenceCommand,
  AdminSetUserPasswordCommand,
  AssociateSoftwareTokenCommand,
  CognitoIdentityProviderClient,
  UserNotFoundException,
  VerifySoftwareTokenCommand,
} = require('@aws-sdk/client-cognito-identity-provider')
const { PutSecretValueCommand, SecretsManagerClient } = require('@aws-sdk/client-secrets-manager')

const subOf = (attributes) => attributes?.find((attribute) => attribute.Name === 'sub')?.Value
const failure = (name) => Object.assign(new Error(name), { name })

/** 40 characters with every class the pool's password policy requires. */
function password() {
  const classes = ['ABCDEFGHJKLMNPQRSTUVWXYZ', 'abcdefghijkmnopqrstuvwxyz', '23456789', '!#%+-=?@^_']
  const all = classes.join('')
  const chars = classes.map((set) => set[randomInt(set.length)])
  while (chars.length < 40) chars.push(all[randomInt(all.length)])
  for (let index = chars.length - 1; index > 0; index--) {
    const other = randomInt(index + 1)
    ;[chars[index], chars[other]] = [chars[other], chars[index]]
  }
  return chars.join('')
}

/** RFC 6238 with HMAC-SHA1, 30-second steps and 6 digits (what Cognito verifies) of a base32 secret. */
function totp(secret, ms) {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
  let bits = 0
  let value = 0
  const bytes = []
  for (const char of String(secret).replace(/=+$/, '').toUpperCase()) {
    const index = alphabet.indexOf(char)
    if (index < 0) throw failure('InvalidTotpSecret')
    value = ((value << 5) | index) & 0xffff
    bits += 5
    if (bits >= 8) {
      bytes.push((value >>> (bits - 8)) & 0xff)
      bits -= 8
    }
  }
  const counter = Buffer.alloc(8)
  counter.writeBigUInt64BE(BigInt(Math.floor(ms / 30_000)))
  const digest = createHmac('sha1', Buffer.from(bytes)).update(counter).digest()
  const offset = digest[digest.length - 1] & 0xf
  return String((digest.readUInt32BE(offset) & 0x7fffffff) % 1_000_000).padStart(6, '0')
}

/**
 * Creates the user if it is missing, then gives it a new password and a new TOTP: an earlier TOTP is removed, the
 * new password is set, one sign-in through the agent's client receives the MFA setup challenge, and its session
 * associates and verifies the TOTP Cognito generates. Only then are both written to the secret, together. A failure
 * in between leaves the step failed and the agent unable to sign in; the deployment rolls back, which runs this
 * again and replaces both.
 */
async function ensure({ userPoolId, clientId, username, secretArn }) {
  const region = process.env.AWS_REGION
  const cognito = new CognitoIdentityProviderClient({ region })
  let sub
  try {
    const existing = await cognito.send(
      new AdminGetUserCommand({ UserPoolId: userPoolId, Username: username })
    )
    sub = subOf(existing.UserAttributes)
    if ((existing.UserMFASettingList ?? []).includes('SOFTWARE_TOKEN_MFA'))
      await cognito.send(new AdminDeleteSoftwareTokenCommand({ UserPoolId: userPoolId, Username: username }))
  } catch (error) {
    if (!(error instanceof UserNotFoundException)) throw error
    const created = await cognito.send(
      new AdminCreateUserCommand({
        UserPoolId: userPoolId,
        Username: username,
        MessageAction: 'SUPPRESS',
        UserAttributes: [
          { Name: 'email', Value: username },
          { Name: 'email_verified', Value: 'true' },
        ],
      })
    )
    sub = subOf(created.User?.Attributes)
  }
  const value = password()
  await cognito.send(
    new AdminSetUserPasswordCommand({
      UserPoolId: userPoolId,
      Username: username,
      Password: value,
      Permanent: true,
    })
  )
  const started = await cognito.send(
    new AdminInitiateAuthCommand({
      UserPoolId: userPoolId,
      ClientId: clientId,
      AuthFlow: 'ADMIN_USER_PASSWORD_AUTH',
      AuthParameters: { USERNAME: username, PASSWORD: value },
    })
  )
  if (started.ChallengeName !== 'MFA_SETUP' || !started.Session) throw failure('UnexpectedChallenge')
  const associated = await cognito.send(new AssociateSoftwareTokenCommand({ Session: started.Session }))
  const secret = associated.SecretCode
  if (!secret || !associated.Session) throw failure('NoTotpSecret')
  const verified = await cognito.send(
    new VerifySoftwareTokenCommand({
      Session: associated.Session,
      UserCode: totp(secret, Date.now()),
      FriendlyDeviceName: 'milo-installation-agent',
    })
  )
  if (verified.Status !== 'SUCCESS') throw failure('TotpNotVerified')
  await cognito.send(
    new AdminSetUserMFAPreferenceCommand({
      UserPoolId: userPoolId,
      Username: username,
      SoftwareTokenMfaSettings: { Enabled: true, PreferredMfa: true },
    })
  )
  await new SecretsManagerClient({ region }).send(
    new PutSecretValueCommand({
      SecretId: secretArn,
      SecretString: JSON.stringify({ password: value, totp: secret }),
    })
  )
  return { Sub: sub }
}

/** Disabling the agent removes its user; one already gone is no failure. */
async function remove({ userPoolId, username }) {
  try {
    await new CognitoIdentityProviderClient({ region: process.env.AWS_REGION }).send(
      new AdminDeleteUserCommand({ UserPoolId: userPoolId, Username: username })
    )
  } catch (error) {
    if (!(error instanceof UserNotFoundException)) throw error
  }
  return {}
}

function respond(event, status, data, reason) {
  const body = JSON.stringify({
    Status: status,
    Reason: reason ?? 'See the function log',
    PhysicalResourceId:
      event.PhysicalResourceId ?? `installation-agent-${event.ResourceProperties?.username ?? 'none'}`,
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

exports.totp = totp
exports.handler = async (event) => {
  try {
    if (event.RequestType === 'Delete')
      return await respond(event, 'SUCCESS', await remove(event.ResourceProperties))
    const data = await ensure(event.ResourceProperties)
    if (!data.Sub) throw Object.assign(new Error('missing subject'), { name: 'MissingSubject' })
    return await respond(event, 'SUCCESS', data)
  } catch (error) {
    return respond(event, 'FAILED', {}, `Installation agent step failed: ${error?.name ?? 'Error'}`)
  }
}
