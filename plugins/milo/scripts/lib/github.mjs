// GitHub reads: through the operator's `gh` when it is signed in, otherwise with the token the operator named.
import { GITHUB_API } from './installation.mjs'

/** How many recent pull requests decide which checks actually run. */
export const RECENT_PULLS = 5

/**
 * A GitHub REST reader, or null when neither `gh` nor a token is available.
 * @param {import('./run.mjs').Run} run
 * @param {string | undefined} token
 */
export async function githubReader(run, token) {
  const gh = await run.io.exec('gh', ['auth', 'status'], { env: run.io.env, timeout: 30_000 })
  if (gh.code === 0)
    return {
      via: 'gh',
      async get(path) {
        const result = await run.io.exec('gh', ['api', '-H', 'Accept: application/vnd.github+json', path], {
          env: run.io.env,
          timeout: 60_000,
        })
        if (result.code !== 0) return null
        try {
          return JSON.parse(result.stdout)
        } catch {
          return null
        }
      },
    }
  if (!token) return null
  return {
    via: 'token',
    async get(path) {
      try {
        const response = await run.io.fetch(`${GITHUB_API}/${path}`, {
          headers: {
            accept: 'application/vnd.github+json',
            authorization: `Bearer ${token}`,
            'x-github-api-version': '2022-11-28',
          },
        })
        return response.ok ? await response.json() : null
      } catch {
        return null
      }
    },
  }
}

/**
 * The check runs reported on the heads of the repository's most recent pull requests into the default branch.
 * A check is reported on a head when a run of it completed there, skipped included: GitHub branch protection and
 * Milo take a skipped or neutral required check as passed, so a check its workflow skips for an unrelated change
 * never leaves a pull request waiting. `names` were reported on every such pull request that reported any check
 * and ran (not skipped) on at least one; `partial` were reported on only some of them, so requiring one would
 * leave other pull requests waiting. A check skipped on every one of them is neither.
 * @param {{ get(path: string): Promise<any> }} reader
 * @param {{ repository: string, branch: string }} facts
 */
export async function recentCheckNames(reader, facts) {
  const pulls = await reader.get(
    `repos/${facts.repository}/pulls?state=all&sort=updated&direction=desc&per_page=20&base=${encodeURIComponent(facts.branch)}`
  )
  if (!Array.isArray(pulls)) return null
  const heads = pulls
    .map((pull) => pull?.head?.sha)
    .filter((sha) => typeof sha === 'string')
    .slice(0, RECENT_PULLS)
  /** @type {Set<string>[]} */
  const reported = []
  /** @type {Set<string>} */
  const ran = new Set()
  for (const sha of heads) {
    const listed = await reader.get(`repos/${facts.repository}/commits/${sha}/check-runs?per_page=100`)
    if (!Array.isArray(listed?.check_runs)) return null
    const completed = listed.check_runs.filter((check) => check?.status === 'completed' && check.conclusion)
    const names = new Set(completed.map((check) => String(check.name)))
    for (const check of completed) if (check.conclusion !== 'skipped') ran.add(String(check.name))
    if (names.size) reported.push(names)
  }
  const all = [...new Set(reported.flatMap((names) => [...names]))].sort()
  const everywhere = all.filter((name) => reported.every((set) => set.has(name)))
  const names = everywhere.filter((name) => ran.has(name))
  const partial = all
    .filter((name) => !everywhere.includes(name))
    .map((name) => ({ name, ran: reported.filter((set) => set.has(name)).length, of: reported.length }))
  return { pulls: heads.length, withChecks: reported.length, names, partial }
}
