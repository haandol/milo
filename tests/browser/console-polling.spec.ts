import { test, expect } from './test.js'
import type { Page } from './test.js'
import { randomUUID } from 'node:crypto'
import { login, prepareProject } from './helpers.js'

/** Reports the page as hidden or visible, as switching browser tabs does. */
async function setVisibility(page: Page, state: 'hidden' | 'visible') {
  await page.evaluate((value) => {
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => value })
    document.dispatchEvent(new Event('visibilitychange'))
  }, state)
}

/** The console's polling reads: the projects, the project state, the dashboard and its metrics. */
const polled = (url: string) =>
  /^\/api\/projects(\/[^/]+\/(state|dashboard|dashboard\/metrics))?$/.test(new URL(url).pathname)

test('a hidden console stops polling and reads again at once when it is visible', async ({
  page,
  request,
}) => {
  await prepareProject(request, 'polling-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('button', { name: '05 팩토리 대시보드' }).click()
  await page.waitForRequest((sent) => polled(sent.url()))

  await setVisibility(page, 'hidden')
  // A read sent just before the tab was hidden may still be reported; count only what is sent afterwards.
  await page.waitForTimeout(500)
  const sent: string[] = []
  page.on('request', (read) => {
    if (polled(read.url())) sent.push(read.url())
  })
  await page.waitForTimeout(7_000)
  expect(sent).toEqual([])

  // Visible again, both the state and the dashboard are read before either poll interval could have passed.
  const state = page.waitForRequest((read) => /\/state$/.test(new URL(read.url()).pathname), {
    timeout: 1_500,
  })
  const dashboard = page.waitForRequest((read) => /\/dashboard$/.test(new URL(read.url()).pathname), {
    timeout: 1_500,
  })
  await setVisibility(page, 'visible')
  await Promise.all([state, dashboard])
})
