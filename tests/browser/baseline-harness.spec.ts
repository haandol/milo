// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, state } from './helpers.js'

test('shows the /init instructions apart from additional preparation outputs in a harness candidate', async ({
  page,
  request,
}) => {
  const headers = { authorization: 'Bearer test-admin-token' }
  const name = 'harness-' + randomUUID().slice(0, 8)
  const created = await request.post('/api/projects', {
    headers,
    data: {
      name,
      provider: 'github',
      origin: 'https://api.github.com',
      repository: 'team/' + name,
      branch: 'main',
      token: 'fixture-source-secret',
      checks: [{ name: 'test', command: ['node', '--test'] }],
      requiredCi: ['test'],
      ontologyEnabled: false,
    },
  })
  expect(created.status()).toBe(201)
  const project = (await created.json()) as { id: string }
  await request.post(`/api/projects/${project.id}/runs`, { headers, data: { kind: 'baseline' } })
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await expect.poll(async () => (await state(page, project.id)).baselines[0]?.status).toBe('candidate')
  const candidate = (await state(page, project.id)).baselines[0]!
  expect(candidate.changes.map((change) => [change.path, change.artifact])).toEqual([
    ['AGENTS.md', 'init_instructions'],
    ['docs/development.md', 'preparation'],
  ])
  await page.getByText('파일 범위와 변경 후보', { exact: true }).click()
  const agents = page.getByRole('heading', { name: 'AGENTS.md' })
  await expect(agents).toContainText('/init 기본 지침')
  await expect(page.getByRole('heading', { name: 'docs/development.md' })).toContainText('추가 준비 산출물')
  await expect(page.getByRole('button', { name: '검토한 후보 PR로 전달' })).toBeVisible()
})
