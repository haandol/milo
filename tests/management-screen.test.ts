import { readFileSync, readdirSync } from 'node:fs'
import { basename, extname, join } from 'node:path'
import { describe, expect, it } from 'vitest'

const root = join(import.meta.dirname, '..')
/** What is installed, built or reported, documents and recorded test data. */
const SKIPPED = [
  ...['node_modules', 'dist', 'target', 'cdk.out', 'cdk.out.ci', 'coverage', 'test-results'],
  ...['docs', 'testdata'],
]

/** The repository's other files, without hidden ones. */
const files = (directory: string): string[] =>
  readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    if (entry.name.startsWith('.') || SKIPPED.includes(entry.name)) return []
    const path = join(directory, entry.name)
    return entry.isDirectory() ? files(path) : [path]
  })

const spec = readFileSync(join(root, 'SPEC.md'), 'utf8')

/** How often, in seconds, a screen that refreshes as SPEC.md says sends the request. */
function interval(request: string) {
  const found = spec
    .split('\n')
    .map((line) => line.split('|').map((cell) => cell.trim()))
    .filter((cells) => cells[1]?.includes(`\`${request}\``) && /^\d+(?:\.\d+)? s$/.test(cells[2] ?? ''))
  expect(found, request).toHaveLength(1)
  return Number.parseFloat(found[0]![2]!)
}

describe('the management screen', () => {
  it('has no source in the repository, and no package installs a command instead of it', () => {
    const repository = files(root)
    const kinds = ['.html', '.css', '.vue', '.svelte', '.jsx', '.tsx']
    expect(repository.filter((path) => kinds.includes(extname(path)))).toEqual([])
    const manifests = repository.filter((path) => basename(path) === 'package.json')
    expect(manifests).toContain(join(root, 'packages/core/package.json'))
    expect(manifests.filter((path) => 'bin' in JSON.parse(readFileSync(path, 'utf8')))).toEqual([])
  })

  it('reads the state and the dashboard so often that a change shows within 5 seconds', () => {
    for (const request of ['GET P/state', 'GET P/dashboard']) {
      expect(interval(request), request).toBeGreaterThan(0)
      expect(interval(request), request).toBeLessThan(5)
    }
  })
})
