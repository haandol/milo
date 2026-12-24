import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

test('shows the actual change and frozen rule scenario results after approving the exact decision', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'business-check-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByRole('button', { name: /02 요청/ }).click()
  await page.getByRole('textbox', { name: '요청 제목' }).fill('주문 업무 검증')
  await page
    .getByRole('textbox', { name: '요청 내용' })
    .fill('Preserve authorized lookup while correcting the guide.')
  await page.getByRole('button', { name: '요청 접수', exact: true }).click()
  await page.getByRole('button', { name: /Requested order lookup change/ }).click()
  await page.getByRole('button', { name: '이 개정 승인', exact: true }).click()
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)
  const run = (await state(page, project.id)).runs.find((item) => item.kind === 'change')!
  await page.getByRole('button', { name: /03 실행/ }).click()
  await page.getByRole('button', { name: new RegExp(run.id.slice(0, 8)) }).click()
  const evidence = page.getByRole('region', { name: '업무 계약 검증' })
  await expect(evidence.getByRole('heading', { name: '업무 경계·시나리오 검증' })).toBeVisible()
  await expect(evidence.getByText('확인됨', { exact: true })).toBeVisible()
  await expect(
    evidence.getByText('기대 결과: Order lookup guide has a spelling error.', { exact: false })
  ).toBeVisible()
  await evidence.getByText('변경을 담당한 업무 경계', { exact: true }).click()
  await expect(evidence.getByText('변경: docs/guide.md', { exact: true })).toBeVisible()
  await expect(evidence.getByText(/test · .* · 종료 0/)).toBeVisible()
  expect(run.businessVerification!.scenarios[0]!.checkRefs).toEqual(['test'])
  expect(run.analysisSnapshot!.workScope!.scenarios[0]!.expectedOutcome).toBe(
    run.businessVerification!.scenarios[0]!.expectedOutcome
  )
})
