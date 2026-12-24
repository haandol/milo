import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject, state } from './helpers.js'

const DEFINITION = `---
name: 저장소 정의 후보
tracker:
  kind: linear
  project_slug: orders
  writeBack: false
  active_states: [Todo]
  required_labels: [agent]
hooks:
  before_run: git status
---
Work on {{ issue.identifier }}
`

test("shows a definition's reasons, ignored keys and adopted settings, and keeps them across an administrator revision", async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'definition-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  const define = async (content: string) => {
    const response = await request.post('/__fixture/definition', {
      headers,
      data: { projectId: project.id, content },
    })
    expect(response.ok()).toBe(true)
    return (await response.json()) as { commit: string; status: string }
  }
  const broken = await define('---\nagent:\n  max_turns: 0\n---\n')
  expect(broken.status).toBe('invalid')
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const record = page.locator('.record').filter({ hasText: '저장소 팩토리 정의' })
  await expect(record).toContainText('정의를 검증하지 못해 후보를 만들지 않았습니다.')
  await expect(record).toContainText('agent.max_turns')
  const invalid = (await state(page, project.id)).factoryDefinitions.find((item) => item.goal === 'product')!
  expect(invalid.commit).toBe(broken.commit)
  await expect(record).toContainText(`커밋 ${broken.commit.slice(0, 7)}`)
  await expect(record).toContainText(`내용 ${invalid.digest!.slice(0, 12)}`)

  // A valid definition: the keys Milo does not take are listed, and its candidate shows what activation applies.
  expect((await define(DEFINITION)).status).toBe('proposed')
  await expect(record).toContainText('Milo가 받지 않아 무시한 키: tracker.kind, tracker.project_slug')
  const before = await state(page, project.id)
  const candidate = before.profiles.find((profile) => profile.name === '저장소 정의 후보')!
  expect(before.project.profileId).not.toBe(candidate.id)
  const card = page
    .locator('article.record')
    .filter({ has: page.getByText('저장소 정의 후보', { exact: true }) })
  await card.getByText('저장소 정의 설정 (선정·쓰기 반영·훅)', { exact: true }).click()
  await expect(card).toContainText('작업 프롬프트 템플릿')
  await expect(card).toContainText('선정 상태: Todo')
  await expect(card).toContainText('필수 라벨: agent')
  await expect(card).toContainText('꺼짐 · 상태 매핑')
  await expect(card.getByText('git status', { exact: true })).toBeVisible()
  await expect(card.getByText('현재와 다름').first()).toBeVisible()
  await card.getByRole('button', { name: '이 버전 적용' }).click()
  await expect.poll(async () => (await state(page, project.id)).project.profileId).toBe(candidate.id)

  // An administrator's revision carries the adopted settings it does not edit; its own text stays plain.
  await page.getByText('프로파일 새 개정', { exact: true }).click()
  await page.getByRole('textbox', { name: '프로파일 이름' }).fill('관리자 개정')
  await page.getByRole('textbox', { name: '개발 검사 명령', exact: true }).fill('node --test')
  await page.getByRole('textbox', { name: '필수 외부 CI 검사 이름', exact: true }).fill('test')
  await page.getByRole('textbox', { name: '추가 실행 지침' }).fill('Keep {{ braces }} as written.')
  await page.getByRole('button', { name: '프로파일 후보 저장' }).click()
  await expect
    .poll(async () =>
      (await state(page, project.id)).profiles.some((profile) => profile.name === '관리자 개정')
    )
    .toBe(true)
  const revision = (await state(page, project.id)).profiles.find((profile) => profile.name === '관리자 개정')!
  expect(revision.factory).toEqual(candidate.factory)
  expect(revision.instructionsTemplate).toBe(false)
  const revised = page
    .locator('article.record')
    .filter({ has: page.getByText('관리자 개정', { exact: true }) })
  await revised.getByText('저장소 정의 설정 (선정·쓰기 반영·훅)', { exact: true }).click()
  await expect(revised).toContainText('평문 지침')
  await expect(revised).toContainText('선정 상태: Todo')
  await expect(revised.getByText('git status', { exact: true })).toBeVisible()
})
