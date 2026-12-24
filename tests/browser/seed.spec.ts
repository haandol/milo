import { test, expect } from './test.js'

test('isolated console seed', async ({ page }) => {
  await page.goto('/')
  await expect(page.getByRole('heading', { name: '콘솔에 로그인' })).toBeVisible()
})
