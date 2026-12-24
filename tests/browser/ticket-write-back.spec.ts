// spec: flows.plan.md
// seed: seed.spec.ts
import { test, expect, type APIRequestContext } from './test.js'
import { randomUUID } from 'node:crypto'
import type { EventConnection } from '@milo/core'
import { enter, login, prepareProject, state, tabTo } from './helpers.js'

const headers = { authorization: 'Bearer test-admin-token' }

async function connect(request: APIRequestContext, projectId: string, scope: string) {
  const response = await request.post(`/api/projects/${projectId}/event-connections`, {
    headers,
    data: { provider: 'github', origin: 'https://api.github.com', scope, token: 'fixture-event-token' },
  })
  expect(response.ok()).toBe(true)
  return (await response.json()) as EventConnection
}

type Behaviour = {
  access: { state: 'confirmed' | 'denied' | 'unknown'; reason: string | null }
  write?: string | null
}
/** Sets how the provider answers each connection's write-back, optionally receives an issue, and reflects. */
async function ticketWrites(
  request: APIRequestContext,
  projectId: string,
  connections: Record<string, Behaviour>,
  issue?: { connectionId: string; number: number }
) {
  const response = await request.post('/__fixture/ticket-writes', {
    headers,
    data: { projectId, connections, ...(issue ? { issue } : {}) },
  })
  expect(response.ok()).toBe(true)
}

test('shows why a connection does not write back and its last refused write until a write succeeds', async ({
  page,
  request,
}) => {
  const name = 'write-back-' + randomUUID().slice(0, 8)
  const project = await prepareProject(request, name)
  const denied = await connect(request, project.id, `team/${name}-denied`)
  const unknown = await connect(request, project.id, `team/${name}-unknown`)
  const writer = await connect(request, project.id, `team/${name}-writer`)
  // The writer may write, but the provider refuses its first ticket's write.
  const confirmed = { state: 'confirmed', reason: null } as const
  await ticketWrites(
    request,
    project.id,
    {
      [denied.id]: { access: { state: 'denied', reason: '저장소 이슈에 쓸 권한이 없습니다.' } },
      [unknown.id]: { access: { state: 'unknown', reason: '공급자가 권한 조회에 답하지 않았습니다.' } },
      [writer.id]: { access: confirmed, write: 'provider_denied' },
    },
    { connectionId: writer.id, number: 41 }
  )

  await login(page)
  await page.getByRole('combobox', { name: '작업 프로젝트' }).selectOption(project.id)
  const record = (scope: string) => page.locator('article.record', { hasText: `github · ${scope}` })
  const deniedRecord = record(denied.scope)
  const unknownRecord = record(unknown.scope)
  const writerRecord = record(writer.scope)

  // Each connection's write-back line is reached with the keyboard and says why it does or does not write.
  await tabTo(page, deniedRecord.getByRole('button', { name: '끄기' }))
  await expect(deniedRecord).toContainText(
    '티켓 상태 반영: 켬 · 쓰기 권한 없음 (저장소 이슈에 쓸 권한이 없습니다.)'
  )
  await tabTo(page, unknownRecord.getByRole('button', { name: '끄기' }))
  await expect(unknownRecord).toContainText(
    '티켓 상태 반영: 켬 · 쓰기 권한 미확인 (공급자가 권한 조회에 답하지 않았습니다.)'
  )
  await tabTo(page, writerRecord.getByRole('button', { name: '끄기' }))
  await expect(writerRecord).toContainText('티켓 상태 반영: 켬 · 쓰기 권한 확인됨')
  await expect(writerRecord.getByText('최근 티켓 반영 실패: provider_denied ·')).toBeVisible()
  await expect(deniedRecord.getByText(/최근 티켓 반영 실패/)).toHaveCount(0)
  await expect(unknownRecord.getByText(/최근 티켓 반영 실패/)).toHaveCount(0)
  // The refused write shows only its category, never the token.
  await expect(writerRecord).not.toContainText('fixture-event-token')

  // A write that succeeds clears the failure line.
  await ticketWrites(
    request,
    project.id,
    { [writer.id]: { access: confirmed } },
    {
      connectionId: writer.id,
      number: 43,
    }
  )
  await expect(writerRecord.getByText(/최근 티켓 반영 실패/)).toHaveCount(0)
  expect(
    (await state(page, project.id)).eventConnections.find((item) => item.id === writer.id)
  ).toMatchObject({ writeError: null })

  // The administrator turns write-back off for the connection that may not write, from the keyboard.
  await enter(page, deniedRecord.getByRole('button', { name: '끄기' }))
  await expect(deniedRecord).toContainText('티켓 상태 반영: 끔')
  await expect(deniedRecord.getByRole('button', { name: '켜기' })).toBeVisible()
  expect(
    (await state(page, project.id)).eventConnections.find((item) => item.id === denied.id)
  ).toMatchObject({ writeBack: false })
})
