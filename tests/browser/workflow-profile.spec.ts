import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

test('preserves an invalid workflow edit, rejects approval bypass, then saves and selects the reviewed valid revision', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'workflow-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByText('프로파일 새 개정', { exact: true }).click()
  await page.getByRole('textbox', { name: '프로파일 이름' }).fill('검토한 워크플로우')
  await page.getByRole('textbox', { name: '개발 검사 명령', exact: true }).fill('node --test')
  await page.getByRole('textbox', { name: '필수 외부 CI 검사 이름', exact: true }).fill('test')
  await page.getByText('워크플로우 고급 편집', { exact: true }).click()
  await page.getByRole('button', { name: '입력한 검사의 기본 워크플로우 만들기' }).click()
  const editor = page.getByRole('textbox', { name: '워크플로우 정의' })
  const valid = await editor.inputValue()
  const before = await state(page, project.id)
  const invalid = JSON.parse(valid)
  invalid.steps.find((step: { stage: string }) => step.stage === 'change').preconditions = []
  const changed = JSON.stringify(invalid)
  await editor.fill(changed)
  await page.getByRole('button', { name: '프로파일 후보 저장' }).click()
  await expect(page.getByRole('alert')).toBeVisible()
  await expect(editor).toHaveValue(changed)
  expect((await state(page, project.id)).project.profileId).toBe(before.project.profileId)
  expect((await state(page, project.id)).profiles).toEqual(before.profiles)
  await editor.fill(valid)
  await page.getByRole('button', { name: '프로파일 후보 저장' }).click()
  await expect
    .poll(async () => (await state(page, project.id)).profiles.length)
    .toBe(before.profiles.length + 1)
  const candidate = (await state(page, project.id)).profiles.find(
    (profile) => profile.name === '검토한 워크플로우'
  )!
  expect(candidate.workflow).toEqual(JSON.parse(valid))
  expect((await state(page, project.id)).project.profileId).toBe(before.project.profileId)
  const record = page
    .locator('article.record')
    .filter({ has: page.getByText('검토한 워크플로우', { exact: true }) })
  await record.getByText('워크플로우의 책임·입력·결과', { exact: true }).click()
  await expect(record.getByText('새 계약의 정확한 승인', { exact: false })).toBeVisible()
  await record.getByRole('button', { name: '이 버전 적용' }).focus()
  await page.keyboard.press('Enter')
  await expect.poll(async () => (await state(page, project.id)).project.profileId).toBe(candidate.id)
  expect((await state(page, project.id)).pulls).toEqual([])
})
