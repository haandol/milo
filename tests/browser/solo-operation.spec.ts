import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, tabTo } from './helpers.js'

test('an administrator turns solo operation on by keyboard, and a high pull request of its only reviewer keeps waiting with the reason', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'solo-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  // The administrator is the project's only reviewer; a viewer is a member who never reviews.
  const reviewer = await request.put(`/api/projects/${project.id}/reviewers/admin`, {
    headers,
    data: { identity: 'owner-login', commitEmails: [] },
  })
  expect(reviewer.ok()).toBe(true)
  const viewer = await request.put(`/api/projects/${project.id}/members/viewer`, {
    headers,
    data: { role: 'viewer' },
  })
  expect(viewer.ok()).toBe(true)
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const setting = page.getByRole('region', { name: '1인 운영 설정' })
  await expect(setting).toContainText('꺼짐')
  expect((await state(page, project.id)).project.soloOperation).toBeUndefined()

  // A viewer cannot turn it on; the setting stays off.
  const refused = await request.post(`/api/projects/${project.id}/solo-operation`, {
    headers: { authorization: 'Bearer test-viewer-token' },
    data: { enabled: true, revision: (await state(page, project.id)).project.revision },
  })
  expect(refused.status()).toBe(403)
  expect((await state(page, project.id)).project.soloOperation).toBeUndefined()

  const turnOn = page.getByRole('button', { name: '1인 운영 켜기' })
  await expect(turnOn).toBeDisabled()
  const acknowledgement = page.getByRole('checkbox', { name: /자기 승인은 자기 검토일 뿐이며/ })
  await tabTo(page, acknowledgement)
  await page.keyboard.press('Space')
  await enter(page, turnOn)
  await expect(page.getByRole('status').filter({ hasText: '1인 운영을 켰습니다.' })).toBeVisible()
  await expect(setting).toContainText('켜짐')
  await expect(setting).toContainText('Test operator')
  const turnedOn = (await state(page, project.id)).project.soloOperation
  expect(turnedOn).toMatchObject({ enabled: true, changedBy: 'admin' })
  expect(typeof turnedOn?.changedAt).toBe('number')

  await page.getByRole('button', { name: '02 요청과 ADR 결정' }).click()
  await page.getByRole('textbox', { name: '요청 제목' }).fill('1인 운영으로 승인할 변경')
  await page
    .getByRole('textbox', { name: '요청 내용' })
    .fill('문서의 오타를 수정하고 기존 권한을 보존합니다.')
  await page.getByRole('button', { name: '요청 접수' }).click()
  await page.getByRole('button', { name: /Requested order lookup change/ }).click()
  await page.getByRole('button', { name: '이 개정 승인' }).click()
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)
  const mode = await page.request.post(`/api/projects/${project.id}/review-mode`, {
    data: { mode: 'apply', revision: (await state(page, project.id)).project.revision },
  })
  expect(mode.ok()).toBe(true)

  await page.getByRole('button', { name: '03 실행과 PR' }).click()
  await page.getByRole('button', { name: /1인 운영으로 승인할 변경/ }).click()
  await expect
    .poll(async () => {
      await page.getByRole('button', { name: '리뷰 등급 확인' }).click()
      return (await state(page, project.id)).pulls[0]?.tierJudgment?.tier
    })
    .toBe('high')
  await page.getByRole('button', { name: '병합 조건 확인·실행' }).click()
  await expect
    .poll(async () => (await state(page, project.id)).pulls[0]?.approvals?.soloOperation?.applies)
    .toBe(true)
  const pull = (await state(page, project.id)).pulls[0]!
  expect(pull.remote.state).toBe('open')
  expect(pull.mergeState).toBe('reviewer_shortage')
  // One person's approval never fills a high tier's two, and the screen says so.
  await expect(page.getByText('적용 · 요청자 승인 1건까지')).toBeVisible()
  await expect(page.getByText(/1인 운영은 요청자 승인 1건만 셀 수 있어/)).toBeVisible()
})
