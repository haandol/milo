import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

test('places a request on the workflow canvas at its current stage and follows a state change within five seconds', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'dashboard-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await page.getByRole('button', { name: '05 팩토리 대시보드' }).click()
  await expect(page.getByRole('heading', { level: 1, name: '팩토리 대시보드' })).toBeVisible()

  // Without CloudWatch every header value is unknown with its reason, never zero.
  const metrics = page.getByRole('region', { name: '팩토리 지표' })
  for (const name of ['진행 중', '사람 대기', '병합', 'CI 최초 통과율', '스팬'])
    await expect(metrics.getByText(name, { exact: true })).toBeVisible()
  await expect(metrics.getByText('미확인', { exact: true })).toHaveCount(5)
  await expect(page.getByText('미확인 이유: CloudWatch 원격 측정이 구성되지 않았습니다.')).toBeVisible()

  const canvas = page.getByRole('img', { name: /작업 흐름 다이어그램/ })
  await expect(canvas).toBeVisible()
  for (const stage of [
    '접수',
    '요청 분석',
    '결정 확인',
    '계획',
    '코드 수정',
    '개발 검사',
    '독립 평가',
    'PR 전달',
    '리뷰 등급',
    '사람 승인',
    '바로 병합',
    '병합',
  ])
    await expect(canvas.getByText(stage, { exact: true })).toBeVisible()

  // The hand-offs join the stages in order; the re-build, re-plan and feedback loops return to earlier stages.
  const edges = canvas.locator('path.flow-edge')
  expect(
    await edges.evaluateAll((paths) =>
      paths.map((path) => {
        const data = (path as SVGPathElement).dataset
        return `${data.kind} ${data.from}>${data.to}`
      })
    )
  ).toEqual([
    'flow intake>analysis',
    'flow analysis>decision',
    'flow decision>plan',
    'flow plan>change',
    'flow change>checks',
    'flow checks>evaluation',
    'flow evaluation>delivery',
    'flow delivery>tier',
    'flow tier>approval',
    'flow tier>fastlane',
    'flow approval>merged',
    'flow fastlane>merged',
    'repair evaluation>change',
    'repair evaluation>plan',
    'feedback merged>analysis',
  ])
  await expect(canvas.getByText('검사·평가 실패 시 재시도', { exact: true })).toBeVisible()
  await expect(canvas.getByText('평가 후 다시 계획', { exact: true })).toBeVisible()
  await expect(canvas.getByText('피드백·반복 개선', { exact: true })).toBeVisible()
  const box = async (selector: string) => (await canvas.locator(selector).boundingBox())!
  const node = (stage: string) => box(`g.flow-node[data-stage="${stage}"] rect`)
  const width = (await node('intake')).width
  // Within a tenth of a node: stroke and arrowheads widen what a box measures, never by a stage.
  const near = (a: number, b: number) => expect(Math.abs(a - b)).toBeLessThanOrEqual(width / 10)
  for (const [from, to] of [
    ['intake', 'analysis'],
    ['analysis', 'decision'],
    ['decision', 'plan'],
    ['plan', 'change'],
    ['change', 'checks'],
    ['checks', 'evaluation'],
    ['evaluation', 'delivery'],
    ['delivery', 'tier'],
    ['tier', 'approval'],
    ['tier', 'fastlane'],
    ['approval', 'merged'],
    ['fastlane', 'merged'],
  ]) {
    // Each hand-off leaves its stage's right side and reaches the next stage's left side.
    const [edge, source, target] = await Promise.all([
      box(`path.flow-edge[data-from="${from}"][data-to="${to}"]`),
      node(from!),
      node(to!),
    ])
    expect(target.x).toBeGreaterThan(source.x + source.width)
    near(edge.x, source.x + source.width)
    near(edge.x + edge.width, target.x)
  }
  for (const [kind, from, to] of [
    ['repair', 'evaluation', 'change'],
    ['repair', 'evaluation', 'plan'],
    ['feedback', 'merged', 'analysis'],
  ]) {
    // A loop runs back from the later stage's middle to the earlier stage's middle.
    const [edge, source, target] = await Promise.all([
      box(`path.flow-edge[data-kind="${kind}"][data-from="${from}"][data-to="${to}"]`),
      node(from!),
      node(to!),
    ])
    near(edge.x, target.x + target.width / 2)
    near(edge.x + edge.width, source.x + source.width / 2)
  }

  await request.post('/__fixture/hold', { headers, data: { projectId: project.id } })
  let held = true
  try {
    const created = await request.post(`/api/projects/${project.id}/requests`, {
      headers,
      data: { title: '대시보드 요청', body: 'Fix the spelling error.' },
    })
    const item = await created.json()
    const row = page.getByLabel('단계별 진행 항목').getByRole('row').filter({ hasText: '대시보드 요청' })
    await expect(row).toContainText('요청 분석')
    await expect(row).toContainText('진행')
    await expect(canvas).toHaveAttribute('aria-label', /요청 분석 1건/)
    // The step's elapsed time is shown from when the work entered it, in the list and on its node, and runs on.
    const elapsed = row.getByRole('cell').nth(4)
    const seconds = async () => Number(/^(\d+)초$/.exec((await elapsed.textContent())!.trim())?.[1] ?? NaN)
    await expect(elapsed).toHaveText(/^\d+초$/)
    const listed = (
      (await (await request.get(`/api/projects/${project.id}/dashboard`, { headers })).json()) as {
        items: { requestId: string | null; since: number }[]
      }
    ).items.find((entry) => entry.requestId === item.id)!
    expect(Math.abs((await seconds()) - Math.floor((Date.now() - listed.since) / 1000))).toBeLessThanOrEqual(
      2
    )
    await expect.poll(seconds, { timeout: 10_000 }).toBeGreaterThanOrEqual(4)
    await expect(canvas.locator('g.flow-node[data-stage="analysis"]')).toContainText(/진행 · \d+초/)

    await request.post('/__fixture/release', { headers })
    held = false
    await expect(row).not.toContainText('요청 분석', { timeout: 15_000 })
    // The next step's elapsed time starts again from when the work entered that step.
    expect(await seconds()).toBeLessThan(4)
    const observed = Date.now()
    const analysis = (await state(page, project.id)).runs.find(
      (run) => run.requestId === item.id && run.kind === 'analysis'
    )!
    expect(analysis.status).toBe('completed')
    expect(observed - analysis.updatedAt).toBeLessThanOrEqual(5_000)
    await expect(
      page.getByLabel('최근 실행').getByRole('row').filter({ hasText: '대시보드 요청' }).first()
    ).toBeVisible()
    await expect(page.getByLabel('활동 기록')).toContainText('요청을 접수했습니다')
  } finally {
    if (held) await request.post('/__fixture/release', { headers })
  }
})
