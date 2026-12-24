// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, tabTo, typeWithKeyboard } from './helpers.js'

test('shows required external CI as unconfirmed, waiting and passed apart from development checks, and reads a long diff with the keyboard', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'delivery-ci-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  const ci = async (status: 'missing' | 'pending' | 'passed', files?: number) => {
    const answer = await request.post('/__fixture/required-ci', {
      headers,
      data: { projectId: project.id, status, files },
    })
    expect(answer.ok()).toBe(true)
  }
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await enter(page, page.getByRole('button', { name: '02 요청과 ADR 결정' }))
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '요청 제목' }), '외부 CI 표시를 확인할 변경')
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '요청 내용' }),
    '문서의 오타를 수정하고 기존 권한을 보존합니다.'
  )
  await enter(page, page.getByRole('button', { name: '요청 접수' }))
  await enter(page, page.getByRole('button', { name: /Requested order lookup change/ }))
  await enter(page, page.getByRole('button', { name: '이 개정 승인' }))
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)
  expect((await state(page, project.id)).pulls[0]!.developmentPassed).toBe(true)

  // The required CI has not reported yet, while the development checks passed.
  await ci('missing', 30)
  await enter(page, page.getByRole('button', { name: '03 실행과 PR' }))
  const item = page.getByRole('button', { name: /외부 CI 표시를 확인할 변경.*리뷰 등급/ })
  await expect(item).toContainText('개발 검사 통과')
  await enter(page, item)
  const requiredCi = page.getByRole('list', { name: '필수 외부 CI' })
  await expect(requiredCi.getByRole('listitem')).toHaveText(['test · 필수 · 미확인 (아직 보고되지 않음)'])
  await expect(
    page.getByText('필수 외부 CI만 인수 판정에 쓰며, 개발 검사 통과는 외부 CI 통과가 아닙니다.')
  ).toBeVisible()

  // Waiting and passed required CI read differently, each after a keyboard refresh of the remote state.
  await ci('pending')
  await enter(page, page.getByRole('button', { name: '원격 상태 갱신' }))
  await expect(requiredCi.getByRole('listitem')).toHaveText(['test · 필수 · 대기 · 출처 확인'])
  await ci('passed')
  await enter(page, page.getByRole('button', { name: '원격 상태 갱신' }))
  await expect(requiredCi.getByRole('listitem')).toHaveText(['test · 필수 · 통과 · 출처 확인'])

  // The long current diff opens and scrolls with the keyboard alone.
  await enter(page, page.getByText('현재 차이 30개', { exact: true }))
  const diff = page.getByLabel('PR 차이')
  await expect(diff.getByRole('heading', { name: /docs\/long-0\.md/ })).toBeVisible()
  await tabTo(page, diff)
  expect(await diff.evaluate((element) => element.scrollHeight > element.clientHeight)).toBe(true)
  expect(await diff.evaluate((element) => element.scrollTop)).toBe(0)
  await page.keyboard.press('End')
  await expect.poll(async () => await diff.evaluate((element) => element.scrollTop)).toBeGreaterThan(0)
  // The keyboard reaches the end of the diff, which then shows the last file. A file taller than the region
  // scrolls its own heading out above, so the last file's block, not its heading, is what must be shown.
  await expect(diff).toBeInViewport()
  await expect
    .poll(
      async () =>
        await diff.evaluate((element) => element.scrollTop + element.clientHeight >= element.scrollHeight - 1)
    )
    .toBe(true)
  const lastFile = diff.getByRole('heading', { name: /docs\/long-29\.md/ }).locator('xpath=..')
  const [region, block] = await Promise.all([diff.boundingBox(), lastFile.boundingBox()])
  expect(block!.y + block!.height).toBeGreaterThan(region!.y)
  expect(block!.y).toBeLessThan(region!.y + region!.height)
})
