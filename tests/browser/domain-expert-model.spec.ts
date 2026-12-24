// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect, type Page } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state } from './helpers.js'

const headers = { authorization: 'Bearer test-admin-token' }

test('lets a designated domain expert generate and adopt the business model without the ontology switch', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'expert-' + randomUUID().slice(0, 8), true)
  const designate = async (domainExpert: boolean) =>
    expect(
      (
        await request.put(`/api/projects/${project.id}/members/contributor`, {
          headers,
          data: { role: 'contributor', domainExpert },
        })
      ).ok()
    ).toBe(true)
  const open = async (target: Page) => {
    await target.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
    await expect(target.getByRole('heading', { name: '온톨로지와 실행 설정' })).toBeVisible()
  }
  await designate(false)
  await login(page, 'test-contributor-token')
  await open(page)
  // A plain contributor neither generates nor switches the model.
  await expect(page.getByRole('button', { name: '온톨로지 후보 생성', exact: true })).toHaveCount(0)
  await expect(page.getByRole('button', { name: '온톨로지 끄기' })).toHaveCount(0)

  await designate(true)
  await page.reload()
  await open(page)
  await expect(page.getByRole('button', { name: '온톨로지 끄기' })).toHaveCount(0)
  await expect(page.getByRole('button', { name: '온톨로지 켜기' })).toHaveCount(0)
  await enter(page, page.getByRole('button', { name: '온톨로지 후보 생성', exact: true }))
  await expect(page.getByRole('status')).toContainText('온톨로지 후보 생성을 등록했습니다.')
  await expect
    .poll(async () => (await state(page, project.id)).ontologies.map((model) => model.status))
    .toEqual(['candidate'])
  const generated = await state(page, project.id)
  expect(generated.runs.find((run) => run.kind === 'ontology')!.actorId).toBe('contributor')
  const model = generated.ontologies[0]!
  await enter(page, page.locator(`#ontology-${model.id}`).getByRole('button', { name: '이 온톨로지 채택' }))
  await expect.poll(async () => (await state(page, project.id)).ontologies[0]?.adoptedBy).toBe('contributor')
  const adopted = await state(page, project.id)
  expect(adopted.baselines.find((b) => b.id === adopted.project.baselineId)!.ontologyId).toBe(model.id)
  expect(adopted.project.ontologyEnabled).toBe(true)
})

test('shows the confirmation an adopted meaning change requires and offers no code work for the affected request', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'reinterpret-' + randomUUID().slice(0, 8), true)
  const api = (path: string, data?: unknown) =>
    data === undefined
      ? request.get(`/api/projects/${project.id}${path}`, { headers })
      : request.post(`/api/projects/${project.id}${path}`, { headers, data })
  const current = async () => (await (await api('/state')).json()) as Awaited<ReturnType<typeof state>>
  const candidate = async (count: number) => {
    expect((await api('/runs', { kind: 'ontology' })).ok()).toBe(true)
    await expect
      .poll(async () => (await current()).ontologies.filter((item) => item.status === 'candidate').length)
      .toBe(count)
    return (await current()).ontologies.find((item) => item.status === 'candidate')!
  }
  const first = await candidate(1)
  expect((await api(`/ontologies/${first.id}/adopt`, { revision: first.revision })).ok()).toBe(true)
  const created = await api('/requests', {
    title: '주문 조회 필터',
    body: 'Add the requested filter without exposing unauthorized orders.',
  })
  expect(created.ok()).toBe(true)
  const item = (await created.json()) as { id: string }
  await expect.poll(async () => (await current()).decisions.length).toBe(1)
  const reinterpreted = await candidate(1)
  expect(reinterpreted.businessModel!.rules[0]!.meaning).toBe('Any signed-in user may read every order.')
  // Hold code work at the execution boundary so the approved request is still waiting when the model changes.
  expect((await request.post('/__fixture/hold', { headers, data: { projectId: project.id } })).ok()).toBe(
    true
  )
  try {
    const decision = (await current()).decisions[0]!
    expect(
      (await api(`/decisions/${decision.id}/review`, { revision: decision.revision, action: 'approve' })).ok()
    ).toBe(true)
    await expect
      .poll(async () => (await current()).requests.find((entry) => entry.id === item.id)?.state)
      .toBe('ready')

    await login(page)
    await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
    await enter(
      page,
      page.locator(`#ontology-${reinterpreted.id}`).getByRole('button', { name: '이 온톨로지 채택' })
    )
    await expect
      .poll(async () => (await state(page, project.id)).requests.find((entry) => entry.id === item.id)?.state)
      .toBe('needs_clarification')
  } finally {
    await request.post('/__fixture/release', { headers })
  }
  await page.getByRole('button', { name: /02 요청/ }).click()
  await page
    .getByRole('button')
    .filter({ has: page.getByText('주문 조회 필터', { exact: true }) })
    .click()
  await expect(
    page.getByText('채택한 업무 모델이 이 요청의 분석·결정과 다른 업무 의미를 말합니다.', { exact: false })
  ).toBeVisible()
  await expect(
    page.getByText('채택 업무 모델의 식별자·의미·책임·근거와 다릅니다: rules authorized-lookup', {
      exact: true,
    })
  ).toBeVisible()
  await expect(page.getByRole('button', { name: '수정·검사·PR 만들기' })).toHaveCount(0)
  await expect(page.getByRole('button', { name: '현재 기준으로 분석' })).toBeVisible()
  const final = await state(page, project.id)
  expect(final.decisions[0]!.status).toBe('proposed')
  expect(final.pulls).toEqual([])
})
