import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

test('shows context-owned work, realizing clauses and business verification before decision approval', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'analysis-scope-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const created = await page.request.post(`/api/projects/${project.id}/requests`, {
    data: { title: '검토할 주문 기능', body: 'Add the requested order filter.' },
  })
  expect(created.status()).toBe(200)
  const item = await created.json()
  await expect
    .poll(
      async () =>
        (await state(page, project.id)).requests.find((r) => r.id === item.id)?.analysis?.workScope?.workUnits
          .length
    )
    .toBeGreaterThan(0)
  await page.getByRole('button', { name: /02 요청/ }).click()
  await page
    .getByRole('button')
    .filter({ has: page.getByText('검토할 주문 기능', { exact: true }) })
    .click()
  await expect(page.getByRole('heading', { name: '업무 경계별 작업 범위' })).toBeVisible()
  await expect(
    page.getByText('고정 ADR·코드·문서에서 확인한 책임과 허용 범위입니다.', { exact: false })
  ).toBeVisible()
  const data = await state(page, project.id)
  const analysis = data.requests.find((r) => r.id === item.id)!.analysis!
  const scope = analysis.workScope!
  await expect(page.getByText(scope.workUnits[0]!.responsibility, { exact: true })).toBeVisible()
  await expect(
    page.getByRole('heading', {
      name: `${scope.scenarios[0]!.id} · ${scope.scenarios[0]!.criterion}`,
      exact: true,
    })
  ).toBeVisible()
  await expect(
    page.getByText('기대 결과: ' + scope.scenarios[0]!.expectedOutcome, { exact: false })
  ).toBeVisible()
  expect(analysis.ontologyId).toBeNull()
  await expect(page.getByText('온톨로지 미사용', { exact: true })).toBeVisible()
  expect(analysis.baselineRevision).toBeGreaterThan(0)
  expect(data.pulls).toEqual([])
  expect(data.decisions.every((decision) => decision.status !== 'approved')).toBe(true)
})

test('lists each open question of an analysis and states that it used no ontology', async ({
  page,
  request,
}) => {
  // The isolated fixture server asks one business question for projects named `clarify-*`.
  const project = await prepareProject(request, 'clarify-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const created = await page.request.post(`/api/projects/${project.id}/requests`, {
    data: { title: '확인할 환불 요청', body: 'Customers should get refunds.' },
  })
  expect(created.status()).toBe(200)
  const item = await created.json()
  await expect
    .poll(async () => (await state(page, project.id)).requests.find((r) => r.id === item.id)?.state)
    .toBe('needs_clarification')
  const analysis = (await state(page, project.id)).requests.find((r) => r.id === item.id)!.analysis!
  expect(analysis.uncertainties.length).toBeGreaterThan(0)
  await page.getByRole('button', { name: /02 요청/ }).click()
  await page
    .getByRole('button')
    .filter({ has: page.getByText('확인할 환불 요청', { exact: true }) })
    .click()
  await expect(page.getByRole('heading', { name: '확인 필요', exact: true })).toBeVisible()
  for (const question of analysis.uncertainties)
    await expect(page.getByText(question, { exact: true })).toBeVisible()
  await expect(page.getByText('온톨로지 미사용', { exact: true })).toBeVisible()
  expect(analysis.ontologyId).toBeNull()
  // Open questions start no code work.
  await expect(page.getByRole('button', { name: '수정·검사·PR 만들기' })).toHaveCount(0)
  expect((await state(page, project.id)).runs.filter((run) => run.kind === 'change')).toEqual([])
})

test('shows a conflict between code and approved documents apart from missing evidence and starts no code work', async ({
  page,
  request,
}) => {
  // The isolated fixture server marks the first analysed rule as conflicting for projects named `conflict-*`.
  const project = await prepareProject(request, 'conflict-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const created = await page.request.post(`/api/projects/${project.id}/requests`, {
    data: { title: '충돌을 확인할 주문 요청', body: 'Restore the order access rule.' },
  })
  expect(created.status()).toBe(200)
  const item = await created.json()
  await expect
    .poll(async () => (await state(page, project.id)).requests.find((r) => r.id === item.id)?.state)
    .toBe('needs_clarification')
  const analysis = (await state(page, project.id)).requests.find((r) => r.id === item.id)!.analysis!
  const rule = analysis.workScope!.rules[0]!
  expect(rule.sourceVerdict).toBe('conflicting')
  const conflict = analysis.uncertainties.find((question) =>
    question.startsWith('코드와 승인 문서가 이 업무 의미를 서로 다르게 말합니다.')
  )
  expect(conflict).toContain(rule.id)
  expect(analysis.uncertainties).not.toContain(`업무 의미의 근거 확인이 필요합니다: ${rule.id}`)
  await page.getByRole('button', { name: /02 요청/ }).click()
  await page
    .getByRole('button')
    .filter({ has: page.getByText('충돌을 확인할 주문 요청', { exact: true }) })
    .click()
  await expect(page.getByText('코드와 승인 문서의 의미 확인', { exact: true })).toBeVisible()
  await expect(
    page.getByRole('heading', { name: `코드·승인 문서 충돌 · 규칙 · ${rule.name} (${rule.id})`, exact: true })
  ).toBeVisible()
  await expect(page.getByText(conflict!, { exact: true })).toBeVisible()
  // A conflicting meaning starts no code work until a decision settles it.
  await expect(page.getByRole('button', { name: '수정·검사·PR 만들기' })).toHaveCount(0)
  expect((await state(page, project.id)).runs.filter((run) => run.kind === 'change')).toEqual([])
})
