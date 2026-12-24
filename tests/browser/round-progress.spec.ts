// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, typeWithKeyboard } from './helpers.js'

test('shows where each round started, the files it changed and the workspace it used', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'rounds-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await enter(page, page.getByRole('button', { name: '02 요청과 ADR 결정' }))
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '요청 제목' }), '두 회차에 걸친 안내서 수정')
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '요청 내용' }),
    '안내서의 오타를 고치고 조회 FAQ를 더합니다. 기존 권한 검사를 보존합니다.'
  )
  await enter(page, page.getByRole('button', { name: '요청 접수' }))
  await enter(page, page.getByRole('button', { name: /Requested order lookup change/ }))
  await enter(page, page.getByRole('button', { name: '이 개정 승인' }))
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)
  const delivered = await state(page, project.id)
  const run = delivered.runs.find((item) => item.kind === 'change')!
  // The second round started from the first round's accepted result; the PR holds what both rounds made.
  expect(run.attempts.map((attempt) => attempt.start?.round)).toEqual([null, 1])
  expect(run.changes.map((change) => change.path)).toEqual(['docs/guide.md', 'docs/faq.md'])
  expect(delivered.pulls[0]!.remote.files.map((file) => file.path).sort()).toEqual([
    'docs/faq.md',
    'docs/guide.md',
  ])

  await enter(page, page.getByRole('button', { name: '03 실행과 PR' }))
  await enter(page, page.getByRole('button', { name: new RegExp(run.id.slice(0, 8)) }))
  const round = (number: number) =>
    page.locator('details').filter({ has: page.locator('summary', { hasText: `${number}회차 ·` }) })
  await enter(page, round(1).locator('summary'))
  await expect(round(1).locator('p').first()).toHaveText(
    '시작점: 기준 커밋 · 이 회차가 바꾼 파일: docs/guide.md · 작업 공간: 요청의 작업 공간을 새로 만듦'
  )
  await enter(page, round(2).locator('summary'))
  await expect(round(2).locator('p').first()).toHaveText(
    '시작점: 1회차에서 수락한 결과 · 이 회차가 바꾼 파일: docs/faq.md · 작업 공간: 이전 회차의 작업 공간을 다시 씀'
  )
})
