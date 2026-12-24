// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect, type Page } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

/** Submits and approves a request in the project, then opens its delivered PR's detail. */
async function deliver(page: Page, projectId: string, title: string) {
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(projectId)
  await page.getByRole('button', { name: '02 요청과 ADR 결정' }).click()
  await page.getByRole('textbox', { name: '요청 제목' }).fill(title)
  await page.getByRole('textbox', { name: '요청 내용' }).fill('문서의 오타를 수정합니다.')
  await page.getByRole('button', { name: '요청 접수' }).click()
  await page.getByRole('button', { name: /Requested order lookup change/ }).click()
  await page.getByRole('button', { name: '이 개정 승인' }).click()
  await expect.poll(async () => (await state(page, projectId)).pulls.length).toBe(1)
  await page.getByRole('button', { name: '03 실행과 PR' }).click()
  await page.getByRole('button', { name: new RegExp(title) }).click()
  await expect
    .poll(async () => {
      await page.getByRole('button', { name: '리뷰 등급 확인' }).click()
      return (await state(page, projectId)).pulls[0]?.tierJudgment?.status ?? null
    })
    .toBe('judged')
  return (await state(page, projectId)).pulls[0]!.tierJudgment!
}

/** The verification strength the project screen shows for the project's active profile. */
async function projectStrength(page: Page, projectId: string) {
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(projectId)
  await page.getByRole('button', { name: '01 프로젝트와 기준선' }).click()
  return page
    .locator('article.record')
    .filter({ hasText: '현재 사용' })
    .getByRole('group', { name: '검증 강도' })
}

test('shows the declared and missing check kinds on the project and beside the verification perspective, without changing the tier while no kind is declared', async ({
  page,
  request,
}) => {
  // Checks that declare no kind read as other: the project lacks a static check and a test.
  const weak = await prepareProject(request, 'strength-' + randomUUID().slice(0, 8))
  const strong = await prepareProject(request, 'strength-' + randomUUID().slice(0, 8), false, [
    { name: 'test', command: ['node', '--test'], kind: 'test' },
    { name: 'types', command: ['node', '--test'], kind: 'type' },
  ])
  await login(page)

  const weakProject = await projectStrength(page, weak.id)
  await expect(weakProject).toContainText('선언된 검사 종류: 기타(other)')
  await expect(weakProject.getByRole('list', { name: '검사 종류' })).toHaveText('test · 기타(other)')
  await expect(weakProject).toContainText(
    '검증 강도 부족 · 빠진 종류: 정적 검사(타입 검사 또는 린트), 테스트'
  )
  await expect(weakProject).toContainText('종류를 선언한 검사가 없어 리뷰 등급은 바뀌지 않습니다.')
  const strongProject = await projectStrength(page, strong.id)
  await expect(strongProject).toContainText('선언된 검사 종류: 타입 검사(type), 테스트(test)')
  await expect(strongProject.getByRole('listitem')).toHaveText([
    'test · 테스트(test)',
    'types · 타입 검사(type)',
  ])
  await expect(strongProject).toContainText('정적 검사와 테스트가 모두 있습니다.')
  await expect(strongProject).not.toContainText('빠진 종류')

  const weakJudgment = await deliver(page, weak.id, '검증 강도가 약한 변경')
  expect(weakJudgment.verificationStrength).toEqual({
    kinds: ['other'],
    missing: ['static', 'test'],
    declared: false,
  })
  const perspectives = page.getByRole('list', { name: '관점별 판정' })
  const shown = perspectives.getByRole('group', { name: '검증 강도' })
  await expect(shown).toContainText('검증 강도 부족 · 빠진 종류: 정적 검사(타입 검사 또는 린트), 테스트')
  await expect(shown).toContainText('종류를 선언한 검사가 없어 이 표시는 리뷰 등급을 바꾸지 않습니다.')
  await expect(
    perspectives.getByRole('listitem').filter({ has: page.getByRole('group', { name: '검증 강도' }) })
  ).toContainText('검증 근거')

  const strongJudgment = await deliver(page, strong.id, '검증 강도가 충분한 변경')
  expect(strongJudgment.verificationStrength).toEqual({
    kinds: ['type', 'test'],
    missing: [],
    declared: true,
  })
  await expect(
    page.getByRole('list', { name: '관점별 판정' }).getByRole('group', { name: '검증 강도' })
  ).toContainText('정적 검사와 테스트가 모두 있습니다.')
  // Without a declared kind the strength is display only: the same change is judged the same either way.
  expect(weakJudgment.tier).toBe(strongJudgment.tier)
  expect(weakJudgment.perspectives).toEqual(strongJudgment.perspectives)
  expect(weakJudgment.requiredApprovals).toBe(strongJudgment.requiredApprovals)
})

test('keeps the verification perspective above low and says why once a declared kind leaves a test missing', async ({
  page,
  request,
}) => {
  const complete = await prepareProject(request, 'strength-' + randomUUID().slice(0, 8), false, [
    { name: 'test', command: ['node', '--test'], kind: 'test' },
    { name: 'lint', command: ['node', '--test'], kind: 'lint' },
  ])
  const lintOnly = await prepareProject(request, 'strength-' + randomUUID().slice(0, 8), false, [
    { name: 'lint', command: ['node', '--test'], kind: 'lint' },
  ])
  await login(page)
  await expect(await projectStrength(page, lintOnly.id)).toContainText(
    '검사 종류를 선언했으므로 이 프로젝트의 변경은 검증 근거 관점이 low가 아닙니다.'
  )

  const completeJudgment = await deliver(page, complete.id, '검사가 모두 있는 변경')
  expect(completeJudgment.perspectives.verification.tier).toBe('low')
  const refused = await deliver(page, lintOnly.id, '테스트 검사가 없는 변경')
  expect(refused.verificationStrength).toEqual({ kinds: ['lint'], missing: ['test'], declared: true })
  const reason = '검사 종류를 선언한 프로젝트의 등록 검사에 테스트(test)가 없어 low가 아닙니다.'
  expect(refused.perspectives.verification.tier).toBe('medium')
  expect(refused.perspectives.verification.reasons).toContain(reason)
  expect(refused.tier).not.toBe('low')
  // Only the verification perspective moves.
  expect(refused.perspectives.business).toEqual(completeJudgment.perspectives.business)
  expect(refused.perspectives.complexity).toEqual(completeJudgment.perspectives.complexity)
  expect(refused.perspectives.novelty).toEqual(completeJudgment.perspectives.novelty)

  const verification = page
    .getByRole('list', { name: '관점별 판정' })
    .getByRole('listitem')
    .filter({ hasText: '검증 근거' })
  await expect(verification).toContainText('검증 근거 · medium')
  await expect(verification).toContainText(reason)
  await expect(verification.getByRole('group', { name: '검증 강도' })).toContainText(
    '검사 종류를 선언한 프로젝트라 검증 근거 관점이 low가 아닙니다.'
  )
})

test("keeps a check's kind when an administrator's profile revision leaves its command unchanged", async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'strength-' + randomUUID().slice(0, 8), false, [
    { name: 'test', command: ['node', '--test'], kind: 'test' },
  ])
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const before = await state(page, project.id)
  await page.getByText('프로파일 새 개정', { exact: true }).click()
  await page.getByRole('textbox', { name: '프로파일 이름' }).fill('검사를 더한 개정')
  await page.getByRole('textbox', { name: '개발 검사 명령', exact: true }).fill('node --test\nnode lint.mjs')
  await page.getByRole('textbox', { name: '필수 외부 CI 검사 이름', exact: true }).fill('test')
  await page.getByRole('button', { name: '프로파일 후보 저장' }).click()
  await expect
    .poll(async () => (await state(page, project.id)).profiles.length)
    .toBe(before.profiles.length + 1)
  const revised = (await state(page, project.id)).profiles.find(
    (profile) => profile.name === '검사를 더한 개정'
  )!
  expect(revised.checks).toEqual([
    { name: '검사 1', command: ['node', '--test'], kind: 'test' },
    { name: '검사 2', command: ['node', 'lint.mjs'] },
  ])
  const record = page.locator('article.record').filter({ hasText: '검사를 더한 개정' })
  await expect(record.getByRole('list', { name: '검사 종류' })).toContainText('검사 1 · 테스트(test)')
  await expect(record.getByRole('list', { name: '검사 종류' })).toContainText('검사 2 · 기타(other)')
})
