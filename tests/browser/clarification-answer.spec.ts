// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect, type Page } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, typeWithKeyboard } from './helpers.js'

const headers = { authorization: 'Bearer test-admin-token' }
// The isolated fixture server asks this question for projects named `clarify-*`.
const QUESTION = '환불을 허용하는 배송 후 기간을 확인해 주세요.'
const TITLE = '환불 기간 안내'
const ANSWER = '배송 후 14일 안에 환불할 수 있습니다.'
const ANSWER_FIELD = '위 확인 사항에 대한 업무 답변'

async function openRequest(page: Page, projectId: string, index = 0) {
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(projectId)
  await page.getByRole('button', { name: /02 요청/ }).click()
  await page
    .getByRole('button')
    .filter({ has: page.getByText(TITLE, { exact: true }) })
    .nth(index)
    .click()
}

test('shows clarification questions to the requester, refuses other members and records the answer as a new revision', async ({
  page,
  request,
  browser,
  baseURL,
}) => {
  const project = await prepareProject(request, 'clarify-' + randomUUID().slice(0, 8))
  for (const userId of ['contributor', 'outsider'])
    expect(
      (
        await request.put(`/api/projects/${project.id}/members/${userId}`, {
          headers,
          data: { role: 'contributor' },
        })
      ).ok()
    ).toBe(true)
  await login(page, 'test-contributor-token')
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const created = await page.request.post(`/api/projects/${project.id}/requests`, {
    data: { title: TITLE, body: '고객이 배송된 주문의 환불을 요청할 수 있어야 합니다.' },
  })
  expect(created.status()).toBe(200)
  const filed = (await created.json()) as { id: string }
  await expect
    .poll(async () => (await state(page, project.id)).requests.find((r) => r.id === filed.id)?.state)
    .toBe('needs_clarification')
  const asked = (await state(page, project.id)).requests.find((r) => r.id === filed.id)!
  expect(asked.analysis!.uncertainties).toEqual([QUESTION])

  // Another contributor sees the question but the answer is refused and the typed text stays.
  const other = await browser.newContext({ baseURL })
  try {
    const otherPage = await other.newPage()
    await login(otherPage, 'test-outsider-token')
    await openRequest(otherPage, project.id)
    await expect(otherPage.getByText(QUESTION, { exact: true })).toBeVisible()
    const field = otherPage.getByRole('textbox', { name: ANSWER_FIELD })
    await typeWithKeyboard(otherPage, field, '30일입니다.')
    await enter(otherPage, otherPage.getByRole('button', { name: '답변하고 다시 분석' }))
    await expect(otherPage.getByRole('alert')).toContainText('이 작업을 수행할 현재 권한이 없습니다.')
    await expect(field).toHaveValue('30일입니다.')
  } finally {
    await other.close()
  }
  // An administrator who neither filed nor was assigned the request cannot answer it either.
  const administrator = await request.post(`/api/projects/${project.id}/requests/${asked.id}/answer`, {
    headers,
    data: { revision: asked.revision, body: '관리자 답변' },
  })
  expect(administrator.status()).toBe(403)
  expect((await state(page, project.id)).requests).toEqual([asked])

  // The requester sees the question, the analysis basis and the answer form.
  await openRequest(page, project.id)
  await expect(page.getByText(QUESTION, { exact: true })).toBeVisible()
  await expect(page.getByText('온톨로지 미사용', { exact: true })).toBeVisible()
  await expect(
    page.getByText('답변은 요청의 새 개정이 되어 다시 분석됩니다. 승인이나 권한으로 쓰이지 않습니다.')
  ).toBeVisible()
  await typeWithKeyboard(page, page.getByRole('textbox', { name: ANSWER_FIELD }), ANSWER)
  await enter(page, page.getByRole('button', { name: '답변하고 다시 분석' }))
  await expect(page.getByRole('status')).toContainText('답변을 새 요청 개정으로 기록했습니다.')
  const answered = await state(page, project.id)
  const next = answered.requests.find((r) => r.predecessorId === asked.id)!
  expect(next).toMatchObject({ logicalKey: asked.logicalKey, sourceBody: asked.body })
  expect(next.answers).toEqual([
    expect.objectContaining({ actorId: 'contributor', questions: [QUESTION], body: ANSWER }),
  ])
  // The answer revision is selected and carries the answer as request text.
  await expect(page.locator('pre.prose', { hasText: ANSWER })).toBeVisible()
  await expect
    .poll(async () => (await state(page, project.id)).requests.find((r) => r.id === next.id)?.analysis?.kind)
    .toBe('feature')

  // The answered revision keeps its question but offers no answer form or new work.
  await page
    .getByRole('button')
    .filter({ has: page.getByText(TITLE, { exact: true }) })
    .filter({ hasText: '추가 확인 필요' })
    .click()
  await expect(page.getByText('이 개정 이후의 새 요청 개정이 있습니다.', { exact: false })).toBeVisible()
  await expect(page.getByText(QUESTION, { exact: true })).toBeVisible()
  await expect(page.getByRole('textbox', { name: ANSWER_FIELD })).toHaveCount(0)
  await expect(page.getByRole('button', { name: '현재 기준으로 분석' })).toHaveCount(0)
  const final = await state(page, project.id)
  expect(final.requests.find((r) => r.id === asked.id)).toEqual(asked)
  expect(final.requests).toHaveLength(2)
})
