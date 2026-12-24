// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

test('shows on the pull request why Milo stops merging while a capability apply needs is unconfirmed, and stops showing it once it is confirmed again', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'capability-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  const capability = async (value: boolean | null) => {
    const answer = await request.post('/__fixture/capability', {
      headers,
      data: { projectId: project.id, capability: 'merge', value },
    })
    expect(answer.ok()).toBe(true)
  }
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByRole('button', { name: '02 요청과 ADR 결정' }).click()
  await page.getByRole('textbox', { name: '요청 제목' }).fill('병합 능력 확인을 기다릴 변경')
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

  // The provider no longer confirms the conditional merge.
  await capability(null)
  await page.getByRole('button', { name: '03 실행과 PR' }).click()
  await page.getByRole('button', { name: /병합 능력 확인을 기다릴 변경/ }).click()
  await page.getByRole('button', { name: '병합 조건 확인·실행' }).click()
  const detail = page
    .locator('section.panel')
    .filter({ has: page.getByRole('heading', { level: 2, name: /병합 능력 확인을 기다릴 변경/ }) })
  const stopped = detail.getByText(
    '연결의 조건부 병합 능력이 확인되지 않아, 다시 확인될 때까지 Milo가 리뷰 요청과 병합을 멈춥니다.',
    { exact: true }
  )
  await expect(stopped).toBeVisible()
  // The mode stays apply, and nothing is merged.
  await expect(
    detail.locator('.facts > div').filter({ hasText: '처리 모드' }).getByRole('definition')
  ).toHaveText('적용')
  const pull = (await state(page, project.id)).pulls[0]!
  expect(pull.remote.state).toBe('open')
  expect((await state(page, project.id)).project.reviewMode).toBe('apply')

  // Once the provider confirms it again, the next checks judge the head again and the reason is gone.
  await capability(true)
  await expect
    .poll(
      async () => {
        await page.getByRole('button', { name: '리뷰 등급 확인' }).click()
        await page.getByRole('button', { name: '병합 조건 확인·실행' }).click()
        return await stopped.count()
      },
      { timeout: 30000 }
    )
    .toBe(0)
  await expect(detail.getByRole('heading', { level: 2 })).toBeVisible()
  await expect(stopped).toHaveCount(0)
  const resumed = (await state(page, project.id)).pulls[0]!
  expect(resumed.mergeReasons.join('\n')).not.toContain(
    '다시 확인될 때까지 Milo가 리뷰 요청과 병합을 멈춥니다'
  )
  expect((await state(page, project.id)).project.reviewMode).toBe('apply')
})
