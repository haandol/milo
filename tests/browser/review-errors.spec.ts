// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, typeWithKeyboard } from './helpers.js'

test('preserves edited decision fields and the reviewed revision after save errors and concurrent changes', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'review-error-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await enter(page, page.getByRole('button', { name: '02 요청과 ADR 결정' }))
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '요청 제목' }), '오류 후 검토 입력 보존')
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '요청 내용' }),
    '배송 필터를 추가하고 기존 권한을 보존합니다.'
  )
  await enter(page, page.getByRole('button', { name: '요청 접수' }))
  await expect(page.getByRole('button', { name: /Requested order lookup change/ })).toBeVisible()
  const original = (await state(page, project.id)).decisions[0]!
  await enter(page, page.getByRole('button', { name: /Requested order lookup change/ }))
  await enter(page, page.getByRole('button', { name: '후보 수정' }))
  const body = '사용자가 편집 중인 본문과 필수 권한 조건'
  const verification = '새 필터와 기존 권한 검사가 함께 유지됩니다.'
  await typeWithKeyboard(page, page.getByRole('textbox', { name: 'ADR 본문' }), body)
  await typeWithKeyboard(page, page.getByRole('textbox', { name: /완료 확인 기준/ }), verification)
  const path = `/api/projects/${project.id}/decisions/${original.id}`
  await page.route(
    '**' + path,
    async (route) =>
      route.fulfill({
        status: 503,
        contentType: 'application/json',
        body: JSON.stringify({ error: { code: 'unavailable', message: '검증용 저장 실패' } }),
      }),
    { times: 1 }
  )
  await enter(page, page.getByRole('button', { name: '새 제안 개정 저장' }))
  await expect(page.getByRole('alert')).toContainText('검증용 저장 실패')
  await expect(page.getByRole('textbox', { name: 'ADR 본문' })).toHaveValue(body)
  await expect(page.getByRole('textbox', { name: /완료 확인 기준/ })).toHaveValue(verification)
  expect((await state(page, project.id)).decisions[0]).toEqual(original)

  const revised = await page.request.put(path, {
    data: {
      revision: original.revision,
      body: '다른 담당자가 저장한 새 요구',
      verification: ['새 완료 기준'],
      prerequisites: [],
    },
  })
  expect(revised.status()).toBe(200)
  const current = await revised.json()
  await expect(page.getByText(/새 개정이 있습니다/)).toBeVisible()
  await enter(page, page.getByRole('button', { name: '새 제안 개정 저장' }))
  await expect(page.getByRole('alert')).toBeVisible()
  await expect(page.getByRole('textbox', { name: 'ADR 본문' })).toHaveValue(body)
  await expect(page.getByRole('textbox', { name: /완료 확인 기준/ })).toHaveValue(verification)
  expect((await state(page, project.id)).decisions[0]).toEqual(current)
  expect((await state(page, project.id)).runs.filter((run) => run.kind === 'change')).toHaveLength(0)
  await enter(page, page.getByRole('button', { name: '최신 개정 열기' }))
  // Without an opinion a return cannot be sent; with one the same request is redrafted without a restart.
  const reject = page.getByRole('button', { name: '거절', exact: true })
  await expect(reject).toBeDisabled()
  const opinion = '권한별 결과를 나눠 적어 주세요.'
  const field = page.getByRole('textbox', { name: /수정 요청이나 거절에 남길 의견/ })
  await field.fill(opinion)
  await page.route(
    `**${path}/review`,
    async (route) =>
      route.fulfill({
        status: 503,
        contentType: 'application/json',
        body: JSON.stringify({ error: { code: 'unavailable', message: '검증용 판단 실패' } }),
      }),
    { times: 1 }
  )
  await enter(page, reject)
  await expect(page.getByRole('alert')).toContainText('검증용 판단 실패')
  await expect(field).toHaveValue(opinion)
  await enter(page, reject)
  await expect
    .poll(async () => {
      const { revision, status, opinion } = (await state(page, project.id)).decisions[0]!
      return { redrafted: revision > current.revision + 1, status, opinion: opinion?.body }
    })
    .toEqual({ redrafted: true, status: 'proposed', opinion })
  await enter(page, page.getByRole('button', { name: '최신 개정 열기' }))
  await expect(page.getByText(/이 의견을 반영해 다시 쓴 후보입니다/)).toBeVisible()
  await expect(page.getByText(opinion)).toBeVisible()
  const redrafts = (await state(page, project.id)).runs.filter((run) => run.redraft)
  expect(redrafts).toHaveLength(1)
  expect((await state(page, project.id)).runs.filter((run) => run.kind === 'change')).toHaveLength(0)
})

test('reviews prerequisite content together and approves exact bundle revisions with the keyboard', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'review-bundle-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  for (const title of ['선행 요구', '후속 요구'])
    expect(
      (
        await request.post(`/api/projects/${project.id}/requests`, {
          headers,
          data: { title, body: title + '의 새 동작' },
        })
      ).status()
    ).toBe(200)
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await expect.poll(async () => (await state(page, project.id)).decisions.length).toBe(2)
  const initial = await state(page, project.id)
  const parent = initial.decisions.find(
    (decision) => initial.requests.find((item) => item.id === decision.requestId)?.title === '선행 요구'
  )!
  const child = initial.decisions.find((decision) => decision.id !== parent.id)!
  expect(
    (
      await page.request.put(`/api/projects/${project.id}/decisions/${child.id}`, {
        data: {
          revision: child.revision,
          body: child.body,
          verification: child.verification,
          prerequisites: [parent.id],
        },
      })
    ).status()
  ).toBe(200)
  await enter(page, page.getByRole('button', { name: '02 요청과 ADR 결정' }))
  await enter(page, page.getByRole('button', { name: /후속 요구/ }))
  await enter(page, page.getByRole('button', { name: '요청과 선행 결정 함께 검토' }))
  await expect(page.getByRole('heading', { name: '결정 묶음 검토' })).toBeVisible()
  const bundle = page
    .locator('section')
    .filter({ has: page.getByRole('heading', { name: '결정 묶음 검토', exact: true }) })
  await expect(bundle.locator('pre.document').filter({ hasText: '선행 요구의 새 동작' })).toBeVisible()
  await expect(bundle.locator('pre.document').filter({ hasText: '후속 요구의 새 동작' })).toBeVisible()
  await enter(page, page.getByRole('button', { name: '검토한 2개 개정 함께 승인' }))
  await expect
    .poll(async () =>
      (await state(page, project.id)).decisions.every((decision) => decision.status === 'approved')
    )
    .toBe(true)
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(2)
})
