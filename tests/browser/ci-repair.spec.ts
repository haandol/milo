// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

test('shows required CI that Milo leaves to people as a person check in the console and on the dashboard', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'ci-repair-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByRole('button', { name: '02 요청과 ADR 결정' }).click()
  await page.getByRole('textbox', { name: '요청 제목' }).fill('CI 실패를 확인할 변경')
  await page
    .getByRole('textbox', { name: '요청 내용' })
    .fill('문서의 오타를 수정하고 기존 권한을 보존합니다.')
  await page.getByRole('button', { name: '요청 접수' }).click()
  await page.getByRole('button', { name: /Requested order lookup change/ }).click()
  await page.getByRole('button', { name: '이 개정 승인' }).click()
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)

  // The pull request's required CI fails after the request used its whole allowance.
  const failed = await request.post('/__fixture/ci-left-to-people', {
    headers,
    data: { projectId: project.id },
  })
  expect(failed.ok()).toBe(true)
  await expect.poll(async () => (await state(page, project.id)).pulls[0]?.ciRepair?.state).toBe('exhausted')

  await page.getByRole('button', { name: '03 실행과 PR' }).click()
  const item = page.getByRole('button', { name: /CI 실패를 확인할 변경.*리뷰 등급/ })
  await expect(item).toContainText('필수 CI 실패 · 사람 확인 필요')
  await item.click()
  const notice = page.getByRole('status').filter({ hasText: '필수 CI 실패 · 사람 확인 필요' })
  await expect(notice).toContainText('요청 한도를 모두 써서 실패한 필수 CI를 사람에게 남깁니다.')
  await expect(notice).toContainText('실패한 필수 CI: test')

  await page.getByRole('button', { name: '05 팩토리 대시보드' }).click()
  const row = page
    .getByLabel('단계별 진행 항목')
    .getByRole('row')
    .filter({ hasText: '요청 한도를 모두 써서 실패한 필수 CI를 사람에게 남깁니다. (test)' })
  await expect(row).toContainText('사람 대기')
  await expect(row).toContainText('필수 CI 실패')
})

test('shows a Milo commit whose result Milo is reading back as a result check, not a person check', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'unclear-commit-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByRole('button', { name: '02 요청과 ADR 결정' }).click()
  await page.getByRole('textbox', { name: '요청 제목' }).fill('통합 결과를 확인할 변경')
  await page
    .getByRole('textbox', { name: '요청 내용' })
    .fill('문서의 오타를 수정하고 기존 권한을 보존합니다.')
  await page.getByRole('button', { name: '요청 접수' }).click()
  await page.getByRole('button', { name: /Requested order lookup change/ }).click()
  await page.getByRole('button', { name: '이 개정 승인' }).click()
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)

  // Milo integrates the moved target, the provider's answer and the read-back are lost, and the target moves
  // again: Milo waits for its own commit's result before integrating anything else.
  const unclear = await request.post('/__fixture/unclear-integration', {
    headers,
    data: { projectId: project.id },
  })
  expect(unclear.ok()).toBe(true)
  await expect
    .poll(async () => (await state(page, project.id)).pulls[0]?.landing?.state)
    .toBe('outcome_unknown')

  await page.getByRole('button', { name: '03 실행과 PR' }).click()
  const item = page.getByRole('button', { name: /통합 결과를 확인할 변경.*리뷰 등급/ })
  await expect(item).toContainText('대상 브랜치 통합 · 결과 확인 필요')
  await expect(item).not.toContainText('사람 확인 필요')
  await item.click()
  const notice = page.getByRole('status').filter({ hasText: '대상 브랜치 통합 · 결과 확인 필요' })
  await expect(notice).toContainText('Milo 커밋의 결과를 확인하고 있어 대상 브랜치 통합을 기다립니다.')
  await expect(page.getByRole('status').filter({ hasText: '사람 확인 필요' })).toHaveCount(0)
  // The administrator finds the same write among the writes whose result needs checking.
  await expect(
    page.getByLabel('결과 확인이 필요한 외부 쓰기').getByText(/대상 브랜치 통합 · .* · 결과 미확인/)
  ).toBeVisible()

  await page.getByRole('button', { name: '05 팩토리 대시보드' }).click()
  const row = page
    .getByLabel('단계별 진행 항목')
    .getByRole('row')
    .filter({ hasText: 'Milo 커밋의 결과를 확인하고 있어 대상 브랜치 통합을 기다립니다.' })
  await expect(row).toContainText('진행')
  await expect(row).toContainText('결과 확인 필요')
  await expect(row).not.toContainText('사람 대기')
})

test('shows a required CI check that failed and passed on the re-run of the same head as flaky', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'flaky-ci-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByRole('button', { name: '02 요청과 ADR 결정' }).click()
  await page.getByRole('textbox', { name: '요청 제목' }).fill('흔들리는 CI를 확인할 변경')
  await page
    .getByRole('textbox', { name: '요청 내용' })
    .fill('문서의 오타를 수정하고 기존 권한을 보존합니다.')
  await page.getByRole('button', { name: '요청 접수' }).click()
  await page.getByRole('button', { name: /Requested order lookup change/ }).click()
  await page.getByRole('button', { name: '이 개정 승인' }).click()
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)

  // The required CI fails, Milo re-runs it once, and the re-run passes on the same head.
  const flaky = await request.post('/__fixture/flaky-ci', { headers, data: { projectId: project.id } })
  expect(flaky.ok()).toBe(true)
  await expect.poll(async () => (await state(page, project.id)).pulls[0]?.ciFlaky?.length).toBe(1)
  const pull = (await state(page, project.id)).pulls[0]!
  expect(pull.ciFlaky?.[0]).toMatchObject({
    name: 'test',
    headSha: pull.remote.headSha,
    first: 'failed',
    rerun: 'passed',
  })
  expect(pull.ciRepairs ?? []).toHaveLength(0)

  await page.getByRole('button', { name: '03 실행과 PR' }).click()
  const item = page.getByRole('button', { name: /흔들리는 CI를 확인할 변경.*리뷰 등급/ })
  await expect(item).toContainText('흔들리는 CI test')
  await item.click()
  const records = page.getByRole('list', { name: '흔들리는 필수 CI' })
  await expect(records.getByRole('listitem')).toHaveCount(1)
  await expect(records.getByRole('listitem')).toContainText('test · 실패 → 통과')
  await expect(records.getByRole('listitem')).toContainText(pull.remote.headSha.slice(0, 12))
  await expect(records.getByRole('listitem')).toContainText('현재 head')
})
