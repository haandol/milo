import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

test('reviews bounded-context responsibilities, rule ownership and flow before adopting the exact model revision', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'contexts-' + randomUUID().slice(0, 8), true)
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByRole('button', { name: '온톨로지 후보 생성', exact: true }).click()
  await expect.poll(async () => (await state(page, project.id)).ontologies.length).toBe(1)
  const data = await state(page, project.id)
  const model = data.ontologies[0]!
  const record = page.locator(`#ontology-${model.id}`)
  await expect(record.getByRole('heading', { name: 'Orders · orders' })).toBeVisible()
  await expect(
    record.getByText('책임: Preserve authorized order lookup and its returned result.')
  ).toBeVisible()
  await record.getByText('업무 규칙과 실현 ADR', { exact: true }).click()
  await expect(record.getByRole('heading', { name: 'Authorized lookup · orders' })).toBeVisible()
  await expect(
    record
      .locator('article')
      .filter({ has: page.getByRole('heading', { name: 'Authorized lookup · orders' }) })
      .getByText('Only authorized users may read orders.', { exact: false })
  ).toBeVisible()
  await record.getByText('업무 단계의 입력·결과·선행 조건', { exact: true }).click()
  await expect(record.getByRole('heading', { name: 'Return order · orders' })).toBeVisible()
  await expect(record.getByText('선행 단계: request-lookup', { exact: false })).toBeVisible()
  await record.getByRole('button', { name: '이 온톨로지 채택' }).focus()
  await page.keyboard.press('Enter')
  await expect.poll(async () => (await state(page, project.id)).ontologies[0]?.status).toBe('adopted')
  const final = await state(page, project.id)
  expect(final.baselines.find((b) => b.id === final.project.baselineId)!.ontologyId).toBe(model.id)
  expect(final.ontologies[0]!.businessModel).toEqual(model.businessModel)
  expect(final.pulls).toEqual([])
})
