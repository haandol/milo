// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import type { UiTestReport } from '@milo/core'
import { enter, login, prepareProject, state, typeWithKeyboard } from './helpers.js'

// The local seed account the definition declares; the browser fixture's runner echoes both values in each side's
// log, as a seed command that prints them would (server/internal/api/browserfixture/runner.go).
const USERNAME = 'member@example.test'
const PASSWORD = 'local-only-pass'
const DEFINITION = `---
name: UI 테스트 정의
preview:
  command: [node, app.mjs]
  port: 4100
  routes: [/orders]
uiTest:
  seed: [node, seed.mjs]
  accounts:
    member:
      username: ${USERNAME}
      password: ${PASSWORD}
  login:
    route: /login
    username: { by: name, name: Email }
    password: { by: name, name: Password }
    submit: { by: role, role: button, name: Sign in }
---
`

test("shows an evaluation's UI test report beside the run, as text, without deciding the pull request", async ({
  page,
  request,
  browser,
  baseURL,
}) => {
  const headers = { authorization: 'Bearer test-admin-token' }
  const project = await prepareProject(request, 'uitests-' + randomUUID().slice(0, 8))
  const defined = await request.post('/__fixture/definition', {
    headers,
    data: { projectId: project.id, content: DEFINITION },
  })
  expect(defined.ok()).toBe(true)
  expect(((await defined.json()) as { status: string }).status).toBe('proposed')

  // The candidate profile shows the lane's settings, an account's password only as set.
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const card = page
    .locator('article.record')
    .filter({ has: page.getByText('UI 테스트 정의', { exact: true }) })
  await card.getByText('저장소 정의 설정 (선정·쓰기 반영·훅)', { exact: true }).click()
  const settings = card.locator('dt', { hasText: 'UI 테스트' })
  await expect(settings.getByText('현재와 다름')).toBeVisible()
  const lane = card.locator('dd').filter({ hasText: '시험 계정 준비' })
  await expect(lane).toContainText('시험 계정 준비: node seed.mjs · 제한 60초')
  await expect(lane).toContainText(`계정 member: 사용자 이름 ${USERNAME} · 암호 로컬 시험 값(설정됨)`)
  await expect(lane).toContainText(
    '로그인: /login · 사용자 이름 이름 "Email" · 암호 이름 "Password" · 제출 button "Sign in"'
  )
  await expect(lane).not.toContainText(PASSWORD)
  await card.getByRole('button', { name: '이 버전 적용' }).click()
  const candidate = (await state(page, project.id)).profiles.find(
    (profile) => profile.name === 'UI 테스트 정의'
  )!
  await expect.poll(async () => (await state(page, project.id)).project.profileId).toBe(candidate.id)
  // The definition's commit moved the branch, so the request is analysed on the baseline of that commit.
  await request.post(`/api/projects/${project.id}/runs`, { headers, data: { kind: 'baseline' } })
  let baseline: Awaited<ReturnType<typeof state>>['baselines'][number] | undefined
  await expect
    .poll(async () => {
      baseline = (await state(page, project.id)).baselines.find((item) => item.status === 'candidate')
      return baseline !== undefined
    })
    .toBe(true)
  const adopted = await request.post(`/api/projects/${project.id}/baselines/${baseline!.id}/adopt`, {
    headers,
    data: { revision: baseline!.revision },
  })
  expect(adopted.ok()).toBe(true)
  expect((await state(page, project.id)).project.profileId).toBe(candidate.id)

  await enter(page, page.getByRole('button', { name: '02 요청과 ADR 결정' }))
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '요청 제목' }), '주문 조회 안내서 수정')
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '요청 내용' }),
    '안내서의 오타를 고치고 주문 내역 화면을 보존합니다.'
  )
  await enter(page, page.getByRole('button', { name: '요청 접수' }))
  await enter(page, page.getByRole('button', { name: /Requested order lookup change/ }))
  await enter(page, page.getByRole('button', { name: '이 개정 승인' }))
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)
  const delivered = await state(page, project.id)
  const run = delivered.runs.find((item) => item.kind === 'change')!
  const round = run.attempts.at(-1)!.round
  // The run carries the report's summary for the evaluated round; neither the summary nor any other state holds
  // an image, and the run holds no account value.
  expect(run.uiTestReport).toMatchObject({
    round,
    status: 'ran',
    skipReason: null,
    refused: 1,
    scenarios: [
      { scenarioId: 'lookup-guide-wording', base: 'passed', candidate: 'passed', screenshots: 2 },
      { scenarioId: 'lookup-order-history', base: 'passed', candidate: 'failed', screenshots: 1 },
    ],
  })
  expect(JSON.stringify(delivered)).not.toContain('iVBORw0KGgo')
  expect(JSON.stringify(run.uiTestReport)).not.toContain(PASSWORD)
  // A failed UI test changes nothing of the pull request: it is no draft, and its description gives only the
  // round, the counts and where to see the report.
  const pull = delivered.pulls[0]!
  expect(pull.remote.draft).toBe(false)
  const source = (await (await request.post('/__fixture/source-state', { headers })).json()) as {
    lastPublish: { body: string; draft: boolean }
  }
  expect(source.lastPublish.draft).toBe(false)
  expect(source.lastPublish.body).toContain(
    `UI 테스트: 라운드 ${round} · 시나리오 2개 · 변경 후 통과 1, 실패 1, 미실행 0 · 변경 전 통과 2, 실패 0, 미실행 0 · ` +
      `스크린샷 3장 · 판정에 쓰지 않는 리뷰 근거 · Milo 콘솔의 실행 ${run.id} 상세에서 확인`
  )
  for (const value of [PASSWORD, USERNAME, '<b>x</b>', 'iVBORw0KGgo'])
    expect(source.lastPublish.body).not.toContain(value)

  // The report and each capture load only when asked for.
  const asked: string[] = []
  page.on('request', (sent) => {
    if (sent.url().includes('/ui-tests')) asked.push(new URL(sent.url()).pathname)
  })
  await enter(page, page.getByRole('button', { name: '03 실행과 PR' }))
  await enter(page, page.getByRole('button', { name: new RegExp(run.id.slice(0, 8)) }))
  const region = page.getByRole('region', { name: 'UI 테스트 리포트' })
  await expect(region.getByRole('heading', { name: 'UI 테스트 리포트' })).toBeVisible()
  await expect(region).toContainText('리뷰 근거이며 시나리오 판정·일반 PR 자격·리뷰 등급에 쓰이지 않습니다')
  await expect(region).toContainText(`라운드 ${round}`)
  await expect(region.getByRole('list')).toHaveCount(0)
  expect(asked).toEqual([])
  await enter(page, region.getByRole('button', { name: '리포트 보기' }))
  const steps = (scenario: string, caption: '변경 전' | '변경 후') =>
    region.getByRole('list', { name: `${scenario} ${caption} 단계` }).getByRole('listitem')
  await expect(steps('lookup-guide-wording', '변경 후')).toHaveCount(9)
  expect(asked).toEqual([`/api/projects/${project.id}/runs/${run.id}/ui-tests`])
  await expect(region.getByRole('img')).toHaveCount(0)

  // Each scenario shows the base and the change next to each other, the declared login apart from the test.
  const pair = region
    .locator('.ui-test-pair')
    .filter({ has: page.getByRole('heading', { name: /lookup-guide-wording/ }) })
  await expect(pair.locator('figcaption')).toHaveText(['변경 전 · 통과', '변경 후 · 통과'])
  const [before, after] = await pair
    .getByRole('figure')
    .evaluateAll((figures) => figures.map((figure) => figure.getBoundingClientRect()))
  expect(Math.abs(before!.top - after!.top)).toBeLessThan(1)
  expect(after!.left).toBeGreaterThan(before!.right - 1)
  const wording = steps('lookup-guide-wording', '변경 후')
  await expect(wording.locator('.badge')).toHaveText([...Array(5).fill('로그인'), ...Array(4).fill('시험')])
  await expect(wording.nth(0)).toContainText('로그인 화면 열기 · 통과')
  await expect(wording.nth(6)).toContainText('fill 이름 "Search" ← account:member.username · 통과')
  await expect(wording.nth(7)).toContainText('expect heading "Order lookup guide" 보임 · 통과')

  // The failing side shows its failure, and the page's markup as text, never as markup.
  const history = steps('lookup-order-history', '변경 후')
  await expect(history.nth(1)).toContainText('expect 글자 "Order history" · 실패 · 기대와 다름')
  await expect(history.nth(1)).toContainText('관찰: <b>x</b> Orders')
  await expect(history.nth(2)).toContainText('click link "Next page" · 건너뜀')
  await expect(region.locator('b')).toHaveCount(0)
  await expect(region).toContainText('.milo-evaluation/ui/extra.json · 형식 오류')

  // The seed's echo reaches the console only as the account's name.
  await region.getByText('변경 전 앱 준비 로그', { exact: true }).click()
  await expect(region).toContainText('seeded [account:member.username] with [account:member.password]')
  for (const value of [PASSWORD, USERNAME]) await expect(region).not.toContainText(value)

  // A capture loads when its button is pressed.
  await enter(page, region.getByRole('button', { name: 'lookup-guide-wording 변경 후 단계 9 스크린샷 보기' }))
  const shot = region.getByRole('img', { name: 'lookup-guide-wording 변경 후 단계 9' })
  await expect(shot).toBeVisible()
  await expect(shot).toHaveAttribute('src', /^data:image\/png;base64,iVBORw0KGgo/)
  await expect(region.getByRole('img')).toHaveCount(1)
  await enter(page, region.getByRole('button', { name: 'lookup-order-history 변경 후 단계 2 스크린샷 보기' }))
  await expect(region.getByRole('img', { name: 'lookup-order-history 변경 후 단계 2' })).toBeVisible()
  expect(asked.filter((path) => path.includes('/ui-tests/screens/'))).toHaveLength(2)

  // The report holds no image and no account value; one who is no member reads neither it nor a capture.
  const report = (await (
    await page.request.get(`/api/projects/${project.id}/runs/${run.id}/ui-tests`)
  ).json()) as { report: UiTestReport }
  const reported = JSON.stringify(report)
  for (const value of [PASSWORD, USERNAME, 'iVBORw0KGgo']) expect(reported).not.toContain(value)
  const screenId = report.report.results[0]!.candidate.steps[8]!.screen!.screenId!
  const outsider = await browser.newContext({ baseURL })
  try {
    const outsiderPage = await outsider.newPage()
    await login(outsiderPage, 'test-outsider-token')
    for (const path of ['ui-tests', `ui-tests/screens/${screenId}`]) {
      const denied = await outsiderPage.request.get(`/api/projects/${project.id}/runs/${run.id}/${path}`)
      expect(denied.status()).toBe(403)
      expect(await denied.text()).not.toContain('iVBORw0KGgo')
    }
  } finally {
    await outsider.close()
  }
})
