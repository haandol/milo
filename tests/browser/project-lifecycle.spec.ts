// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

test('adopts ontology, versions profiles, and preserves evidence through reconnect and disconnect', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'lifecycle-' + randomUUID().slice(0, 8), true)
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const original = await state(page, project.id)
  await page.getByRole('button', { name: '온톨로지 후보 생성' }).click()
  await expect.poll(async () => (await state(page, project.id)).ontologies[0]?.status).toBe('candidate')
  await page.getByText('개념·중요도·근거', { exact: true }).click()
  await expect(page.getByText('An authorized order lookup', { exact: true })).toBeVisible()
  await page.getByRole('button', { name: '이 온톨로지 채택' }).click()
  await expect.poll(async () => (await state(page, project.id)).ontologies[0]?.status).toBe('adopted')
  const adopted = await state(page, project.id)
  expect(adopted.baselines[0]!.ontologyId).toBe(adopted.ontologies[0]!.id)

  await page.getByText('프로파일 새 개정', { exact: true }).click()
  await page.getByRole('textbox', { name: '프로파일 이름' }).fill('검토한 짧은 작업')
  await page.getByRole('spinbutton', { name: '활성 실행 한도 (분)' }).fill('5')
  await page.getByRole('spinbutton', { name: '수정·검사 최대 횟수' }).fill('2')
  await page.getByRole('textbox', { name: '개발 검사 명령', exact: true }).fill('node --test')
  await page.getByRole('textbox', { name: '필수 외부 CI 검사 이름', exact: true }).fill('test')
  await page.getByRole('button', { name: '프로파일 후보 저장' }).click()
  await expect.poll(async () => (await state(page, project.id)).profiles.length).toBe(2)
  expect((await state(page, project.id)).project.profileId).toBe(original.project.profileId)
  await page.getByRole('button', { name: '이 버전 적용' }).click()
  await expect
    .poll(async () => (await state(page, project.id)).project.profileId)
    .not.toBe(original.project.profileId)
  const current = await state(page, project.id)
  expect(current.profiles.find((profile) => profile.id === current.project.profileId)?.limits).toEqual({
    activeMs: 300_000,
    rounds: 2,
  })
  expect(current.runs.find((run) => run.id === original.runs[0]!.id)?.profile).toEqual(
    original.runs[0]!.profile
  )

  await page.getByRole('button', { name: '프로젝트 일시정지' }).click()
  await expect.poll(async () => (await state(page, project.id)).project.status).toBe('paused')
  await expect(page.getByRole('button', { name: '기준선 준비 시작' })).toBeDisabled()
  expect(
    (await page.request.post(`/api/projects/${project.id}/runs`, { data: { kind: 'baseline' } })).status()
  ).toBe(409)
  await page.getByRole('button', { name: '프로젝트 재개' }).click()
  await expect.poll(async () => (await state(page, project.id)).project.status).toBe('active')
  // The connection form keeps the project revision the console shows when editing begins, so the console must
  // show the resumed project first; an edit begun on the paused revision is refused as changed since.
  await expect(page.getByRole('button', { name: '프로젝트 일시정지' })).toBeVisible()

  await page.getByText('연결 갱신 또는 해제', { exact: true }).click()
  await page.getByRole('textbox', { name: '교체할 접근 토큰 (선택)' }).fill('replacement-fixture-secret')
  await page.getByRole('button', { name: '능력 확인 후 연결 갱신' }).click()
  await expect(page.getByRole('textbox', { name: '교체할 접근 토큰 (선택)' })).toBeEmpty()
  await expect.poll(async () => (await state(page, project.id)).baselines[0]?.status).toBe('stale')
  expect(JSON.stringify(await state(page, project.id))).not.toContain('replacement-fixture-secret')
  await page.getByRole('button', { name: '연결 해제', exact: true }).click()
  await expect.poll(async () => (await state(page, project.id)).project.status).toBe('disconnected')
  const final = await state(page, project.id)
  expect(final.baselines[0]!.id).toBe(original.baselines[0]!.id)
  expect(final.ontologies[0]!.id).toBe(adopted.ontologies[0]!.id)
  expect(
    (await page.request.post(`/api/projects/${project.id}/runs`, { data: { kind: 'baseline' } })).status()
  ).toBe(409)
})
