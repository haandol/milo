// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { login } from './helpers.js'

test('lets an installation operator stop the installation agent and let it act again', async ({
  page,
  request,
}) => {
  const headers = { authorization: 'Bearer test-admin-token' }
  const { id } = await (await request.post('/__fixture/installation-agent', { headers })).json()
  const agent = async () =>
    (
      (await (await request.get('/api/users', { headers })).json()).users as {
        id: string
        enabled: boolean
      }[]
    ).find((user) => user.id === id)!
  await login(page)
  const control = page.getByRole('region', { name: '설치 에이전트' })
  await expect(control).toContainText('요청을 받는 중')
  await control.getByRole('button', { name: '설치 에이전트 중지' }).click()
  await expect.poll(async () => (await agent()).enabled).toBe(false)
  await expect(control).toContainText('중지됨')
  await control.getByRole('button', { name: '설치 에이전트 다시 허용' }).click()
  await expect.poll(async () => (await agent()).enabled).toBe(true)
  await expect(control.getByRole('button', { name: '설치 에이전트 중지' })).toBeVisible()
})

test('shows a person who is no installation operator no installation agent control', async ({
  page,
  request,
}) => {
  await request.post('/__fixture/installation-agent', {
    headers: { authorization: 'Bearer test-admin-token' },
  })
  await login(page, 'test-viewer-token')
  await expect(page.getByRole('navigation', { name: '업무 영역' })).toBeVisible()
  await expect(page.getByRole('region', { name: '설치 에이전트' })).toHaveCount(0)
})
