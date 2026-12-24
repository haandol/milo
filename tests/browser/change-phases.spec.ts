// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, typeWithKeyboard } from './helpers.js'

test('shows the current phase of a change run and every plan revision with the evaluation that asked for it', async ({
  page,
  request,
}) => {
  const headers = { authorization: 'Bearer test-admin-token' }
  const project = await prepareProject(request, 'phases-' + randomUUID().slice(0, 8))
  // The re-plan after the first revision's evaluation waits until the test releases it.
  expect(
    (
      await request.post('/__fixture/hold', {
        headers,
        data: { projectId: project.id, phase: 'plan', planRevision: 1 },
      })
    ).ok()
  ).toBe(true)
  let held = true
  try {
    await login(page)
    await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
    await enter(page, page.getByRole('button', { name: '02 요청과 ADR 결정' }))
    await typeWithKeyboard(page, page.getByRole('textbox', { name: '요청 제목' }), '다시 계획한 안내서 수정')
    await typeWithKeyboard(
      page,
      page.getByRole('textbox', { name: '요청 내용' }),
      '안내서의 오타와 어조를 고치고 조회 권한 검사를 보존합니다.'
    )
    await enter(page, page.getByRole('button', { name: '요청 접수' }))
    await enter(page, page.getByRole('button', { name: /Requested order lookup change/ }))
    await enter(page, page.getByRole('button', { name: '이 개정 승인' }))
    // The first revision was built and evaluated; the evaluation asked for a re-plan, which now runs.
    await expect
      .poll(
        async () => {
          const run = (await state(page, project.id)).runs.find((item) => item.kind === 'change')
          return run && [run.status, run.phase, run.plans?.length, run.evaluation?.followed]
        },
        { timeout: 30_000 }
      )
      .toEqual(['running', 'planning', 1, 'replan'])
    const run = (await state(page, project.id)).runs.find((item) => item.kind === 'change')!

    await enter(page, page.getByRole('button', { name: '03 실행과 PR' }))
    await enter(page, page.getByRole('button', { name: new RegExp(run.id.slice(0, 8)) }))
    const phases = page.getByRole('region', { name: '계획과 평가' })
    await expect(phases.locator('p').first()).toHaveText('현재 단계: 계획 중 · 계획 개정 1 · 계획 시도 1회')
    await expect(phases).toContainText(
      '최근 평가(1회차 빌드, 계획 개정 1): 평가자의 선택 다시 계획 · 따른 단계 다시 계획 · PHASES-REPLAN-FEEDBACK'
    )

    expect((await request.post('/__fixture/release', { headers })).ok()).toBe(true)
    held = false
    await expect
      .poll(async () => (await state(page, project.id)).runs.find((item) => item.id === run.id)?.status, {
        timeout: 30_000,
      })
      .toBe('completed')
    const done = (await state(page, project.id)).runs.find((item) => item.id === run.id)!
    expect(done.plans!.map((plan) => plan.revision)).toEqual([1, 2])
    expect(done.attempts.map((attempt) => attempt.round)).toEqual([1, 2])

    // Once the run ended the area shows its state, the latest evaluation's choice and the step it followed.
    await expect(phases.locator('p').first()).toHaveText(/^상태: .+ · 계획 개정 2 · 계획 시도 2회$/)
    await expect(phases).toContainText(
      '최근 평가(2회차 빌드, 계획 개정 2): 평가자의 선택 실행 근거 없이 받아들임 · 따른 단계 실행 근거 없이 받아들임'
    )
    const revision = (number: number) =>
      phases.getByRole('group').filter({ has: page.locator('summary', { hasText: `계획 개정 ${number}` }) })
    // Revision 2: why it was made, the evaluation result of the round that asked for it, and its own plan.
    await expect(revision(2).locator('summary')).toHaveText('계획 개정 2 · 1회차 평가 뒤 다시 계획')
    await enter(page, revision(2).locator('summary'))
    await expect(revision(2)).toContainText(
      '다시 계획한 이유: PHASES-REPLAN-FEEDBACK read the guide through its lookup command'
    )
    const asked = revision(2).getByRole('region', { name: '계획 개정 2 · 다시 계획을 요구한 평가 결과' })
    await expect(asked.getByRole('heading')).toHaveText('이 개정을 요구한 평가 결과 · 1회차 빌드')
    await expect(asked).toContainText(
      'lookup-guide-wording · 실패 · 근거: 실패 · 평가 프로브: 변경 전 실패(종료 1) · 변경 후 실패(종료 1)'
    )
    await expect(asked).toContainText('PHASES-ROUND-OUTPUT lookup-guide-wording failed on the change')
    await expect(asked).toContainText(
      'lookup-guide-tone · 확인 불가 · 근거: 근거 없음 · 평가 프로브: 변경 전 통과(종료 0) · 변경 후 통과(종료 0)'
    )
    await expect(revision(2)).toContainText('PHASES-INTERFACE-2 lookup-guide-wording: docs/guide.md')
    await expect(revision(2)).toContainText('PHASES-METHOD-2 read docs/guide.md for lookup-guide-tone')
    // Revision 1 was the first plan: no reason and no evaluation asked for it.
    await expect(revision(1).locator('summary')).toHaveText('계획 개정 1')
    await enter(page, revision(1).locator('summary'))
    await expect(revision(1)).toContainText('PHASES-INTERFACE-1 lookup-guide-wording: docs/guide.md')
    await expect(revision(1)).not.toContainText('다시 계획한 이유')
    await expect(revision(1).getByRole('region')).toHaveCount(0)

    // The latest verification shows the scenario accepted without execution evidence as such.
    const verification = page.getByRole('region', { name: '업무 계약 검증' })
    const scenario = (id: string) =>
      verification.getByRole('article').filter({ has: page.getByRole('heading', { name: new RegExp(id) }) })
    await expect(scenario('lookup-guide-wording')).toContainText('근거: 실행 근거 · 바뀌는 동작')
    await expect(scenario('lookup-guide-tone')).toContainText(
      '근거: 실행 근거 없음(리뷰에서 확인) · 바뀌는 동작'
    )
  } finally {
    if (held) await request.post('/__fixture/release', { headers })
  }
})
