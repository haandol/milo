// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

test('keeps an unvalidated rubric inactive, never merges a high PR without approvals and keeps feedback separate', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'merge-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByRole('button', { name: '02 요청과 ADR 결정' }).click()
  await page.getByRole('textbox', { name: '요청 제목' }).fill('병합 조건을 확인할 변경')
  await page
    .getByRole('textbox', { name: '요청 내용' })
    .fill('문서의 오타를 수정하고 기존 권한을 보존합니다.')
  await page.getByRole('button', { name: '요청 접수' }).click()
  await page.getByRole('button', { name: /Requested order lookup change/ }).click()
  await page.getByRole('button', { name: '이 개정 승인' }).click()
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)
  await page.getByRole('button', { name: '03 실행과 PR' }).click()
  await page.getByRole('button', { name: /병합 조건을 확인할 변경 검토 중/ }).click()
  await page.getByRole('button', { name: '병합 조건 확인·실행' }).click()
  await expect.poll(async () => (await state(page, project.id)).pulls[0]?.mergeState).toBe('blocked')
  expect((await state(page, project.id)).pulls[0]!.remote.state).toBe('open')

  const ids: string[] = []
  for (const example of [
    { remoteId: '101', tier: 'low', purpose: 'training', explanation: 'Correct explanatory wording' },
    { remoteId: '102', tier: 'medium', purpose: 'validation', explanation: 'An independent correction' },
    { remoteId: '103', tier: 'high', purpose: 'validation', explanation: 'Permissions must not change' },
  ]) {
    const response = await page.request.post(`/api/projects/${project.id}/examples`, { data: example })
    expect(response.ok()).toBe(true)
    ids.push((await response.json()).id)
  }
  const draft = await page.request.post(`/api/projects/${project.id}/policies`, {
    data: { name: '검토한 문구 정정', trainingIds: [ids[0]] },
  })
  expect(draft.ok()).toBe(true)
  await page.getByRole('button', { name: '04 자동화 정책' }).click()
  await page.getByRole('button', { name: /검토한 문구 정정/ }).click()
  await expect(page.getByRole('button', { name: '이 개정 활성화' })).toBeDisabled()
  for (const number of ['102', '103'])
    await page
      .getByRole('group', { name: /도출과 분리된 검증 사례/ })
      .getByRole('checkbox', { name: new RegExp('#' + number) })
      .check()
  await page.getByRole('button', { name: '별도 사례 검증', exact: true }).click()
  await expect.poll(async () => (await state(page, project.id)).policies[0]?.validation.length).toBe(2)
  await expect(page.getByRole('button', { name: '이 개정 활성화' })).toBeDisabled()
  await page.getByRole('combobox', { name: '리뷰 등급 처리' }).selectOption('apply')
  await page.getByRole('button', { name: '처리 모드 저장' }).click()
  await expect.poll(async () => (await state(page, project.id)).project.reviewMode).toBe('apply')
  await page.getByRole('button', { name: '03 실행과 PR' }).click()
  await page.getByRole('button', { name: /병합 조건을 확인할 변경/ }).click()
  await expect
    .poll(async () => {
      await page.getByRole('button', { name: '리뷰 등급 확인' }).click()
      return (await state(page, project.id)).pulls[0]?.tierJudgment?.tier
    })
    .toBe('high')
  await page.getByRole('button', { name: '병합 조건 확인·실행' }).click()
  // Without an active rubric the PR is high and no reviewer qualifies, so Milo waits instead of merging.
  await expect
    .poll(async () => (await state(page, project.id)).pulls[0]?.mergeState)
    .toBe('reviewer_shortage')
  const merged = await state(page, project.id)
  expect(merged.pulls[0]!.remote.state).toBe('open')
  expect(merged.pulls[0]!.developmentPassed).toBe(true)

  await page
    .getByRole('textbox', { name: '확인한 문제와 근거' })
    .fill('등급 판정을 검토했으며 기준 개정은 유지합니다.')
  await page.getByRole('button', { name: '피드백 기록' }).click()
  await expect.poll(async () => (await state(page, project.id)).feedback.length).toBe(1)
  const final = await state(page, project.id)
  expect(final.feedback[0]!.targetId).toBe(merged.pulls[0]!.id)
  expect(final.policies).toEqual(merged.policies)
})
