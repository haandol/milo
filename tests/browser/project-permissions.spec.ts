// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

test('revokes a live viewer session and removes the previously visible project', async ({
  page,
  request,
  browser,
  baseURL,
}) => {
  const project = await prepareProject(request, 'access-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByText('사용자 역할 설정', { exact: true }).click()
  await page.getByRole('textbox', { name: '운영자가 발급한 사용자 ID' }).fill('viewer')
  await page.getByRole('combobox', { name: '프로젝트 역할' }).selectOption('viewer')
  await page.getByRole('button', { name: '역할 저장' }).click()
  await expect
    .poll(
      async () => (await state(page, project.id)).members.find((member) => member.userId === 'viewer')?.role
    )
    .toBe('viewer')

  const viewer = await browser.newContext({ baseURL })
  try {
    const viewerPage = await viewer.newPage()
    await login(viewerPage, 'test-viewer-token')
    await viewerPage.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
    await expect(viewerPage.getByRole('heading', { name: '현재 소스 연결 능력' })).toBeVisible()
    await expect(viewerPage.getByRole('button', { name: '기준선 준비 시작' })).toHaveCount(0)
    const denied = await viewerPage.request.post(`/api/projects/${project.id}/requests`, {
      data: { title: 'Denied viewer request', body: 'A viewer cannot start work.' },
    })
    expect(denied.status()).toBe(403)
    expect((await state(page, project.id)).requests).toHaveLength(0)

    await page
      .getByRole('row')
      .filter({ has: page.getByRole('cell', { name: 'viewer', exact: true }) })
      .getByRole('button', { name: '권한 철회' })
      .click()
    await expect
      .poll(async () => (await viewerPage.request.get(`/api/projects/${project.id}/state`)).status())
      .toBe(403)
    await expect(viewerPage.getByRole('heading', { name: '현재 소스 연결 능력' })).toHaveCount(0)
    await expect(viewerPage.getByRole('combobox', { name: '작업 프로젝트' })).not.toContainText(project.name)
    await viewerPage.getByRole('button', { name: '로그아웃' }).click()
    await expect(viewerPage.getByRole('textbox', { name: '접근 토큰' })).toBeVisible()
    expect((await viewerPage.request.get('/api/session')).status()).toBe(401)
  } finally {
    await viewer.close()
  }
})
