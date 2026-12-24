// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect, type Page } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

/** Submits and approves a request in the project, then opens its delivered PR's detail. */
async function deliver(page: Page, projectId: string, title: string) {
  await login(page)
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
}
/** Checks the PR's review tier from its detail until the recorded judgment answers `until`. */
async function checkTier<T>(page: Page, projectId: string, until: T, read: (judgment: Judgment) => T) {
  await expect
    .poll(async () => {
      await page.getByRole('button', { name: '리뷰 등급 확인' }).click()
      const judgment = (await state(page, projectId)).pulls[0]?.tierJudgment
      return judgment ? read(judgment) : null
    })
    .toBe(until)
  return (await state(page, projectId)).pulls[0]!.tierJudgment!
}
type Judgment = NonNullable<Awaited<ReturnType<typeof state>>['pulls'][number]['tierJudgment']>

test('shows the suspected defects with the tier basis in the PR detail', async ({ page, request }) => {
  // The fixture's review suspects one defect in projects named `defect-*`.
  const project = await prepareProject(request, 'defect-' + randomUUID().slice(0, 8))
  await deliver(page, project.id, '결함 의심을 보일 변경')
  const judgment = await checkTier(page, project.id, 1, (judged) => judged.defects.length)
  expect(judgment.tier).not.toBe('low')
  await expect(page.getByRole('list', { name: '관점별 판정' })).toBeVisible()
  const defects = page.getByRole('list', { name: '결함 의심' })
  await expect(defects).toContainText('안내서가 조회 결과에 더 이상 없는 주문 필드를 설명합니다.')
  await expect(defects).toContainText('docs/guide.md')
})

test('shows a confirmed pre-existing defect apart without raising the tier', async ({ page, request }) => {
  // The fixture's review reports one pre-existing defect the base holds in projects named `preexisting-*`.
  const project = await prepareProject(request, 'preexisting-' + randomUUID().slice(0, 8))
  await deliver(page, project.id, '기존 결함을 보일 변경')
  const judgment = await checkTier(page, project.id, 1, (judged) => judged.preExistingDefects?.length ?? 0)
  expect(judgment.defects).toHaveLength(0)
  expect(judgment.reasons.join(' ')).toContain('기존 결함 1건은 등급을 바꾸지 않습니다')
  const shown = page.getByRole('list', { name: '기존 결함' })
  await expect(shown).toContainText('주문 조회 화면의 검색 입력에 이름표가 없습니다.')
  await expect(shown).toContainText('DESIGN.md')
  await expect(page.getByRole('list', { name: '결함 의심' })).toHaveCount(0)
  await expect
    .poll(
      async () =>
        (await state(page, project.id)).requests.filter((item) => item.origin === 'discovery').length
    )
    .toBe(1)
})

test('shows a weakening change in the PR detail as high and needing a manual merge', async ({
  page,
  request,
}) => {
  // The fixture's review finds a weakened test in projects named `weaken-*`.
  const project = await prepareProject(request, 'weaken-' + randomUUID().slice(0, 8))
  await deliver(page, project.id, '테스트를 약화할 변경')
  const judgment = await checkTier(page, project.id, true, (judged) => judged.weakening.weakens)
  expect(judgment).toMatchObject({ tier: 'high', requiredApprovals: 2 })
  await expect(page.getByText('high · 필요 사람 승인 2명', { exact: true })).toBeVisible()
  await expect(
    page
      .getByText('약화 변경입니다. Milo는 병합하지 않으며 사람이 직접 병합해야 합니다.', { exact: true })
      .first()
  ).toBeVisible()
  await expect(page.getByRole('list', { name: '관점별 판정' })).toBeVisible()
})

test('shows a PR whose re-review the used allowance stopped as high with the reason', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'allowance-' + randomUUID().slice(0, 8))
  await deliver(page, project.id, '한도를 다 쓸 변경')
  await checkTier(page, project.id, 'judged', (judged) => judged.status)
  // A person commits after the request used its whole allowance, so the new head cannot be reviewed.
  const used = await request.post('/__fixture/allowance-used', {
    headers: { authorization: 'Bearer test-admin-token' },
    data: { projectId: project.id },
  })
  expect(used.ok()).toBe(true)
  const judgment = await checkTier(page, project.id, 'stopped', (judged) => judged.status)
  expect(judgment).toMatchObject({
    tier: 'high',
    requiredApprovals: 2,
    reasons: ['요청의 누적 한도가 소진되었습니다.', '수동 처리가 필요합니다.'],
  })
  await expect(page.getByText('high · 필요 사람 승인 2명', { exact: true })).toBeVisible()
  await expect(page.getByText('요청의 누적 한도가 소진되었습니다.', { exact: true }).first()).toBeVisible()
  await expect(page.getByText('수동 처리가 필요합니다.', { exact: true }).first()).toBeVisible()
})
