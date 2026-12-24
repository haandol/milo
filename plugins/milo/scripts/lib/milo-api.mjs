// Milo's API as the installation agent calls it: the agent's password and TOTP secret are read from the
// installation's secret with the operator's IAM permissions, exchanged for an ID token by Cognito admin-password
// authentication answered with a TOTP code (the pool requires MFA), and the token travels only in the
// x-milo-agent-token header. Password, TOTP secret and token stay in this process's memory.
// A request with a body states the body's SHA-256 in x-amz-content-sha256, which CloudFront signs for the API.
import { createHash } from 'node:crypto'
import { AwsError, SetupError, withSecretFile } from './io.mjs'
import { STEP_MS, stepOf, totp } from './totp.mjs'

export const AGENT_HEADER = 'x-milo-agent-token'

/** Cognito's answers to a TOTP code it does not take, a reused one among them. */
const CODE_REFUSED = ['CodeMismatchException', 'ExpiredCodeException']

/** Milo's error codes and the failure category each one is reported as. */
const CATEGORIES = {
  forbidden: 'milo_api_refused',
  conflict: 'milo_api_conflict',
  invalid_input: 'milo_api_invalid',
  not_found: 'milo_api_not_found',
  not_ready: 'milo_api_not_ready',
  provider_denied: 'provider_denied',
  provider_unavailable: 'provider_unavailable',
}

/** A refused or failed Milo API call: its HTTP status and Milo's error code, never a provider's text. */
export class MiloApiError extends SetupError {
  constructor(status, code, path, message = null) {
    super(
      CATEGORIES[code] ?? (status >= 500 ? 'milo_api_unavailable' : 'milo_api_refused'),
      message ?? `Milo answered ${status} (${code}) to ${path}`,
      {
        status,
        code,
      }
    )
    this.status = status
    this.code = code
  }
}

/**
 * The agent secret's password and TOTP secret, which the installation step writes together as JSON.
 * @param {unknown} value
 */
export function agentCredentials(value) {
  let parsed = null
  try {
    parsed = typeof value === 'string' ? JSON.parse(value) : null
  } catch {
    // Not JSON: no credentials.
  }
  const password = parsed?.password
  const secret = parsed?.totp
  if (
    typeof password !== 'string' ||
    !password ||
    typeof secret !== 'string' ||
    !/^[A-Z2-7]+=*$/i.test(secret)
  )
    throw new SetupError(
      'agent_auth_failed',
      'the agent secret holds no password and TOTP secret; rerun the installation with --agent enabled'
    )
  return { password, totp: secret }
}

/**
 * The installation agent's client of one installation.
 * @param {import('./run.mjs').Run} run
 * @param {any} installation
 */
export function agentClient(run, installation) {
  const outputs = installation.outputs ?? {}
  const base = String(outputs.PublicUrl ?? '').replace(/\/+$/, '')
  if (!installation.exists)
    throw new SetupError('installation_missing', 'there is no Milo installation in this region yet')
  if (!installation.agent || !outputs.InstallationAgentSecretArn || !outputs.CognitoUserPoolId)
    throw new SetupError(
      'agent_unavailable',
      'the installation has no installation agent; install with --agent enabled'
    )
  if (!/^https:\/\//.test(base))
    throw new SetupError('installation_missing', 'the installation has no https console address')
  const region = installation.region
  /** @type {{ token: string, until: number } | null} */
  let session = null
  /** The last TOTP step answered; Cognito takes a code once, so a later sign-in waits for the next step. */
  let answered = -1

  /** A code of a step no earlier sign-in of this process answered. */
  const freshCode = async (/** @type {string} */ secret) => {
    let now = run.io.now()
    if (stepOf(now) <= answered) {
      await run.io.sleep((answered + 1) * STEP_MS - now)
      now = run.io.now()
    }
    answered = stepOf(now)
    return totp(secret, now)
  }

  const login = async (first = true) => {
    /** @type {{ password: string, totp: string } | null} */
    let credentials = null
    let result
    try {
      const secret = await run.aws(
        'secretsmanager',
        'get-secret-value',
        ['--secret-id', outputs.InstallationAgentSecretArn],
        {
          region,
        }
      )
      credentials = agentCredentials(secret?.SecretString)
      const pool = { UserPoolId: outputs.CognitoUserPoolId, ClientId: outputs.InstallationAgentClientId }
      const username = outputs.InstallationAgentUsername
      const input = JSON.stringify({
        ...pool,
        AuthFlow: 'ADMIN_USER_PASSWORD_AUTH',
        AuthParameters: { USERNAME: username, PASSWORD: credentials.password },
      })
      result = await withSecretFile(run.io, input, (path) =>
        run.aws('cognito-idp', 'admin-initiate-auth', ['--cli-input-json', `file://${path}`], { region })
      )
      // The pool requires MFA: the agent answers with its TOTP; any other challenge is no sign-in.
      if (result?.ChallengeName === 'SOFTWARE_TOKEN_MFA' && typeof result.Session === 'string') {
        const answer = JSON.stringify({
          ...pool,
          ChallengeName: 'SOFTWARE_TOKEN_MFA',
          Session: result.Session,
          ChallengeResponses: {
            USERNAME: username,
            SOFTWARE_TOKEN_MFA_CODE: await freshCode(credentials.totp),
          },
        })
        result = await withSecretFile(run.io, answer, (path) =>
          run.aws('cognito-idp', 'admin-respond-to-auth-challenge', ['--cli-input-json', `file://${path}`], {
            region,
          })
        )
      } else if (result?.ChallengeName)
        throw new SetupError(
          'agent_auth_failed',
          `Cognito asked the installation agent for ${String(result.ChallengeName)}; rerun the installation to register its TOTP`
        )
    } catch (error) {
      // Another process (an earlier skill command) may have answered with this step's code: sign in once more
      // with the next step's.
      if (error instanceof AwsError && CODE_REFUSED.includes(error.code) && first) {
        credentials = null
        answered = Math.max(answered, stepOf(run.io.now()))
        return await login(false)
      }
      if (error instanceof AwsError)
        throw new SetupError(
          'agent_auth_failed',
          `the installation agent could not authenticate (${error.code})`,
          {
            code: error.code,
          }
        )
      throw error
    } finally {
      credentials = null
    }
    const token = result?.AuthenticationResult?.IdToken
    if (typeof token !== 'string' || !token)
      throw new SetupError('agent_auth_failed', 'Cognito returned no ID token for the installation agent')
    const seconds = Number(result.AuthenticationResult.ExpiresIn ?? 900)
    session = { token, until: run.io.now() + Math.max(60, seconds - 60) * 1000 }
  }

  /**
   * One API call; a deferred answer is followed to its control job's result.
   * @param {string} method
   * @param {string} path
   * @param {unknown} [body]
   */
  const call = async (method, path, body) => {
    for (let attempt = 0; ; attempt++) {
      if (!session || run.io.now() >= session.until) await login()
      const encoded = body === undefined ? undefined : JSON.stringify(body)
      let response
      try {
        response = await run.io.fetch(`${base}/api${path}`, {
          method,
          headers: {
            accept: 'application/json',
            [AGENT_HEADER]: session?.token ?? '',
            ...(encoded === undefined
              ? {}
              : {
                  'content-type': 'application/json',
                  'x-amz-content-sha256': createHash('sha256').update(encoded).digest('hex'),
                }),
          },
          ...(encoded === undefined ? {} : { body: encoded }),
        })
      } catch {
        throw new SetupError('milo_api_unavailable', `Milo could not be reached for ${path}`)
      }
      let answer = null
      try {
        answer = await response.json()
      } catch {
        answer = null
      }
      // A token that expired early is refused before anything changes; authenticate once more.
      if (response.status === 401 && attempt === 0) {
        session = null
        continue
      }
      if (response.status === 401)
        throw new SetupError(
          'agent_auth_failed',
          'Milo refused the installation agent token (the agent may be stopped)'
        )
      if (!response.ok)
        throw new MiloApiError(
          response.status,
          String(answer?.error?.code ?? 'unknown'),
          path,
          answer?.error?.message ?? null
        )
      return answer
    }
  }

  return {
    base,
    get: (path) => call('GET', path),
    post: (path, body = {}) => call('POST', path, body),
    put: (path, body) => call('PUT', path, body),
    /** Follow a deferred answer to its control job's result. */
    async settled(projectId, answer, timeoutMs = 600_000) {
      if (!answer?.deferred) return answer
      const deadline = run.io.now() + timeoutMs
      for (;;) {
        const job = await call('GET', `/projects/${projectId}/control-jobs/${answer.jobId}`)
        if (job?.state === 'completed') return job.result
        if (job?.state === 'failed')
          throw new MiloApiError(409, String(job.error?.code ?? 'unknown'), `control job ${answer.jobId}`)
        if (run.io.now() >= deadline)
          throw new SetupError('milo_api_unavailable', 'a deferred Milo action did not finish in time')
        await run.io.sleep(3_000)
      }
    },
  }
}
