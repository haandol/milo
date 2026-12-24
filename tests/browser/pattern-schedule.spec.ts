import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

const IMPROVEMENT = `---
schedule:
  unit: week
  weekday: 5
  time: '07:30'
  timezone: Asia/Seoul
limits:
  activeMinutes: 45
polling:
  interval_ms: 60000
---
Improve the factory for {{ issue.title }}
`

test('runs the pattern review on the schedule of the factory loop definition an administrator activated in the console', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'schedule-browser-' + randomUUID().slice(0, 8))
  const merged = await request.post('/__fixture/definition', {
    headers: { authorization: 'Bearer test-admin-token' },
    data: { projectId: project.id, content: IMPROVEMENT, path: '.milo/factory/MILO.md' },
  })
  expect(merged.ok()).toBe(true)
  expect(((await merged.json()) as { status: string }).status).toBe('proposed')
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByRole('button', { name: /03 실행/ }).click()
  const panel = page.getByRole('region', { name: '패턴 리뷰' })
  // The merged definition is a candidate: the schedule stays off until an administrator activates it.
  await expect(panel).toContainText('주기: 꺼짐')
  await expect(panel).toContainText('새 개선 정의 후보를 만들었습니다.')
  // The product goal's polling key means nothing to the factory loop; it is ignored and shown.
  await expect(panel).toContainText('polling')
  await panel.getByRole('list', { name: '개선 정의' }).getByRole('button', { name: '적용' }).click()
  await expect(panel).toContainText('주기: 매주 금요일 07:30 (Asia/Seoul) · 한도 45분')
  const current = await state(page, project.id)
  const active = current.factoryLoopDefinitions.find(
    (item) => item.id === current.project.factoryLoopDefinitionId
  )
  expect(active).toMatchObject({
    schedule: { unit: 'week', weekday: 5, time: '07:30', timezone: 'Asia/Seoul' },
    limits: { activeMs: 45 * 60_000 },
  })
  await panel.getByRole('button', { name: '주기 기록 보기' }).click()
  // No slot has passed since the activation, so no period is recorded yet.
  await expect(panel).toContainText('기록된 주기가 없습니다.')
})
