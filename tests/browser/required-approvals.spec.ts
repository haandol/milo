// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

test('shows the larger approval count of the repository protection as the required approvals in the console and on the dashboard', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'protection-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByRole('button', { name: '02 요청과 ADR 결정' }).click()
  await page.getByRole('textbox', { name: '요청 제목' }).fill('보호 규칙 승인 수를 확인할 변경')
  await page
    .getByRole('textbox', { name: '요청 내용' })
    .fill('문서의 오타를 수정하고 기존 권한을 보존합니다.')
  await page.getByRole('button', { name: '요청 접수' }).click()
  await page.getByRole('button', { name: /Requested order lookup change/ }).click()
  await page.getByRole('button', { name: '이 개정 승인' }).click()
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)
  const current = await state(page, project.id)
  const mode = await page.request.post(`/api/projects/${project.id}/review-mode`, {
    data: { mode: 'apply', revision: current.project.revision },
  })
  expect(mode.ok()).toBe(true)
  // The repository protection requires three approvals, more than any review tier does.
  const protection = await request.post('/__fixture/protection-approvals', {
    headers,
    data: { projectId: project.id, required: 3 },
  })
  expect(protection.ok()).toBe(true)

  await page.getByRole('button', { name: '03 실행과 PR' }).click()
  await page.getByRole('button', { name: /보호 규칙 승인 수를 확인할 변경/ }).click()
  await expect
    .poll(async () => {
      await page.getByRole('button', { name: '리뷰 등급 확인' }).click()
      return (await state(page, project.id)).pulls[0]?.tierJudgment?.tier
    })
    .toBe('high')
  await page.getByRole('button', { name: '병합 조건 확인·실행' }).click()
  await expect.poll(async () => (await state(page, project.id)).pulls[0]?.approvals?.required).toBe(3)
  const pull = (await state(page, project.id)).pulls[0]!
  expect(pull.tierJudgment?.requiredApprovals).toBe(2)
  expect(pull.remote.state).toBe('open')
  await expect(page.getByText('high · 필요 사람 승인 3명')).toBeVisible()
  await expect(page.getByText('high · 필요 사람 승인 2명')).toHaveCount(0)

  await page.getByRole('button', { name: '05 팩토리 대시보드' }).click()
  const row = page
    .getByLabel('단계별 진행 항목')
    .getByRole('row')
    .filter({ hasText: '보호 규칙 승인 수를 확인할 변경' })
  await expect(row).toContainText('high · 승인 0/3')
})
