// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, state, tabTo, typeWithKeyboard } from './helpers.js'

test('connects, approves, delivers, and displays a review tier with keyboard controls', async ({ page }) => {
  const name = '브라우저-' + randomUUID().slice(0, 8)
  // 1. Authenticate and connect the repository using the actual console.
  await login(page)
  await enter(page, page.getByRole('button', { name: '+ 프로젝트 연결' }))
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '프로젝트 이름' }), name)
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '저장소', exact: true }),
    'team/browser-' + name.split('-').at(-1)
  )
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '저장소 접근 토큰' }),
    'fixture-source-secret'
  )
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '개발 검사 명령 한 줄에 하나씩' }),
    'node --test'
  )
  // The provider reports only the development-style `test` check; the required acceptance CI has not run.
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '필수 외부 CI 검사 이름 한 줄에 하나씩' }),
    'acceptance'
  )
  await tabTo(page, page.getByRole('checkbox', { name: '온톨로지 사용 (기본 켜짐)' }))
  await page.keyboard.press('Space')
  await enter(page, page.getByRole('button', { name: '저장소 연결', exact: true }))
  await expect(page.getByRole('combobox', { name: '작업 프로젝트' })).toContainText(name)
  // The worker's other projects are listed too: read the id once the console has selected the new project.
  await expect(page.getByRole('combobox', { name: '작업 프로젝트' }).locator('option:checked')).toHaveText(
    name
  )
  const projectId = await page.getByRole('combobox', { name: '작업 프로젝트' }).inputValue()
  // 2. Inspect and adopt the unchanged baseline without creating a PR.
  await enter(page, page.getByRole('button', { name: '기준선 준비 시작' }))
  await expect(page.getByText('전체 6개 · 분석 6 · 제외 0 · 미확인 0')).toBeVisible()
  await enter(page, page.getByRole('button', { name: '이 개정 채택' }))
  // Adoption completes in the background work, which a loaded host can take longer than the default wait for.
  await expect
    .poll(async () => (await state(page, projectId)).project.baselineId, { timeout: 30_000 })
    .not.toBeNull()
  expect((await state(page, projectId)).pulls).toHaveLength(0)
  // 3. Submit a feature, review its exact decision, and approve it.
  await enter(page, page.getByRole('button', { name: '02 요청과 ADR 결정' }))
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '요청 제목' }), '배송 상태 필터 추가')
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '요청 내용' }),
    '새 기능으로 배송 상태 필터를 추가하고 기존 권한 검사를 보존합니다.'
  )
  await enter(page, page.getByRole('button', { name: '요청 접수' }))
  await expect(page.getByRole('button', { name: /Requested order lookup change/ })).toBeVisible()
  expect((await state(page, projectId)).runs.filter((run) => run.kind === 'change')).toHaveLength(0)
  await enter(page, page.getByRole('button', { name: /Requested order lookup change/ }))
  await expect(page.getByRole('heading', { name: '완료 확인 기준' })).toBeVisible()
  await enter(page, page.getByRole('button', { name: '이 개정 승인' }))
  await expect.poll(async () => (await state(page, projectId)).pulls.length).toBe(1)
  await enter(page, page.getByRole('button', { name: '03 실행과 PR' }))
  await enter(page, page.getByRole('button', { name: /배송 상태 필터 추가 검토 중/ }))
  await expect(page.getByRole('heading', { name: '외부 CI' })).toBeVisible()
  const requiredCi = page.getByRole('list', { name: '필수 외부 CI' })
  await expect(requiredCi.getByRole('listitem')).toHaveText([
    'acceptance · 필수 · 미확인 (아직 보고되지 않음)',
  ])
  await expect(page.getByRole('list', { name: '선택 검사' }).getByRole('listitem')).toHaveText([
    'test · 선택 · 통과 · 출처 확인',
  ])
  expect((await state(page, projectId)).pulls[0]!.developmentPassed).toBe(true)
  expect((await state(page, projectId)).pulls[0]!.remote.checks.map((check) => check.name)).toEqual(['test'])
  // 4. Keep training and independent validation examples separate.
  await enter(page, page.getByRole('button', { name: '04 자동화 정책' }))
  for (const example of [
    { id: '101', tier: 'low', purpose: 'training' },
    { id: '102', tier: 'medium', purpose: 'validation' },
    { id: '103', tier: 'high', purpose: 'validation' },
  ]) {
    await typeWithKeyboard(page, page.getByRole('textbox', { name: '연결 저장소의 PR 번호' }), example.id)
    await page.getByRole('combobox', { name: '사람이 판단한 등급' }).selectOption(example.tier)
    await page.getByRole('combobox', { name: '사용 목적' }).selectOption(example.purpose)
    await typeWithKeyboard(
      page,
      page.getByRole('textbox', { name: '판단 근거' }),
      example.tier === 'high' ? '권한 변경이므로 리뷰어 2명이 필요함' : '설명 문구 정정'
    )
    await enter(page, page.getByRole('button', { name: '실제 PR을 읽고 마킹' }))
    await expect(page.getByRole('textbox', { name: '연결 저장소의 PR 번호' })).toBeEmpty()
  }
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '기준 이름' }), '문구 정정')
  await page
    .getByRole('group', { name: '기준 도출에 사용할 예시' })
    .getByRole('checkbox', { name: /#101/ })
    .check()
  await enter(page, page.getByRole('button', { name: '예시에서 초안 만들기' }))
  await expect(page.getByRole('button', { name: '이 개정 활성화' })).toBeDisabled()
  await page
    .getByRole('group', { name: /도출과 분리된 검증 사례/ })
    .getByRole('checkbox', { name: /#102/ })
    .check()
  await page
    .getByRole('group', { name: /도출과 분리된 검증 사례/ })
    .getByRole('checkbox', { name: /#103/ })
    .check()
  await enter(page, page.getByRole('button', { name: '별도 사례 검증', exact: true }))
  await expect(page.getByRole('table')).toContainText('high')
  // The fast lane makes low judgeable, and no case confirms low yet.
  await expect(page.getByRole('button', { name: '이 개정 활성화' })).toBeDisabled()
  await page.getByRole('combobox', { name: '리뷰 등급 처리' }).selectOption('display')
  await enter(page, page.getByRole('button', { name: '처리 모드 저장' }))
  await expect.poll(async () => (await state(page, projectId)).project.reviewMode).toBe('display')
  // 5. Observe the tier label and prove that it did not merge the provider PR.
  await enter(page, page.getByRole('button', { name: '03 실행과 PR' }))
  await enter(page, page.getByRole('button', { name: /배송 상태 필터 추가 검토 중/ }))
  await expect
    .poll(async () => {
      await enter(page, page.getByRole('button', { name: '리뷰 등급 확인' }))
      return (await state(page, projectId)).pulls[0]!.remote.labels
    })
    .toContain('milo:review-high')
  const final = await state(page, projectId)
  expect(final.pulls[0]!.remote.state).toBe('open')
  expect(final.pulls[0]!.tierJudgment).toMatchObject({ tier: 'high', requiredApprovals: 2 })
  await page.evaluate(() => window.scrollTo(0, 0))
  await page.screenshot({ path: 'test-results/console-desktop.png', fullPage: true })
  await page.setViewportSize({ width: 390, height: 844 })
  await expect(page.getByRole('button', { name: '리뷰 등급 확인' })).toBeVisible()
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true)
  await page.screenshot({ path: 'test-results/console-mobile.png', fullPage: true })
})
