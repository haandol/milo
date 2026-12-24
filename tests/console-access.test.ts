import { afterEach, describe, expect, it, vi } from 'vitest'
import { createConsole, type State } from '../packages/web/src/console.js'

const json = (body: unknown) =>
  new Response(JSON.stringify(body), { headers: { 'content-type': 'application/json' } })
const user = {
  id: 'viewer',
  projectId: 'installation',
  revision: 1,
  createdAt: 1,
  updatedAt: 1,
  name: 'Viewer',
  enabled: true,
  operator: false,
}
const projectState = (id: string) => ({ project: { id }, role: 'viewer' }) as State
afterEach(() => vi.unstubAllGlobals())

describe('current console access', () => {
  it('clears a revoked project without keeping its previously authorized response', async () => {
    const fetch = vi.fn(async (url: string) => {
      if (url === '/api/projects') return json({ projects: [] })
      return new Response(JSON.stringify({ error: { message: 'Access revoked' } }), { status: 403 })
    })
    vi.stubGlobal('fetch', fetch)
    const console = createConsole()
    console.user.value = user
    console.selected.value = 'revoked'
    console.state.value = projectState('revoked')
    await console.refresh()
    expect(console.state.value).toBeNull()
    expect(console.selected.value).toBe('')
    expect(console.projects.value).toEqual([])
    expect(fetch).toHaveBeenCalledTimes(1)
  })

  it('selects an accessible project after the previous membership disappears', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string) => {
        if (url === '/api/projects') return json({ projects: [{ id: 'remaining', role: 'viewer' }] })
        if (url === '/api/projects/remaining/state') return json(projectState('remaining'))
        throw new Error('The revoked project must not be read again')
      })
    )
    const console = createConsole()
    console.user.value = user
    console.selected.value = 'revoked'
    console.state.value = projectState('revoked')
    await console.refresh()
    expect(console.selected.value).toBe('remaining')
    expect(console.state.value?.project.id).toBe('remaining')
  })

  it('does not restore project data when an earlier refresh completes after logout', async () => {
    let finish!: (response: Response) => void
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string) => {
        if (url === '/api/projects')
          return new Promise<Response>((resolve) => {
            finish = resolve
          })
        if (url === '/api/session') return json({ ok: true })
        return json(projectState('previous-session'))
      })
    )
    const console = createConsole()
    console.user.value = user
    console.selected.value = 'previous-session'
    console.state.value = projectState('previous-session')
    const refresh = console.refresh()
    await console.logout()
    finish(json({ projects: [{ id: 'previous-session', role: 'viewer' }] }))
    await refresh
    expect(console.user.value).toBeNull()
    expect(console.state.value).toBeNull()
    expect(console.projects.value).toEqual([])
    expect(console.selected.value).toBe('')
  })
})
