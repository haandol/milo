// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, typeWithKeyboard } from './helpers.js'

test('shows for each scenario whether executed evidence proves it, it has no execution evidence, or it failed', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'evidence-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await enter(page, page.getByRole('button', { name: '02 요청과 ADR 결정' }))
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '요청 제목' }), '근거가 다른 세 시나리오')
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '요청 내용' }),
    '안내서의 오타를 고치고 조회 권한 검사를 보존합니다.'
  )
  await enter(page, page.getByRole('button', { name: '요청 접수' }))
  await enter(page, page.getByRole('button', { name: /Requested order lookup change/ }))
  await enter(page, page.getByRole('button', { name: '이 개정 승인' }))
  // The preserved scenario fails every round, so the run ends at its round limit with a draft.
  await expect
    .poll(async () => (await state(page, project.id)).runs.find((item) => item.kind === 'change')?.stage, {
      timeout: 30_000,
    })
    .toBe('draft_published')
  const run = (await state(page, project.id)).runs.find((item) => item.kind === 'change')!
  expect(run.businessVerification!.scenarios.map((scenario) => [scenario.id, scenario.evidence])).toEqual([
    ['lookup-guide-wording', 'executed'],
    ['lookup-guide-reading', 'none'],
    ['lookup-authorization-kept', 'none'],
  ])

  await enter(page, page.getByRole('button', { name: '03 실행과 PR' }))
  await enter(page, page.getByRole('button', { name: new RegExp(run.id.slice(0, 8)) }))
  const verification = page.getByRole('region', { name: '업무 계약 검증' })
  const scenario = (id: string) =>
    verification.getByRole('article').filter({ has: page.getByRole('heading', { name: new RegExp(id) }) })
  // Executed evidence: the fixed probe failed on the base and passed on the change.
  await expect(scenario('lookup-guide-wording').getByRole('heading')).toHaveText(
    'lookup-guide-wording · 통과'
  )
  await expect(scenario('lookup-guide-wording')).toContainText('근거: 실행 근거 · 바뀌는 동작')
  await expect(scenario('lookup-guide-wording')).toContainText(
    '평가 프로브: 변경 전 실패(종료 1) · 변경 후 통과(종료 0)'
  )
  // No execution evidence: the probe already passed on the base, so it proves no changed behavior, and no
  // reading of the code counts the scenario as met.
  await expect(scenario('lookup-guide-reading').getByRole('heading')).toHaveText(
    'lookup-guide-reading · 확인 불가'
  )
  await expect(scenario('lookup-guide-reading')).toContainText('근거: 근거 없음 · 바뀌는 동작')
  await expect(scenario('lookup-guide-reading')).toContainText(
    '평가 프로브: 변경 전 통과(종료 0) · 변경 후 통과(종료 0)'
  )
  // A failure: the change broke the preserved behavior its probe passed on the base.
  await expect(scenario('lookup-authorization-kept').getByRole('heading')).toHaveText(
    'lookup-authorization-kept · 실패'
  )
  await expect(scenario('lookup-authorization-kept')).toContainText('근거: 실패 · 유지되는 동작')
  await expect(scenario('lookup-authorization-kept')).toContainText(
    '평가 프로브: 변경 전 통과(종료 0) · 변경 후 실패(종료 1)'
  )
  await enter(page, scenario('lookup-authorization-kept').locator('summary', { hasText: '프로브 출력 발췌' }))
  await expect(scenario('lookup-authorization-kept')).toContainText(
    'lookup-authorization-kept failed on the change'
  )
})
