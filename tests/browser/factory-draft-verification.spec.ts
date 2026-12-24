// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, state } from './helpers.js'

test('shows a submitted draft, each verified check and 검사 없음 in the baseline candidate', async ({
  page,
  request,
}) => {
  const headers = { authorization: 'Bearer test-admin-token' }
  const name = 'nochecks-' + randomUUID().slice(0, 8)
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
  const draft = '---\nchecks:\n  - name: database\n    command: [node, database-test.mjs]\n---\n'
  const saved = await request.put(`/api/projects/${project.id}/factory-draft`, {
    headers,
    data: { revision: 0, text: draft },
  })
  expect(saved.status()).toBe(200)
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await expect(page.getByLabel('팩토리 정의 초안')).toContainText('있음')
  await request.post(`/api/projects/${project.id}/runs`, { headers, data: { kind: 'baseline' } })
  await expect.poll(async () => (await state(page, project.id)).baselines[0]?.status).toBe('candidate')
  const verification = page.getByRole('region', { name: '팩토리 정의 검증' })
  await expect(verification).toContainText('검사 없음')
  await expect(verification.getByRole('row', { name: /database/ })).toContainText(
    '제외: 네트워크·외부 서비스 필요'
  )
})
