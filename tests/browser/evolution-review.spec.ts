import { test, expect, type Page } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

// Every request here goes through analysis, decision, change and review, each admitted by the fixture's
// once-a-second control pass, which a loaded host slows; the test and its waits for the improvement request
// allow for that.
test.describe.configure({ timeout: 120_000 })

/** One delivered request and its workflow review, performed through the API. */
async function reviewedRequest(page: Page, projectId: string, title: string) {
  const created = await page.request.post(`/api/projects/${projectId}/requests`, {
    data: { title, body: 'Preserve the authorized order lookup criterion.' },
  })
  const item = await created.json()
  await expect
    .poll(async () => (await state(page, projectId)).decisions.filter((d) => d.requestId === item.id).length)
    .toBe(1)
  const decision = (await state(page, projectId)).decisions.find((d) => d.requestId === item.id)!
  expect(
    (
      await page.request.post(`/api/projects/${projectId}/decisions/${decision.id}/review`, {
        data: { revision: decision.revision, action: 'approve' },
      })
    ).ok()
  ).toBe(true)
  await expect
    .poll(
      async () =>
        (await state(page, projectId)).reviews.filter((r) => r.kind === 'workflow' && r.requestId === item.id)
          .length
    )
    .toBe(1)
  const target = (await state(page, projectId)).reviews.find(
    (r) => r.kind === 'workflow' && r.requestId === item.id
  )!
  // The person runs the review at the revision they see. A control pass may meanwhile have started it (a workflow
  // review with signals starts by itself) or revised it as its evidence grew; either refuses that run as a
  // conflict, so a review still pending is run again at its current revision.
  await expect
    .poll(async () => {
      const current = (await state(page, projectId)).reviews.find((r) => r.id === target.id)!
      if (current.status !== 'pending') return 'started'
      const response = await page.request.post(`/api/projects/${projectId}/reviews/${target.id}/run`, {
        data: { revision: current.revision },
      })
      return response.ok() ? 'started' : `refused ${response.status()}`
    })
    .toBe('started')
  await expect
    .poll(
      async () => (await state(page, projectId)).reviews.find((r) => r.id === target.id)?.assessment?.summary
    )
    .toBeTruthy()
  return (await state(page, projectId)).reviews.find((r) => r.id === target.id)!
}

/** The status of the project's improvement request once its verdict presented it as a pull request. */
async function presented(page: Page, projectId: string) {
  const current = await state(page, projectId)
  const run = current.runs.find((item) => Boolean(item.improvement))
  return run && current.pulls.some((pull) => pull.runId === run.id) ? run.status : null
}

test('groups the same execution cause of two requests into a pattern review and adopts its workflow only after a benchmark comparison', async ({
  page,
  request,
}) => {
  // Four requests, two pattern reviews and a comparison: longer than the other tests of the file.
  test.setTimeout(240_000)
  const project = await prepareProject(request, 'review-browser-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const first = await reviewedRequest(page, project.id, '리뷰할 주문 요청')
  // One request's execution-method finding is kept for a pattern review instead of becoming a candidate.
  expect(first.assessment!.proposals).toEqual([])
  expect(first.assessment!.impacts.workflow.reason).toContain('패턴 리뷰')
  await reviewedRequest(page, project.id, '두 번째 주문 요청')
  await page.getByRole('button', { name: /03 실행/ }).click()
  const patterns = page.getByRole('region', { name: '패턴 리뷰' })
  await patterns.getByRole('button', { name: '원인 집계 보기' }).click()
  await expect(patterns.getByRole('list', { name: '반복된 원인' })).toContainText(
    '지침 미준수 · 서로 다른 요청 2건'
  )
  await patterns.getByRole('button', { name: '패턴 리뷰 시작' }).click()
  // The period reviews each request's sessions one at a time and then runs the pattern review, each run admitted
  // and settled by a later control pass: like the later period's wait below, this one follows those passes.
  await expect
    .poll(
      async () =>
        (await state(page, project.id)).reviews.find((r) => r.kind === 'pattern')?.assessment?.proposals
          .length,
      { timeout: 60_000 }
    )
    .toBe(1)
  const pattern = (await state(page, project.id)).reviews.find((r) => r.kind === 'pattern')!
  await page
    .getByRole('region', { name: '세션과 워크플로우 리뷰' })
    .getByRole('button', { name: new RegExp(pattern.id.slice(0, 8)) })
    .click()
  const review = page.getByRole('region', { name: '리뷰 상세' })
  await expect(review.getByText('시나리오를 명시하지 않은 작업 책임', { exact: true })).toBeVisible()
  await expect(review.getByText('실패 원인: 지침 미준수').first()).toBeVisible()
  // A guidance-only candidate for an ignored instruction shows why it proposes no registered check.
  await expect(review.getByText('기계적 검사를 택하지 않은 이유', { exact: true })).toBeVisible()
  await expect(
    review.getByText('작업이 결과를 반환하기 전에 시나리오를 확인했는지는 등록 검사로 관찰할 수 없습니다.')
  ).toBeVisible()
  // Each profile candidate of the pattern shows its enforcement, and the guidance-only ones are counted.
  await expect(review.getByText('강제 방식', { exact: true })).toBeVisible()
  await expect(review.getByText('지침 문장', { exact: true })).toBeVisible()
  await expect(review).toContainText('지침 문장만으로 고칠 개선점 1개')
  // A pattern review's execution-method change goes through its improvement batch, never a bundle a person
  // saves from the review.
  await expect(review).toContainText('개선 실행 하나가 한 작업 공간에서 고친 PR로 진행합니다')
  await expect(review.getByRole('button', { name: '검토 묶음 저장' })).toHaveCount(0)
  // The ended pattern review starts the improvement request: planned and built like product work, evaluated by
  // the comparison of the definition it built, and presented as one PR once that passed.
  await expect.poll(async () => await presented(page, project.id), { timeout: 60_000 }).toBe('completed')
  const compared = await state(page, project.id)
  const batch = compared.runs.find((run) => Boolean(run.improvement))!
  expect(batch.improvement!.draftReason).toBeNull()
  expect(compared.pulls.find((pull) => pull.runId === batch.id)!.remote.draft).toBe(false)
  const benchmark = compared.benchmarks[0]!
  expect(benchmark.regressions).toEqual([])
  const before = compared.project.profileId
  const selectBundle = async () =>
    await page
      .getByRole('region', { name: '리뷰 반영 이력' })
      .getByRole('button', { name: new RegExp(batch.improvement!.evolutionId!.slice(0, 8)) })
      .click()
  await selectBundle()
  const bundleView = page.getByRole('region', { name: '변경 묶음 상세' })
  await bundleView.getByRole('button', { name: '내 권한의 대상 개정 확인' }).click()
  await expect(bundleView.getByText('해당 개정 확인됨', { exact: true })).toBeVisible()
  // Confirmation alone does not activate the batch: its pull request must merge first.
  await bundleView.getByRole('button', { name: '호환 개정 함께 채택' }).click()
  await expect(page.getByRole('alert')).toBeVisible()
  expect((await state(page, project.id)).project.profileId).toBe(before)
  expect(
    (
      await request.post('/__fixture/merge-batch', {
        headers: { authorization: 'Bearer test-admin-token' },
        data: { projectId: project.id },
      })
    ).ok()
  ).toBe(true)
  // The console shows the merge, and the baseline that followed it, before the bundle is selected again: the
  // adopted baseline moved the project past the revision the bundle was selected at, which the console offers to
  // review afresh. Selecting the bundle any earlier keeps that older project revision, which adoption refuses.
  await expect(page.getByRole('button', { name: /팩토리 개선 요청.*병합 완료/ })).toBeVisible({
    timeout: 15_000,
  })
  await expect(bundleView.getByRole('button', { name: '최신 묶음 개정 보기' })).toBeVisible({
    timeout: 15_000,
  })
  // The merge left exactly the compared MILO.md, so the batch offers no second comparison of it.
  await page.getByRole('button', { name: `코드 수정·검사 · ${batch.id.slice(0, 8)}` }).click()
  await expect(page.getByText('정의 비교: 회귀와 약화가 없습니다.', { exact: false })).toBeVisible()
  // The batch shows each point's enforcement as its build's changes show it, and counts the guidance-only ones.
  const batchView = page.getByRole('region', { name: '팩토리 개선 요청' })
  await expect(batchView.getByRole('listitem').first()).toContainText('강제 방식: 지침 문장')
  await expect(batchView).toContainText('지침 문장만으로 고친 개선점 1개')
  // The console offers only what the server accepts: no second comparison, and no end while the bundle waits.
  const actions = await page.request.get(`/api/projects/${project.id}/runs/${batch.id}/improvement/actions`)
  expect(await actions.json()).toEqual({ end: false, recompare: false, leaveOut: [] })
  await expect(page.getByRole('button', { name: '병합한 정의로 다시 비교' })).toHaveCount(0)
  await expect(page.getByRole('button', { name: '개선 요청 끝내기' })).toHaveCount(0)
  await selectBundle()
  const comparison = bundleView.getByRole('region', { name: '벤치마크 비교' })
  await expect(comparison).toContainText('회귀 0건')
  // Each case shows both profiles' result, rounds, active time and tokens side by side.
  const table = comparison.getByRole('table', { name: '사례별 비교' })
  for (const header of [
    '현재 결과',
    '현재 활성 시간',
    '현재 토큰',
    '후보 결과',
    '후보 활성 시간',
    '후보 토큰',
  ])
    await expect(table.getByRole('columnheader', { name: header, exact: true })).toBeVisible()
  await expect(table.getByRole('row')).toHaveCount(benchmark.results.length + 1)
  const cells = table.getByRole('row').nth(1).getByRole('cell')
  await expect(cells).toHaveCount(9)
  await expect(cells.nth(3)).toHaveText(/분$/)
  await expect(cells.nth(7)).toHaveText(/분$/)
  if (benchmark.effect === 'unconfirmed')
    await comparison.getByRole('checkbox', { name: '효과 미확인 표시를 확인했습니다' }).check()
  await bundleView.getByRole('button', { name: '호환 개정 함께 채택' }).click()
  await expect(bundleView.getByText('개정 채택됨 · 후속 코드 반영 미확인', { exact: true })).toBeVisible()
  const current = await state(page, project.id)
  expect(current.project.profileId).toBe(benchmark.candidate.profileId)
  // After activation the batch's cause recurs in one more request: the next period counts it for its point,
  // and one request is no reason to propose a rollback.
  await reviewedRequest(page, project.id, '세 번째 주문 요청')
  await patterns.getByRole('button', { name: '패턴 리뷰 시작' }).click()
  await expect
    .poll(
      async () => {
        const { periods } = (await (
          await page.request.get(`/api/projects/${project.id}/pattern-periods`)
        ).json()) as { periods: { outcome: string; recurrences?: unknown[] }[] }
        return periods[0]?.outcome !== 'evaluating' && (periods[0]?.recurrences?.length ?? 0) > 0
      },
      { timeout: 60_000 }
    )
    .toBe(true)
  await patterns.getByRole('button', { name: '주기 기록 보기' }).click()
  const points = patterns.getByRole('list', { name: '개선점별 재발' }).first()
  await expect(points.getByRole('listitem')).toHaveCount(batch.improvement!.points.length)
  await expect(points).toContainText('지침 미준수 · 활성화 뒤 같은 원인이 다시 나온 요청 1건')
  await expect(patterns).not.toContainText('되돌리기를 제안합니다')
  // A second request after activation finds the cause the batch fixed only by guidance: the next pattern review
  // may not answer it with guidance again. The fixture's model says the rule cannot be checked mechanically, so
  // its proposal waits for the administrator instead of becoming a batch point.
  await reviewedRequest(page, project.id, '네 번째 주문 요청')
  await patterns.getByRole('button', { name: '패턴 리뷰 시작' }).click()
  await expect
    .poll(
      async () =>
        (await state(page, project.id)).reviews.filter(
          (r) => r.kind === 'pattern' && r.id !== pattern.id && r.assessment
        ).length,
      { timeout: 60_000 }
    )
    .toBe(1)
  const escalated = (await state(page, project.id)).reviews.find(
    (r) => r.kind === 'pattern' && r.id !== pattern.id
  )!
  expect(escalated.evidence.pattern?.checkRequiredCauses).toEqual(['instruction_ignored'])
  const queue = patterns.getByRole('list', { name: '관리자 확인 대기' })
  await expect(queue).toContainText(escalated.assessment!.proposals[0]!.id)
  await expect(queue).toContainText(escalated.assessment!.proposals[0]!.noCheckReason!)
  // No batch carries a guidance point for the cause: the only batch is still the first one.
  expect((await state(page, project.id)).runs.filter((run) => Boolean(run.improvement))).toHaveLength(1)
})

test('offers comparing a merged batch again as the server decides it, before Milo observes the changed definition', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'late-definition-' + randomUUID().slice(0, 8))
  const admin = { authorization: 'Bearer test-admin-token' }
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await reviewedRequest(page, project.id, '늦은 관찰 첫 요청')
  await reviewedRequest(page, project.id, '늦은 관찰 두 번째 요청')
  expect((await page.request.post(`/api/projects/${project.id}/patterns`, { data: {} })).ok()).toBe(true)
  await expect.poll(async () => await presented(page, project.id), { timeout: 60_000 }).toBe('completed')
  expect((await state(page, project.id)).benchmarks[0]?.status).toBe('completed')
  const batch = (await state(page, project.id)).runs.find((run) => Boolean(run.improvement))!
  // The administrator merges exactly the compared MILO.md, and Milo observes it.
  expect(
    (await request.post('/__fixture/merge-batch', { headers: admin, data: { projectId: project.id } })).ok()
  ).toBe(true)
  const compared = (await state(page, project.id)).benchmarks.find(
    (item) => item.id === batch.improvement!.benchmarkId
  )!
  const candidate = (await state(page, project.id)).profiles.find(
    (item) => item.id === compared.candidate.profileId
  )!
  const observed = () =>
    state(page, project.id).then((current) =>
      current.factoryDefinitions.find(
        (record) => record.goal === 'product' && record.projectId === project.id
      )
    )
  expect((await observed())?.digest).toBe(candidate.source?.digest)
  // A person then changes MILO.md on the default branch, and Milo has not observed it yet: its record
  // still shows the compared definition, yet the server takes the comparison, so the console offers it.
  const changed = '---\nhooks:\n  before_run: npm install\n---\nRun the registered checks before returning.\n'
  expect(
    (
      await request.post('/__fixture/definition', {
        headers: admin,
        data: { projectId: project.id, content: changed, late: true },
      })
    ).ok()
  ).toBe(true)
  expect((await observed())?.digest).toBe(candidate.source?.digest)
  await page.getByRole('button', { name: /03 실행/ }).click()
  await expect(page.getByRole('button', { name: /팩토리 개선 요청.*병합 완료/ })).toBeVisible({
    timeout: 15_000,
  })
  await page.getByRole('button', { name: `코드 수정·검사 · ${batch.id.slice(0, 8)}` }).click()
  const again = page.getByRole('button', { name: '병합한 정의로 다시 비교' })
  await expect(again).toBeVisible()
  await again.click()
  await expect(page.getByText('병합한 정의로 다시 비교합니다.')).toBeVisible()
  await expect
    .poll(async () => (await state(page, project.id)).benchmarks.length, { timeout: 15_000 })
    .toBe(2)
  // The definition it compared now is the merged one, so the console offers no second comparison of it.
  await expect(again).toHaveCount(0)
})

test('shows every case of a comparison whose allowance ran out as unknown and refuses the batch', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'exhausted-browser-' + randomUUID().slice(0, 8))
  const admin = { authorization: 'Bearer test-admin-token' }
  // The project's comparison starts with its allowance already spent.
  expect(
    (
      await request.post('/__fixture/exhaust-comparisons', {
        headers: admin,
        data: { projectId: project.id },
      })
    ).ok()
  ).toBe(true)
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await reviewedRequest(page, project.id, '한도 소진 첫 요청')
  await reviewedRequest(page, project.id, '한도 소진 두 번째 요청')
  expect((await page.request.post(`/api/projects/${project.id}/patterns`, { data: {} })).ok()).toBe(true)
  // The comparison that is the request's evaluation ends incomplete, so building again cannot pass it: the
  // request ends, and its one pull request stays a draft that says why.
  await expect
    .poll(async () => await presented(page, project.id), { timeout: 60_000 })
    .toMatch(/^(completed|failed)$/)
  const compared = await state(page, project.id)
  const batch = compared.runs.find((run) => Boolean(run.improvement))!
  const benchmark = compared.benchmarks[0]!
  expect(benchmark.status).toBe('incomplete')
  expect(benchmark.results.every((row) => row.current === null && row.candidate === null)).toBe(true)
  expect(batch.improvement!.draftReason).toContain('비교 한도가 소진되어')
  expect(batch.improvement!.evaluations).toHaveLength(1)
  expect(compared.pulls.find((pull) => pull.runId === batch.id)!.remote.draft).toBe(true)
  expect(
    (await request.post('/__fixture/merge-batch', { headers: admin, data: { projectId: project.id } })).ok()
  ).toBe(true)
  await page.getByRole('button', { name: /03 실행/ }).click()
  await expect(page.getByRole('button', { name: /팩토리 개선 요청.*병합 완료/ })).toBeVisible({
    timeout: 15_000,
  })
  await page
    .getByRole('region', { name: '리뷰 반영 이력' })
    .getByRole('button', { name: new RegExp(batch.improvement!.evolutionId!.slice(0, 8)) })
    .click()
  const bundleView = page.getByRole('region', { name: '변경 묶음 상세' })
  const comparison = bundleView.getByRole('region', { name: '벤치마크 비교' })
  await expect(comparison).toContainText('비교 한도가 소진되어 남은 사례는 미확인입니다.')
  // Every case of the ended comparison shows both profiles' result as unknown, not as waiting.
  const table = comparison.getByRole('table', { name: '사례별 비교' })
  await expect(table.getByRole('row')).toHaveCount(benchmark.results.length + 1)
  for (let index = 1; index <= benchmark.results.length; index++) {
    const cells = table.getByRole('row').nth(index).getByRole('cell')
    await expect(cells).toHaveCount(3)
    await expect(cells.nth(1)).toHaveText('미확인')
    await expect(cells.nth(2)).toHaveText('미확인')
  }
  const before = (await state(page, project.id)).project.profileId
  await bundleView.getByRole('button', { name: '내 권한의 대상 개정 확인' }).click()
  await expect(bundleView.getByText('해당 개정 확인됨', { exact: true })).toBeVisible()
  if (benchmark.effect === 'unconfirmed')
    await comparison.getByRole('checkbox', { name: '효과 미확인 표시를 확인했습니다' }).check()
  await bundleView.getByRole('button', { name: '호환 개정 함께 채택' }).click()
  await expect(page.getByRole('alert')).toBeVisible()
  expect((await state(page, project.id)).project.profileId).toBe(before)
})
