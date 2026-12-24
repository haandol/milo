// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, typeWithKeyboard } from './helpers.js'

test('shows the captured screens of each route before and after the change side by side', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'screens-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await enter(page, page.getByRole('button', { name: '02 요청과 ADR 결정' }))
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '요청 제목' }), '화면이 바뀌는 안내서 수정')
  await typeWithKeyboard(
    page,
    page.getByRole('textbox', { name: '요청 내용' }),
    '안내서의 오타를 고치고 조회 권한 검사를 보존합니다.'
  )
  await enter(page, page.getByRole('button', { name: '요청 접수' }))
  await enter(page, page.getByRole('button', { name: /Requested order lookup change/ }))
  await enter(page, page.getByRole('button', { name: '이 개정 승인' }))
  await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)
  const delivered = await state(page, project.id)
  const run = delivered.runs.find((item) => item.kind === 'change')!
  // The project state names the captures without their images, which only the screens view returns.
  expect(run.screens!.map((screen) => [screen.route, screen.side, screen.status])).toEqual([
    ['/', 'base', 'captured'],
    ['/', 'candidate', 'captured'],
    ['/orders', 'base', 'captured'],
    ['/orders', 'candidate', 'failed'],
  ])
  expect(JSON.stringify(delivered)).not.toContain('iVBORw0KGgo')

  await enter(page, page.getByRole('button', { name: '03 실행과 PR' }))
  await enter(page, page.getByRole('button', { name: new RegExp(run.id.slice(0, 8)) }))
  const screens = page.getByRole('region', { name: '화면 증거' })
  await expect(screens.getByRole('heading', { name: '화면 증거' })).toBeVisible()
  await expect(screens.getByRole('img')).toHaveCount(0)
  await enter(page, screens.getByRole('button', { name: '화면 증거 보기' }))
  const route = (path: string) =>
    screens.locator('.screen-pair').filter({ has: page.getByRole('heading', { name: path, exact: true }) })
  const side = (path: string, caption: '변경 전' | '변경 후') =>
    route(path).getByRole('figure').filter({ hasText: caption })
  // Each route shows its base and its change next to each other, in that order.
  await expect(route('/').getByRole('figure')).toHaveText(['변경 전', '변경 후'])
  for (const caption of ['변경 전', '변경 후'] as const) {
    const image = side('/', caption).getByRole('img', { name: `/ ${caption} 화면` })
    await expect(image).toBeVisible()
    await expect(image).toHaveAttribute('src', /^data:image\/png;base64,iVBORw0KGgo/)
    expect(await image.evaluate((element: HTMLImageElement) => element.naturalWidth)).toBe(1)
  }
  const [before, after] = await route('/')
    .getByRole('figure')
    .evaluateAll((figures) => figures.map((figure) => figure.getBoundingClientRect()))
  expect(Math.abs(before!.top - after!.top)).toBeLessThan(1)
  expect(after!.left).toBeGreaterThan(before!.right - 1)
  // A capture that failed shows why instead of an image; the side that was captured still shows.
  await expect(side('/orders', '변경 전').getByRole('img', { name: '/orders 변경 전 화면' })).toBeVisible()
  await expect(side('/orders', '변경 후').getByRole('img')).toHaveCount(0)
  await expect(side('/orders', '변경 후')).toContainText('미리보기가 이 경로에 응답하지 않았습니다.')
})
