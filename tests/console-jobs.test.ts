import { afterEach, describe, expect, it, vi } from 'vitest'
import { createConsole } from '../packages/web/src/console.js'

const json = (body: unknown) =>
  new Response(JSON.stringify(body), { headers: { 'content-type': 'application/json' } })
const user = {
  id: 'operator',
  projectId: 'installation',
  revision: 1,
  createdAt: 1,
  updatedAt: 1,
  name: 'Operator',
  enabled: true,
  operator: true,
}
afterEach(() => {
  vi.unstubAllGlobals()
  vi.useRealTimers()
})
describe('deferred console jobs', () => {
  it('releases the submission lock and keeps a newer action busy when the old job finishes', async () => {
    vi.useFakeTimers()
    let complete = false,
      finishPause!: (response: Response) => void
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string, options?: RequestInit) => {
        if (url.endsWith('/classify')) {
          expect(options?.headers).toHaveProperty('x-amz-content-sha256')
          return json({ deferred: true, jobId: 'job' })
        }
        if (url.endsWith('/pause'))
          return new Promise<Response>((resolve) => {
            finishPause = resolve
          })
        if (url.includes('/control-jobs/'))
          return json({ state: complete ? 'completed' : 'running', result: { ok: true }, error: null })
        if (url.endsWith('/projects')) return json({ projects: [] })
        if (url.endsWith('/state')) return json({ role: 'admin' })
        throw new Error('Unexpected test request')
      })
    )
    const console = createConsole()
    console.user.value = user
    console.selected.value = 'project'
    const classify = console.action('pulls/pull/classify')
    await vi.waitFor(() => expect(console.notice.value).toContain('등록'))
    expect(console.busy.value).toBe(false)
    const pause = console.action('policies/policy/pause')
    await vi.waitFor(() => expect(finishPause).toBeTypeOf('function'))
    complete = true
    await vi.advanceTimersByTimeAsync(1_000)
    expect(await classify).toEqual({ ok: true })
    expect(console.busy.value).toBe(true)
    finishPause(json({ ok: true }))
    await pause
    expect(console.busy.value).toBe(false)
  })
  it('stops polling an old project without cancelling the durably queued job', async () => {
    vi.useFakeTimers()
    const fetch = vi.fn(async () => json({ deferred: true, jobId: 'job' }))
    vi.stubGlobal('fetch', fetch)
    const console = createConsole()
    console.user.value = user
    console.selected.value = 'first'
    const action = console.action('pulls/pull/classify')
    await vi.waitFor(() => expect(console.notice.value).toContain('등록'))
    console.selected.value = 'second'
    await vi.advanceTimersByTimeAsync(1_000)
    expect(await action).toBeUndefined()
    expect(fetch).toHaveBeenCalledTimes(1)
  })
})
