import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, settledStatus, state } from './helpers.js'

// Each analysis waits for the fixture's once-a-second control pass, which a loaded host slows.
test.describe.configure({ timeout: 120_000 })

test("shows a request's estimated cost as the sum of the amounts its runs' ends froze", async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'cost-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const created = await page.request.post(`/api/projects/${project.id}/requests`, {
    data: { title: '비용을 볼 요청', body: 'Fix the spelling of the guide.' },
  })
  expect(created.status()).toBe(200)
  const item = await created.json()
  const ended = async () =>
    (await state(page, project.id)).runs.filter(
      (run) => run.requestId === item.id && ['completed', 'failed', 'cancelled'].includes(run.status)
    )
  await expect.poll(async () => (await ended()).length, { timeout: 0 }).toBe(1)
  // A second analysis of the same request is a second run whose end freezes its own amount. The control pass may
  // already have started the request's next run, and a request runs one at a time, so the start is refused as not
  // ready until that run ends; it is asked again until it is taken.
  let second: { id: string } | undefined
  await expect(async () => {
    const again = await page.request.post(`/api/projects/${project.id}/runs`, {
      data: { kind: 'analysis', requestId: item.id },
    })
    expect(again.status(), await again.text()).toBe(200)
    second = await again.json()
  }).toPass({ timeout: 60_000 })
  await settledStatus(page, project.id, second!.id, ['queued', 'running'])
  const runs = await ended()
  expect(runs.filter((run) => run.kind === 'analysis')).toHaveLength(2)
  // The fixture installation sets all four prices, so each end froze an amount with them.
  for (const run of runs) {
    expect(run.costEstimate?.usd).toBeGreaterThan(0)
    expect(run.costEstimate?.prices).toEqual({
      inputPerMillion: 1000,
      cachedInputPerMillion: 100,
      outputPerMillion: 2000,
      runtimePerHour: 3600,
    })
  }
  await page.getByRole('button', { name: /02 요청/ }).click()
  await page
    .getByRole('button')
    .filter({ has: page.getByText('비용을 볼 요청', { exact: true }) })
    .click()
  const cost = page.getByLabel('실행 비용')
  await expect(cost).toContainText('추정 비용')
  // The request goes on after its second analysis (its decision run follows), and each later run's end freezes
  // an amount too: the console shows the sum over every run of the request as the records hold it.
  await expect(async () => {
    const all = (await state(page, project.id)).runs.filter((run) => run.requestId === item.id)
    const sum = all.reduce((total, run) => total + (run.costEstimate?.usd ?? 0), 0)
    await expect(cost).toContainText(`$${sum.toFixed(4)} (추정)`, { timeout: 2_000 })
  }).toPass()
  await expect(cost).not.toContainText('단가 없음')
})
