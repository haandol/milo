// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'
import type { Run } from '@milo/core'

/** The contract's fixed load: five concurrent console users and ten runs. */
const CONSOLES = 5
const RUNS = 10

test('five isolated consoles observe ten active jobs within five seconds and cancel by keyboard', async ({
  browser,
  request,
}) => {
  test.setTimeout(120_000)
  const project = await prepareProject(request, 'latency-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  const contexts = await Promise.all(Array.from({ length: CONSOLES }, () => browser.newContext()))
  const pages = await Promise.all(contexts.map((context) => context.newPage()))
  try {
    await Promise.all(
      pages.map(async (page) => {
        await login(page)
        await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
        await page.getByRole('button', { name: '03 실행과 PR' }).click()
      })
    )
    await request.post('/__fixture/hold', { headers, data: { projectId: project.id } })
    // Ten requests of the project, each analysed by its own run, all active at once.
    const runs: Run[] = await Promise.all(
      Array.from({ length: RUNS }, async (_, index) => {
        const created = await request.post(`/api/projects/${project.id}/requests`, {
          headers,
          data: {
            title: `상태 반영 측정 ${index + 1}`,
            body: `주문 조회 안내 문구 ${index + 1}번을 고칩니다.`,
          },
        })
        expect(created.ok()).toBe(true)
        const queued = await request.post(`/api/projects/${project.id}/runs`, {
          headers,
          data: { kind: 'analysis', requestId: ((await created.json()) as { id: string }).id },
        })
        expect(queued.ok()).toBe(true)
        return (await queued.json()) as Run
      })
    )
    expect(new Set(runs.map((run) => run.id)).size).toBe(RUNS)
    await expect
      .poll(
        async () =>
          (await state(pages[0]!, project.id)).runs.filter(
            (run) => runs.some((item) => item.id === run.id) && run.status === 'running'
          ).length,
        { timeout: 30_000 }
      )
      .toBe(RUNS)
    const active = (await state(pages[0]!, project.id)).runs.filter((run) =>
      runs.some((item) => item.id === run.id)
    )
    const observations = await Promise.all(
      pages.flatMap((page) =>
        active.map(async (run) => {
          const row = page.getByRole('row').filter({ hasText: run.id.slice(0, 8) })
          await expect(row.getByText('실행 중', { exact: true })).toBeVisible()
          return Date.now() - run.updatedAt
        })
      )
    )
    expect(active).toHaveLength(RUNS)
    expect(observations).toHaveLength(CONSOLES * RUNS)
    observations.sort((a, b) => a - b)
    const p95 = observations[Math.ceil(observations.length * 0.95) - 1]!
    expect(p95).toBeLessThanOrEqual(5000)
    console.log(
      `Observed p95 state latency: ${p95} ms; ${CONSOLES} browser contexts, ${active.length} active jobs, ${observations.length} observations.`
    )
    const page = pages[0]!
    await page.getByRole('button', { name: new RegExp(active[0]!.id.slice(0, 8)) }).click()
    const cancel = page.getByRole('button', { name: '실행 중단', exact: true })
    await cancel.focus()
    await page.keyboard.press('Enter')
    await expect
      .poll(async () => (await state(page, project.id)).runs.find((run) => run.id === active[0]!.id)!.status)
      .toBe('cancelled')
  } finally {
    await request.post('/__fixture/release', { headers })
    await Promise.all(contexts.map((context) => context.close()))
  }
})
