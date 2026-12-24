// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect, type Page } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, tabTo, typeWithKeyboard } from './helpers.js'

/** The Korean a person sees or hears on the page now: its texts and the names and hints of its controls. */
const korean = (page: Page) =>
  page.evaluate(() => {
    const found = new Set<string>()
    const add = (text: string | null) => {
      if (text && /[가-힣]/.test(text)) found.add(text.replace(/\s+/g, ' ').trim())
    }
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT)
    while (walker.nextNode()) add(walker.currentNode.nodeValue)
    for (const element of Array.from(document.body.querySelectorAll('*')))
      for (const name of ['aria-label', 'placeholder', 'title', 'alt']) add(element.getAttribute(name))
    return [...found].filter((text) => !['한국어', '언어 · Language'].includes(text)).toSorted()
  })

test.describe('in a browser that prefers English', () => {
  test.use({ locale: 'en-US' })

  test('shows every area and what the server says in English, and what people and agents wrote as written', async ({
    page,
    request,
  }) => {
    const project = await prepareProject(request, 'language-' + randomUUID().slice(0, 8), true)
    await page.goto('/')
    await expect(page.getByRole('heading', { name: 'Sign in to the console' })).toBeVisible()
    await expect(page).toHaveTitle('Milo · Project console')
    await expect(page.locator('html')).toHaveAttribute('lang', 'en')
    // The server's refusal is shown in English too.
    await typeWithKeyboard(page, page.getByRole('textbox', { name: 'Access token' }), 'not-a-token')
    await enter(page, page.getByRole('button', { name: 'Sign in', exact: true }))
    await expect(page.getByRole('alert')).toHaveText('You need to sign in.')
    expect(await korean(page)).toEqual([])
    await typeWithKeyboard(page, page.getByRole('textbox', { name: 'Access token' }), 'test-admin-token')
    await enter(page, page.getByRole('button', { name: 'Sign in', exact: true }))
    await page.getByRole('combobox', { name: 'Current project' }).selectOption(project.id)
    await expect(page.getByRole('heading', { level: 1, name: 'Projects and baselines' })).toBeVisible()
    await page.getByRole('button', { name: 'Create an ontology candidate' }).click()
    await page.getByRole('button', { name: 'Adopt this ontology' }).click()

    // A request a person wrote in Korean goes through to its pull request.
    const title = '주문 조회 안내서 수정',
      body = '안내서의 오타를 고치고 주문 내역 화면을 보존합니다.'
    await page.getByRole('button', { name: '02 Requests and ADR decisions' }).click()
    await page.getByRole('textbox', { name: 'Request title' }).fill(title)
    await page.getByRole('textbox', { name: 'Request details' }).fill(body)
    await page.getByRole('button', { name: 'Submit the request' }).click()
    await page.getByRole('button', { name: /Requested order lookup change/ }).click()
    await page.getByRole('button', { name: 'Approve this revision' }).click()
    await expect.poll(async () => (await state(page, project.id)).pulls.length).toBe(1)

    const written = [title, body]
    /** Opens every closed detail of the page, so nothing it says stays unread. */
    const open = () =>
      page.locator('details:not([open]) > summary').evaluateAll((items) => {
        for (const item of items) (item as HTMLElement).click()
      })
    const leftover = async () => {
      await open()
      return (await korean(page)).filter((text) => !written.includes(text))
    }
    await page.getByRole('button', { name: new RegExp(title) }).click()
    await expect(page.getByText(body)).toBeVisible()
    expect(await leftover()).toEqual([])

    await page.getByRole('button', { name: '03 Runs and PRs' }).click()
    const { runs, pulls } = await state(page, project.id)
    for (const run of runs) {
      await page.getByRole('button', { name: new RegExp(run.id.slice(0, 8)) }).click()
      expect(await leftover()).toEqual([])
    }
    await page.getByRole('button', { name: pulls[0]!.remote.title }).click()
    await expect
      .poll(async () => {
        await page.getByRole('button', { name: 'Check the review tier' }).click()
        return (await state(page, project.id)).pulls[0]!.tierJudgment?.tier
      })
      .toBeTruthy()
    await expect(page.getByRole('heading', { name: 'Judgment by perspective' })).toBeVisible()
    expect(await leftover()).toEqual([])

    await page.getByRole('button', { name: '01 Projects and baselines' }).click()
    await expect(page.getByRole('heading', { name: 'Project profiles' })).toBeVisible()
    expect(await leftover()).toEqual([])
    await page.getByRole('button', { name: '04 Automation policies' }).click()
    await expect(page.getByRole('heading', { name: 'Processing mode' })).toBeVisible()
    expect(await leftover()).toEqual([])
    await page.getByRole('button', { name: '05 Factory dashboard' }).click()
    await expect(page.getByRole('img', { name: /Work flow diagram/ })).toBeVisible()
    await expect(page.getByText('CloudWatch telemetry is not configured.')).toBeVisible()
    await expect(page.getByText('Delivered the PR').first()).toBeVisible()
    expect(await leftover()).toEqual([])
  })
})

test('changes the language at once, keeps what was typed and the choice, and changes no record', async ({
  page,
  request,
}) => {
  const project = await prepareProject(request, 'switch-' + randomUUID().slice(0, 8))
  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  await enter(page, page.getByRole('button', { name: '02 요청과 ADR 결정' }))
  await typeWithKeyboard(page, page.getByRole('textbox', { name: '요청 제목' }), '배송 상태 필터')
  const before = await state(page, project.id)

  const languages = page.getByRole('group', { name: '언어 · Language' })
  await expect(languages.getByRole('button', { name: '한국어' })).toHaveAttribute('aria-pressed', 'true')
  await enter(page, languages.getByRole('button', { name: 'English' }))
  await expect(page.getByRole('heading', { level: 1, name: 'Requests and ADR decisions' })).toBeVisible()
  await expect(page.getByRole('textbox', { name: 'Request title' })).toHaveValue('배송 상태 필터')
  await expect(page.getByRole('combobox', { name: 'Current project' })).toHaveValue(project.id)
  expect(await state(page, project.id)).toEqual(before)

  // The choice outlives the page, whatever language the browser prefers.
  await page.reload()
  await expect(page.getByRole('navigation', { name: 'Work areas' })).toBeVisible()
  const korean = page.getByRole('group', { name: '언어 · Language' }).getByRole('button', { name: '한국어' })
  await tabTo(page, korean)
  await page.keyboard.press('Enter')
  await expect(page.getByRole('navigation', { name: '업무 영역' })).toBeVisible()
})
