// The connected tracker's own workflow states and labels, read with the token the operator named by its
// environment variable. The token is used in a request header only.
import { SetupError } from './io.mjs'
import { GITHUB_API, LINEAR_API } from './installation.mjs'

export const TRACKERS = ['linear', 'jira', 'github']

/**
 * The tracker the operator chose, or null without one.
 * @param {import('./run.mjs').Run} run
 */
export function trackerChoice(run) {
  const { tracker, trackerScope, trackerOrigin, trackerTokenEnv, trackerUserEnv } = run.options
  if (!tracker) return null
  if (!TRACKERS.includes(tracker))
    throw new SetupError('invalid_input', `--tracker is one of ${TRACKERS.join(', ')}`)
  if (!trackerScope) throw new SetupError('invalid_input', '--tracker-scope is required with --tracker')
  if (tracker === 'github' && !/^[\w.-]+\/[\w.-]+$/.test(trackerScope))
    throw new SetupError('invalid_input', 'a GitHub Issues scope is owner/name')
  const origin =
    tracker === 'linear'
      ? LINEAR_API
      : tracker === 'github'
        ? GITHUB_API
        : (trackerOrigin ?? '').replace(/\/+$/, '')
  if (tracker === 'jira' && !/^https:\/\/[^/\s]+$/.test(origin))
    throw new SetupError(
      'invalid_input',
      'a Jira tracker needs its site origin with --tracker-origin https://<site>'
    )
  if (!trackerTokenEnv)
    throw new SetupError('invalid_input', 'name the tracker token variable with --tracker-token-env')
  const token = run.io.env[trackerTokenEnv]
  if (!token) throw new SetupError('secret_missing', `environment variable ${trackerTokenEnv} is empty`)
  const username = trackerUserEnv ? run.io.env[trackerUserEnv] : undefined
  if (tracker === 'jira' && !username)
    throw new SetupError(
      'secret_missing',
      'a Jira tracker needs the account email in the variable --tracker-user-env names'
    )
  return { provider: tracker, scope: trackerScope, origin, token, username }
}

/** A JSON request to the tracker; a failure says only its HTTP status. */
async function request(run, url, init) {
  let response
  try {
    response = await run.io.fetch(url, init)
  } catch {
    throw new SetupError('tracker_unreadable', 'the tracker could not be reached')
  }
  if (!response.ok)
    throw new SetupError('tracker_unreadable', `the tracker answered HTTP ${response.status}`, {
      status: response.status,
    })
  try {
    return await response.json()
  } catch {
    throw new SetupError('tracker_unreadable', 'the tracker answered something that is not JSON')
  }
}

const LINEAR_QUERY = `query MiloSetup($key: String!) {
  teams(filter: { key: { eq: $key } }) {
    nodes { key states(first: 250) { nodes { name type } } labels(first: 250) { nodes { name } } }
  }
  issueLabels(first: 250, filter: { team: { null: true } }) { nodes { name } }
}`

/**
 * The tracker's states (with their type or category) and labels.
 * @param {import('./run.mjs').Run} run
 * @param {NonNullable<ReturnType<typeof trackerChoice>>} choice
 */
export async function trackerVocabulary(run, choice) {
  if (choice.provider === 'linear') {
    const body = await request(run, `${choice.origin}/graphql`, {
      method: 'POST',
      headers: { authorization: choice.token, 'content-type': 'application/json' },
      body: JSON.stringify({ query: LINEAR_QUERY, variables: { key: choice.scope } }),
    })
    const team = body?.data?.teams?.nodes?.[0]
    if (!team)
      throw new SetupError(
        'tracker_unreadable',
        `no Linear team with key ${choice.scope} is visible to the token`
      )
    return {
      provider: 'linear',
      scope: choice.scope,
      states: (team.states?.nodes ?? []).map((state) => ({
        name: String(state.name),
        type: String(state.type),
      })),
      labels: [
        ...new Set(
          [...(team.labels?.nodes ?? []), ...(body.data.issueLabels?.nodes ?? [])].map((label) =>
            String(label.name)
          )
        ),
      ],
    }
  }
  if (choice.provider === 'jira') {
    const headers = {
      accept: 'application/json',
      authorization: 'Basic ' + Buffer.from(`${choice.username}:${choice.token}`).toString('base64'),
    }
    const types = await request(
      run,
      `${choice.origin}/rest/api/3/project/${encodeURIComponent(choice.scope)}/statuses`,
      {
        headers,
      }
    )
    /** @type {Map<string, { name: string, type: string }>} */
    const states = new Map()
    for (const type of Array.isArray(types) ? types : [])
      for (const status of type?.statuses ?? [])
        if (status?.name && !states.has(status.name))
          states.set(status.name, {
            name: String(status.name),
            type: String(status.statusCategory?.key ?? 'unknown'),
          })
    const labels = await request(run, `${choice.origin}/rest/api/3/label?maxResults=1000`, { headers })
    return {
      provider: 'jira',
      scope: choice.scope,
      states: [...states.values()],
      labels: (labels?.values ?? []).map(String),
    }
  }
  const labels = await request(run, `${GITHUB_API}/repos/${choice.scope}/labels?per_page=100`, {
    headers: {
      accept: 'application/vnd.github+json',
      authorization: `Bearer ${choice.token}`,
      'x-github-api-version': '2022-11-28',
    },
  })
  return {
    provider: 'github',
    scope: choice.scope,
    states: [
      { name: 'open', type: 'open' },
      { name: 'closed', type: 'closed' },
    ],
    labels: (Array.isArray(labels) ? labels : []).map((label) => String(label?.name)),
  }
}
