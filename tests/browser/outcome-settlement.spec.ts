// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect, type Page } from './test.js'
import { randomUUID } from 'node:crypto'
import { enter, login, prepareProject, state, typeWithKeyboard } from './helpers.js'

test('an administrator settles work whose end Milo could not confirm, with the reason they checked', async ({
  page,
  browser,
  baseURL,
  request,
}) => {
  const project = await prepareProject(request, 'settle-' + randomUUID().slice(0, 8))
  const headers = { authorization: 'Bearer test-admin-token' }
  const member = await request.put(`/api/projects/${project.id}/members/viewer`, {
    headers,
    data: { role: 'viewer' },
  })
  expect(member.ok()).toBe(true)
  try {
    const listed = (await (
      await request.get(`/api/projects/${project.id}/state`, { headers })
    ).json()) as Awaited<ReturnType<typeof state>>
    const target = listed.runs.find((item) => item.kind === 'baseline')!
    const marked = await request.post('/__fixture/unconfirmed-end', { headers, data: { runId: target.id } })
    expect(marked.ok()).toBe(true)
    const open = async (console: Page) => {
      await console.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
      await console.getByRole('button', { name: '03 실행과 PR' }).click()
      await console.getByRole('button', { name: new RegExp(target.id.slice(0, 8)) }).click()
      await expect(console.getByText(target.id, { exact: true })).toBeVisible()
    }
    // A viewer sees the unconfirmed end but no control to settle it.
    const viewer = await browser.newContext({ baseURL })
    try {
      const viewerPage = await viewer.newPage()
      await login(viewerPage, 'test-viewer-token')
      await open(viewerPage)
      await expect(viewerPage.getByText('종료 확인 필요').first()).toBeVisible()
      await expect(viewerPage.getByRole('form', { name: '실행 종료 확정' })).toHaveCount(0)
    } finally {
      await viewer.close()
    }
    await login(page)
    await open(page)
    const form = page.getByRole('form', { name: '실행 종료 확정' })
    await expect(form.getByRole('button', { name: '종료로 확정' })).toBeDisabled()
    await typeWithKeyboard(
      page,
      form.getByRole('textbox', { name: '확인한 근거' }),
      'AgentCore 콘솔에서 세션이 끝났음을 확인했습니다.'
    )
    await enter(page, form.getByRole('button', { name: '종료로 확정' }))
    await expect
      .poll(async () => (await state(page, project.id)).runs.find((item) => item.id === target.id)!.status)
      .toBe('cancelled')
    await expect(page.getByText(/관리자가 종료로 확정함 · .* · AgentCore 콘솔에서/)).toBeVisible()
    await expect(form).toHaveCount(0)
    const settled = (await state(page, project.id)).runs.find((item) => item.id === target.id)!
    expect(settled.settlement).toMatchObject({ actorId: 'admin' })
  } finally {
    // The shared viewer leaves this project, so later tests see only the projects they give it.
    await request.put(`/api/projects/${project.id}/members/viewer`, { headers, data: { role: null } })
  }
})
