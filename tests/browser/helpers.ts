import { expect, type Locator, type Page, type APIRequestContext } from './test.js'
import type { DevelopmentCheck, EntityMap, PolicyView, Project, VisibleProjectReviewer } from '@milo/core'
import type { State } from '../../packages/web/src/console.js'

/** The record kinds a project's state lists in full, as GET /api/projects/:id/state answers them. */
type ListedKind =
  | 'profiles'
  | 'baselines'
  | 'ontologies'
  | 'requests'
  | 'decisions'
  | 'runs'
  | 'pulls'
  | 'examples'
  | 'eventConnections'
  | 'eventReceipts'
  | 'feedback'
  | 'reviews'
  | 'evolutions'
  | 'evaluationCases'
  | 'benchmarks'
  | 'factoryDefinitions'
  | 'factoryLoopDefinitions'
/** A project's state as the API answers it to the operator. */
export type ProjectState = {
  project: EntityMap['projects']
  role: string
  domainExpert: boolean
  members: (EntityMap['memberships'] & { name: string })[]
  reviewers: VisibleProjectReviewer[]
  policies: PolicyView[]
  unsettledWrites: NonNullable<State['unsettledWrites']>
  factoryDraft: Pick<EntityMap['factoryDrafts'], 'revision' | 'digest' | 'submittedBy' | 'updatedAt'> | null
} & { [K in ListedKind]: EntityMap[K][] }

export async function tabTo(page: Page, target: Locator) {
  await expect(target).toBeVisible()
  for (let index = 0; index < 100; index++) {
    if (await target.evaluate((element) => element === document.activeElement)) return
    await page.keyboard.press('Tab')
  }
  throw new Error('The control was not reachable with the keyboard.')
}
export async function typeWithKeyboard(page: Page, target: Locator, value: string) {
  await tabTo(page, target)
  await page.keyboard.press('ControlOrMeta+A')
  await page.keyboard.insertText(value)
}
export async function enter(page: Page, target: Locator) {
  await tabTo(page, target)
  await page.keyboard.press('Enter')
}
export async function login(page: Page, token = 'test-admin-token') {
  await page.goto('/')
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '접근 토큰' }), token)
  await enter(page, page.getByRole('button', { name: '로그인', exact: true }))
  await expect(page.getByRole('navigation', { name: '업무 영역' })).toBeVisible()
}
export async function state(page: Page, projectId: string): Promise<ProjectState> {
  return (await page.request.get('/api/projects/' + projectId + '/state')).json()
}

/**
 * The status a run settles in once it has left `passing`, the statuses it moves on from by itself. The wait
 * follows the run for as long as the test may take, not a fixed window, so a loaded host only makes it longer.
 */
export async function settledStatus(
  page: Page,
  projectId: string,
  runId: string,
  passing: string[]
): Promise<string | undefined> {
  let status: string | undefined
  await expect
    .poll(
      async () => {
        status = (await state(page, projectId)).runs.find((item) => item.id === runId)?.status
        return status !== undefined && !passing.includes(status)
      },
      { timeout: 0 }
    )
    .toBe(true)
  return status
}

export async function prepareProject(
  request: APIRequestContext,
  name: string,
  ontologyEnabled = false,
  checks: DevelopmentCheck[] = [{ name: 'test', command: ['node', '--test'] }]
): Promise<Project> {
  const headers = { authorization: 'Bearer test-admin-token' }
  const response = await request.post('/api/projects', {
    headers,
    data: {
      name,
      provider: 'github',
      origin: 'https://api.github.com',
      repository: 'team/' + name,
      branch: 'main',
      token: 'fixture-source-secret',
      checks,
      requiredCi: ['test'],
      ontologyEnabled,
    },
  })
  expect(response.status()).toBe(201)
  const project = (await response.json()) as Project
  await request.post(`/api/projects/${project.id}/runs`, { headers, data: { kind: 'baseline' } })
  let latest: ProjectState
  await expect
    .poll(async () => {
      latest = await (await request.get(`/api/projects/${project.id}/state`, { headers })).json()
      return latest.baselines.filter((baseline) => baseline.status === 'candidate').length
    })
    .toBe(1)
  const baseline = latest!.baselines[0]!
  const adopted = await request.post(`/api/projects/${project.id}/baselines/${baseline.id}/adopt`, {
    headers,
    data: { revision: baseline.revision },
  })
  expect(adopted.ok()).toBe(true)
  return project
}
