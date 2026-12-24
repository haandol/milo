// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, settledStatus, state } from './helpers.js'

// Each status change waits for the fixture's once-a-second control pass, which a loaded host slows; the test
// follows the run's status for as long as it may take.
test.describe.configure({ timeout: 120_000 })

test('cancels and resumes a run with the original budget and preserved prior result', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'resume-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  expect((await request.post('/__fixture/hold', { headers, data: { projectId: project.id } })).ok()).toBe(
    true
  )
  try {
    const queued = await page.request.post(`/api/projects/${project.id}/runs`, { data: { kind: 'baseline' } })
    expect(queued.ok()).toBe(true)
    const run = await queued.json()
    expect(await settledStatus(page, project.id, run.id, ['queued'])).toBe('running')
    await page.getByRole('button', { name: '03 실행과 PR' }).click()
    // The running runs, with no limit beside them: the installation's concurrency is not part of the state.
    await expect(page.locator('.stat').filter({ hasText: '현재 실행' }).locator('strong')).toHaveText('1')
    await page.getByRole('button', { name: '기준선 준비 · ' + run.id.slice(0, 8), exact: true }).click()
    const started = Date.now()
    await page.getByRole('button', { name: '실행 중단', exact: true }).click()
    expect(await settledStatus(page, project.id, run.id, ['running'])).toBe('cancelled')
    expect(Date.now() - started).toBeLessThan(30_000)
    const cancelled = (await state(page, project.id)).runs.find((item) => item.id === run.id)!
    expect(cancelled.activeMs).toBeGreaterThan(0)
    expect((await request.post('/__fixture/release', { headers })).ok()).toBe(true)
    await page.getByRole('button', { name: '남은 한도로 재개' }).click()
    await expect
      .poll(async () => (await state(page, project.id)).runs.find((item) => item.id === run.id)?.resumedBy)
      .toEqual([...cancelled.resumedBy, 'admin'])
    expect(await settledStatus(page, project.id, run.id, ['cancelled', 'queued', 'running'])).toBe(
      'completed'
    )
    const final = await state(page, project.id)
    const resumed = final.runs.find((item) => item.id === run.id)!
    expect(resumed.budget).toEqual(cancelled.budget)
    expect(resumed.profile).toEqual(cancelled.profile)
    expect(resumed.activeMs).toBeGreaterThanOrEqual(cancelled.activeMs)
    expect(resumed.resumedBy).toEqual([...cancelled.resumedBy, 'admin'])
    const history = await page.request.get(`/api/projects/${project.id}/revisions/runs/${run.id}`)
    expect(history.ok()).toBe(true)
    expect((await history.json()).items).toContainEqual(cancelled)
    expect(final.pulls).toHaveLength(0)
  } finally {
    await request.post('/__fixture/release', { headers })
  }
})
