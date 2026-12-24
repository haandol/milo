import { test, expect } from './test.js'
import type { Page } from './test.js'
import { randomUUID } from 'node:crypto'
import { login } from './helpers.js'

/** Holds every /api/settings answer until the returned release is called, as a slow answer does. */
async function holdSettings(page: Page): Promise<() => void> {
  let release!: () => void
  const held = new Promise<void>((resolve) => (release = resolve))
  await page.unrouteAll()
  await page.route('**/api/settings', async (route) => {
    await held
    await route.continue()
  })
  return release
}

test('opens the console without waiting for the settings and shows the tool status an execution recorded', async ({
  page,
  request,
}) => {
  // A connected project whose baseline was not analysed yet: no execution has probed the runtime.
  const headers = { authorization: 'Bearer test-admin-token' }
  const name = 'probe-' + randomUUID().slice(0, 8)
  const connected = await request.post('/api/projects', {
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
  expect(connected.status()).toBe(201)
  const project = (await connected.json()) as { id: string }
  const loading = page.getByRole('status').filter({ hasText: '도구 상태를 불러오고 있습니다.' })
  const unchecked = page.getByRole('status').filter({ hasText: '도구 상태를 아직 확인하지 않았습니다.' })

  // The settings say the tools were not checked yet.
  let release = await holdSettings(page)
  await login(page)
  await expect(loading).toBeVisible()
  await expect(page.getByText('모델 인증')).toHaveCount(0)
  release()
  await expect(unchecked).toBeVisible()
  await expect(loading).toHaveCount(0)
  await expect(page.getByText('모델 인증')).toHaveCount(0)

  // The probe that guards the baseline's execution records the readiness, which the settings then answer.
  const queued = await request.post(`/api/projects/${project.id}/runs`, {
    headers,
    data: { kind: 'baseline' },
  })
  expect(queued.ok()).toBe(true)
  await expect
    .poll(
      async () =>
        (
          (await (await request.get('/api/settings', { headers })).json()) as {
            toolsCheckedAt: number | null
          }
        ).toolsCheckedAt,
      { timeout: 30_000 }
    )
    .not.toBeNull()

  // A reload signs in from the session cookie; the console opens while the settings are still held.
  release = await holdSettings(page)
  await page.reload()
  await expect(page.getByRole('navigation', { name: '업무 영역' })).toBeVisible()
  await expect(page.getByText('프로젝트 콘솔을 준비하고 있습니다.')).toHaveCount(0)
  await expect(loading).toBeVisible()

  // A CodeCommit endpoint left at its default is filled in once the installation's origins arrive.
  await page.getByRole('button', { name: '+ 프로젝트 연결' }).click()
  await page.getByRole('combobox', { name: '소스코드 공급자' }).selectOption('codecommit')
  const endpoint = page.getByRole('textbox', { name: 'CodeCommit 리전 엔드포인트' })
  await expect(endpoint).toHaveValue('')
  release()
  await expect(endpoint).toHaveValue(/^https:\/\/codecommit\.[a-z0-9-]+\.amazonaws\.com$/)
  await page.getByRole('button', { name: '닫기' }).click()
  await expect(page.getByText('모델 인증')).toBeVisible()
  await expect(page.getByText('도구 상태 확인 시각')).toBeVisible()
  await expect(unchecked).toHaveCount(0)
})
