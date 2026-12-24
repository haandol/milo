// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

const headers = { authorization: 'Bearer test-admin-token' }

test('takes a polled issue in once while paused, receives no webhook, then resumes one workflow', async ({
  page,
  request,
}) => {
  const name = 'intake-' + randomUUID().slice(0, 8)
  const project = await prepareProject(request, name)
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByText('이벤트 연결 추가', { exact: true }).click()
  await expect(page.getByText(/웹훅/)).toHaveCount(0)
  await page.getByRole('textbox', { name: '프로젝트·저장소·알람 범위' }).fill('team/' + name)
  await page.getByRole('textbox', { name: '이벤트 접근 토큰' }).fill('fixture-event-token')
  await page.getByRole('button', { name: '이벤트 연결 저장' }).click()
  await expect.poll(async () => (await state(page, project.id)).eventConnections.length).toBe(1)
  await page.getByRole('button', { name: '프로젝트 일시정지' }).click()
  await expect.poll(async () => (await state(page, project.id)).project.status).toBe('paused')
  const before = await state(page, project.id)
  const connection = before.eventConnections[0]!

  // A webhook delivery has no route to reach: it takes nothing in.
  const delivery = await request.post('/api/hooks/' + connection.id, {
    headers: { 'content-type': 'application/json', 'x-github-event': 'issues' },
    data: JSON.stringify({ action: 'opened', issue: { id: 42, title: 'Delivered' } }),
  })
  expect(delivery.status()).toBe(404)
  expect((await state(page, project.id)).requests).toHaveLength(0)

  const arranged = await request.post('/__fixture/tracker-issue', {
    headers,
    data: {
      connectionId: connection.id,
      number: 42,
      title: '조회한 이슈의 새 기능',
      body: '일시정지 중에도 이 원문을 보존합니다.',
    },
  })
  expect(arranged.ok()).toBe(true)
  // Every poll reads the same issue again; it is taken in once.
  await page.getByRole('button', { name: '지금 조회' }).click()
  await expect.poll(async () => (await state(page, project.id)).requests.length).toBe(1)
  for (let index = 0; index < 4; index++) {
    const polled = await request.post(`/api/projects/${project.id}/event-connections/${connection.id}/poll`, {
      headers,
    })
    expect(polled.ok()).toBe(true)
  }
  const queued = await state(page, project.id)
  expect(queued.requests).toHaveLength(1)
  expect(queued.eventReceipts).toHaveLength(1)
  expect(queued.runs).toHaveLength(before.runs.length)
  expect(queued.requests[0]!.body).toBe('일시정지 중에도 이 원문을 보존합니다.')

  await page.getByRole('button', { name: '프로젝트 재개' }).click()
  await page.getByRole('button', { name: '02 요청과 ADR 결정' }).click()
  await expect(page.getByRole('button', { name: /조회한 이슈의 새 기능/ })).toBeVisible()
  await expect.poll(async () => (await state(page, project.id)).decisions.length).toBe(1)
  const resumed = await state(page, project.id)
  expect(resumed.requests).toHaveLength(1)
  expect(resumed.runs.filter((run) => run.kind === 'analysis')).toHaveLength(1)
  expect(resumed.runs.filter((run) => run.kind === 'change')).toHaveLength(0)
})
