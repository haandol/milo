import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, typeWithKeyboard } from './helpers.js'

test('registers a viewer as a project reviewer by keyboard without changing the viewer role', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'reviewers-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  const member = await request.put(`/api/projects/${project.id}/members/viewer`, {
    headers,
    data: { role: 'viewer' },
  })
  expect(member.ok()).toBe(true)
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const capabilities = page.getByRole('region', { name: '소스 연결 능력' })
  await expect(
    capabilities
      .locator('dl > div')
      .filter({ has: page.getByText('리뷰어 요청과 승인 확인', { exact: true }) })
  ).toContainText('확인됨')
  const reviewers = page.getByRole('region', { name: '프로젝트 리뷰어 목록' })
  await expect(reviewers).toContainText('등록한 리뷰어가 없습니다.')
  await enter(page, page.locator('summary', { hasText: '리뷰어 등록' }))
  await page.getByRole('combobox', { name: '구성원' }).selectOption('viewer')
  await typeWithKeyboard(page, page.getByRole('textbox', { name: 'GitHub 로그인' }), 'Viewer-Login')
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '커밋 작성자 이메일 선택, 한 줄에 하나씩' }),
    'viewer@example.com'
  )
  await enter(page, page.getByRole('button', { name: '리뷰어 등록', exact: true }))
  await expect(page.getByRole('status')).toContainText('리뷰어를 등록했습니다.')
  await expect(reviewers).toContainText('Viewer-Login')
  await expect(reviewers).toContainText('viewer@example.com')
  const registered = await state(page, project.id)
  expect(registered.reviewers).toEqual([
    expect.objectContaining({
      userId: 'viewer',
      identity: 'user:viewer-login',
      displayName: 'Viewer-Login',
      commitEmails: ['viewer@example.com'],
      status: 'active',
    }),
  ])
  expect(registered.members.find((row) => row.userId === 'viewer')?.role).toBe('viewer')
  // The viewer's own state shows the provider account but never the commit author email.
  const viewerState = await request.get(`/api/projects/${project.id}/state`, {
    headers: { authorization: 'Bearer test-viewer-token' },
  })
  expect(viewerState.ok()).toBe(true)
  const visible = await viewerState.json()
  expect(visible.reviewers).toEqual([expect.objectContaining({ displayName: 'Viewer-Login' })])
  expect(JSON.stringify(visible)).not.toContain('viewer@example.com')
  await enter(page, reviewers.getByRole('button', { name: '연결 해제' }))
  await expect(reviewers).toContainText('등록한 리뷰어가 없습니다.')
  expect((await state(page, project.id)).reviewers).toEqual([
    expect.objectContaining({ userId: 'viewer', status: 'removed' }),
  ])
})
