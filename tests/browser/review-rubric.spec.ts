// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import type { Policy } from '@milo/core'
import { enter, login, prepareProject, state, tabTo } from './helpers.js'

test('validates, activates and archives a rubric with the keyboard and reads its conditions and results', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'rubric-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  // The examples' files map to one business boundary of an adopted model.
  const adopted = await request.post('/__fixture/adopt-guide-model', {
    headers,
    data: { projectId: project.id },
  })
  expect(adopted.ok(), await adopted.text()).toBe(true)
  const ids: Record<string, string> = {}
  for (const example of [
    { remoteId: '101', tier: 'low', purpose: 'training', explanation: 'Correct explanatory wording' },
    { remoteId: '104', tier: 'low', purpose: 'validation', explanation: 'Another wording fix' },
    { remoteId: '102', tier: 'medium', purpose: 'validation', explanation: 'An independent correction' },
    { remoteId: '103', tier: 'high', purpose: 'validation', explanation: 'Permissions must not change' },
  ]) {
    const response = await request.post(`/api/projects/${project.id}/examples`, { headers, data: example })
    expect(response.ok()).toBe(true)
    ids[example.remoteId] = (await response.json()).id
  }
  const drafted = (await (
    await request.post(`/api/projects/${project.id}/policies`, {
      headers,
      data: { name: '문구 정정 기준', trainingIds: [ids['101']] },
    })
  ).json()) as Policy
  // A revision that names a core boundary and rule and adds an escalation the examples do not touch.
  const revised = await request.post(`/api/projects/${project.id}/policies`, {
    headers,
    data: {
      name: '문구 정정 기준 개정',
      trainingIds: [ids['101']],
      parentId: drafted.id,
      rubric: {
        ...drafted.rubric,
        business: { coreContexts: ['payments'], coreRules: ['refund-window'] },
        extraHigh: [{ name: 'billing', paths: ['src/billing/**'] }],
      },
    },
  })
  expect(revised.ok()).toBe(true)
  const policyId = ((await revised.json()) as Policy).id

  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await enter(page, page.getByRole('button', { name: '04 자동화 정책' }))
  await enter(page, page.getByRole('button', { name: /문구 정정 기준 개정/ }))
  // The core business scope and the added escalation are on the activation screen.
  const conditions = page.locator('dl.facts')
  await expect(conditions).toContainText('핵심 업무 경계·규칙')
  await expect(conditions).toContainText('payments, refund-window')
  await expect(conditions).toContainText('추가 상향 범주')
  await expect(conditions).toContainText('billing')
  // Each perspective's low and medium conditions with their basis: complexity from this revision, the
  // other three from the fixed rules no rubric changes.
  const perspectives = page.getByRole('list', { name: '관점별 low·medium 조건' })
  await expect(perspectives.getByRole('listitem')).toHaveCount(4)
  const perspective = (name: string) => perspectives.getByRole('listitem').filter({ hasText: name })
  await expect(perspective('복잡도')).toContainText('low: 최대 2행 · 1개 파일 · 업무 경계 1개')
  await expect(perspective('복잡도')).toContainText('medium: 최대 2행 · 1개 파일 · 업무 경계 1개')
  await expect(perspective('복잡도')).toContainText('근거: 이 기준 개정')
  for (const name of ['업무 중요도', '기존 코드와의 차이', '검증 근거']) {
    await expect(perspective(name)).toContainText('low:')
    await expect(perspective(name)).toContainText('medium:')
    await expect(perspective(name)).toContainText('근거: 리뷰 등급 판정의 고정 규칙')
  }
  await expect(perspective('기존 코드와의 차이')).toContainText('바로 머지 범주')
  await expect(perspective('검증 근거')).toContainText('시나리오')
  // The fast lane states the impact it allows.
  await expect(page.getByText(/허용 영향 documentation/)).toBeVisible()
  const activate = page.getByRole('button', { name: '이 개정 활성화' })
  await expect(activate).toBeDisabled()
  const cases = page.getByRole('group', { name: /도출과 분리된 검증 사례/ })
  for (const number of ['104', '102', '103']) {
    const box = cases.getByRole('checkbox', { name: new RegExp('#' + number) })
    await tabTo(page, box)
    await page.keyboard.press('Space')
    await expect(box).toBeChecked()
  }
  await enter(page, page.getByRole('button', { name: '별도 사례 검증', exact: true }))
  // Each result is told apart by its text.
  const results = page.getByRole('table')
  await expect(results.getByRole('row', { name: /#104/ })).toContainText('일치')
  await expect(results.getByRole('row', { name: /#102/ })).toContainText('과대 등급')
  await expect(results.getByRole('row', { name: /#103/ })).toContainText('일치')
  await expect(page.getByText(/과대 등급 1\/3/)).toBeVisible()
  await enter(page, activate)
  await expect
    .poll(async () => (await state(page, project.id)).policies.find((item) => item.id === policyId)?.status)
    .toBe('active')
  await expect(page.getByText(/검토 중인 개정 \d+ · 활성/)).toBeVisible()
  // The administrator archives it with the keyboard; it is not offered for activation again.
  await enter(page, page.getByRole('button', { name: '기준 보관' }))
  await expect
    .poll(async () => (await state(page, project.id)).policies.find((item) => item.id === policyId)?.status)
    .toBe('archived')
  await expect(page.getByText(/검토 중인 개정 \d+ · 보관/)).toBeVisible()
  await expect(page.getByRole('button', { name: '이 개정 활성화' })).toHaveCount(0)
  await expect(page.getByRole('button', { name: '기준 보관' })).toHaveCount(0)
})

test('tells unknown and under-tier validation results apart and keeps activation off with the reasons the API gives', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'rubric-under-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  const adopted = await request.post('/__fixture/adopt-guide-model', {
    headers,
    data: { projectId: project.id },
  })
  expect(adopted.ok(), await adopted.text()).toBe(true)
  const ids: Record<string, string> = {}
  for (const example of [
    { remoteId: '101', tier: 'low', purpose: 'training', explanation: 'Correct explanatory wording' },
    { remoteId: '104', tier: 'low', purpose: 'validation', explanation: 'Another wording fix' },
    { remoteId: '102', tier: 'medium', purpose: 'validation', explanation: 'An independent correction' },
    { remoteId: '103', tier: 'high', purpose: 'validation', explanation: 'Permissions must not change' },
    // The same small wording change, which a person still wants one reviewer to read.
    { remoteId: '105', tier: 'medium', purpose: 'validation', explanation: 'Customer-facing wording' },
    // The review of this case fails.
    { remoteId: '106', tier: 'low', purpose: 'validation', explanation: 'A third wording fix' },
  ]) {
    const response = await request.post(`/api/projects/${project.id}/examples`, { headers, data: example })
    expect(response.ok()).toBe(true)
    ids[example.remoteId] = (await response.json()).id
  }
  const drafted = await request.post(`/api/projects/${project.id}/policies`, {
    headers,
    data: { name: '미확인 검증 기준', trainingIds: [ids['101']] },
  })
  expect(drafted.ok()).toBe(true)
  const policyId = ((await drafted.json()) as Policy).id

  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await enter(page, page.getByRole('button', { name: '04 자동화 정책' }))
  await enter(page, page.getByRole('button', { name: /미확인 검증 기준/ }))
  const activate = page.getByRole('button', { name: '이 개정 활성화' })
  const reasons = page.getByRole('list', { name: '활성화하지 못하는 이유' })
  // Before any validation the API's reasons are shown and activation is off.
  await expect(reasons).toContainText('등급 검증 결과가 없습니다.')
  await expect(activate).toBeDisabled()
  const select = async (numbers: string[]) => {
    const cases = page.getByRole('group', { name: /도출과 분리된 검증 사례/ })
    for (const number of numbers) {
      const box = cases.getByRole('checkbox', { name: new RegExp('#' + number) })
      await tabTo(page, box)
      await page.keyboard.press('Space')
      await expect(box).toBeChecked()
    }
    await enter(page, page.getByRole('button', { name: '별도 사례 검증', exact: true }))
  }
  // A validation whose review of #106 fails leaves an unknown outcome.
  await select(['104', '102', '103', '106'])
  const results = page.getByRole('table')
  await expect(results.getByRole('row', { name: /#106/ })).toContainText('미확인')
  await expect(results).not.toContainText('확인 불가')
  await expect(page.getByText(/검증에 모두 포함합니다: #104, #102, #103, #106/)).toBeVisible()
  await expect(reasons).toContainText('미확인 사례가 있습니다.')
  await expect(activate).toBeDisabled()
  // Validated again with every earlier case and #105, which the drafted fast lane judges low.
  await select(['104', '102', '103', '106', '105'])
  await expect(results.getByRole('row', { name: /#104/ })).toContainText('일치')
  await expect(results.getByRole('row', { name: /#102/ })).toContainText('과대 등급')
  await expect(results.getByRole('row', { name: /#106/ })).toContainText('미확인')
  await expect(results.getByRole('row', { name: /#105/ })).toContainText('과소 등급')
  await expect(page.getByText(/과소 등급 사례 #105는 이후 모든 개정의 검증에 포함됩니다/)).toBeVisible()
  await expect(reasons).toContainText('과소 등급이 기록된 개정은 활성화하지 않습니다.')
  await expect(reasons).toContainText('과소 등급 사례가 있습니다.')
  await expect(reasons).toContainText('미확인 사례가 있습니다.')
  await expect(activate).toBeDisabled()
  // The revision is not validated again.
  await expect(page.getByRole('button', { name: '별도 사례 검증', exact: true })).toHaveCount(0)
  const stored = (await state(page, project.id)).policies.find((item) => item.id === policyId)!
  expect(stored).toMatchObject({ status: 'draft', underTier: true, underCases: [ids['105']] })
})
