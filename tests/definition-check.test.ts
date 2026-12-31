import { execFileSync, spawnSync } from 'node:child_process'
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { afterEach, describe, expect, it } from 'vitest'
import { FACTORY_LOOP_PATH, FACTORY_PATH } from '@milo/core'
import { main } from '../plugins/milo/scripts/definitions/check.mjs'
import { checkDefinition, type DefinitionCheck } from '../plugins/milo/scripts/definitions/checker.mjs'
import { gitAt } from './support/git.js'
import { PLUGIN_ROOT, cleanTemporary, temp } from './support/setup-plugin.js'

afterEach(() => cleanTemporary())

const VALID = `---
polling:
  interval_ms: 5
unknown_key: 1
checks:
  - name: unit
    command: [node, --test]
    kind: test
---
Work on {{ issue.title }}.
`
/** What the definition check was recorded to answer (the server's own test reads the same file). */
const recorded = JSON.parse(
  readFileSync(
    join(import.meta.dirname, '../server/crates/definition-check/testdata/typescript-definition-check.json'),
    'utf8'
  )
) as { cases: { label: string; path: string; text: string; check: DefinitionCheck }[] }
/** The polling interval's lower bound, which was lower when the check was recorded. */
const POLL_FLOOR = 60_000

describe('checking a definition before it is pushed', () => {
  it('judges the recorded definitions as the server does', () => {
    expect(recorded.cases.length).toBeGreaterThan(0)
    for (const { label, path, text, check } of recorded.cases) {
      const adjusted = check.adjusted.map(({ key, value }) => ({
        key,
        value: key === 'polling.interval_ms' ? Math.max(Number(value), POLL_FLOOR) : value,
      }))
      expect(checkDefinition(path, Buffer.from(text)), label).toEqual({ ...check, adjusted })
    }
  })

  it('reads a file that is no UTF-8 text, or none at all, as the source snapshot does', () => {
    expect(checkDefinition(FACTORY_PATH, new Uint8Array([0x2d, 0x00, 0x2d]))).toMatchObject({
      status: 'invalid',
      problems: ['정의 파일을 텍스트로 읽을 수 없습니다.'],
    })
    expect(checkDefinition(FACTORY_PATH, new Uint8Array([0xff, 0xfe]))).toMatchObject({ status: 'invalid' })
    expect(checkDefinition(FACTORY_LOOP_PATH, null)).toEqual({
      path: FACTORY_LOOP_PATH,
      status: 'absent',
      problems: [],
      ignored: [],
      adjusted: [],
    })
  })

  it('says that the checker stopped when it did, and judges the next definition', () => {
    // More than the module can address, which only a defect would ask for.
    const beyond = { length: 2 ** 31 } as Uint8Array
    expect(() => checkDefinition(FACTORY_PATH, beyond)).toThrow('The definition checker stopped')
    expect(checkDefinition(FACTORY_PATH, Buffer.from(VALID))).toMatchObject({ status: 'valid' })
  })

  it('checks the working tree or a commit from the command line without the network, exiting 1 on an invalid file', () => {
    const repo = temp()
    const run = (...args: string[]) => {
      try {
        return {
          code: 0,
          out: execFileSync('bun', [join(PLUGIN_ROOT, 'scripts/definitions/check.mjs'), ...args], {
            cwd: repo,
            encoding: 'utf8',
            stdio: ['ignore', 'pipe', 'pipe'],
          }),
        }
      } catch (error) {
        const failed = error as { status: number; stdout: string }
        return { code: failed.status, out: failed.stdout }
      }
    }
    const git = (...args: string[]) => gitAt(repo, ...args)
    git('init', '--quiet')
    writeFileSync(join(repo, FACTORY_PATH), VALID)
    git('add', '-A')
    git('commit', '--quiet', '-m', 'valid')
    mkdirSync(join(repo, '.milo/factory'), { recursive: true })
    writeFileSync(join(repo, FACTORY_LOOP_PATH), '---\nschedule: 3\n---\n')

    const tree = run('check')
    expect(tree.code).toBe(1)
    expect(JSON.parse(tree.out)).toMatchObject({
      ok: false,
      checks: [
        { path: FACTORY_PATH, status: 'valid', ignored: ['unknown_key'] },
        { path: FACTORY_LOOP_PATH, status: 'invalid', problems: [expect.stringContaining('schedule')] },
      ],
    })
    // The commit does not hold the broken working-tree file yet.
    const committed = run('check', '--commit', 'HEAD')
    expect(committed.code).toBe(0)
    expect(JSON.parse(committed.out).checks.map((check: { status: string }) => check.status)).toEqual([
      'valid',
      'absent',
    ])
    expect(run('check', '--commit').code).toBe(2)
    // A commit the repository does not have is no answer, and a subdirectory checks the root's files.
    expect(run('check', '--commit', 'f'.repeat(40)).code).toBe(2)
    mkdirSync(join(repo, 'docs'))
    const nested = spawnSync('bun', [join(PLUGIN_ROOT, 'scripts/definitions/check.mjs'), 'check'], {
      cwd: join(repo, 'docs'),
      encoding: 'utf8',
    })
    expect(nested.status).toBe(1)
    expect(JSON.parse(nested.stdout).checks[1]).toMatchObject({ path: FACTORY_LOOP_PATH, status: 'invalid' })
  })

  describe('a UI test', () => {
    const uiTest = (password: string, extra = '') => `---
preview:
  command: [node, app.mjs]
  port: 4100
  routes: [/login]
uiTest:
  seed: [node, seed.mjs]
  accounts:
    member:
      username: member@example.test
${extra}      password: ${password}
  login:
    route: /login
    username: { by: name, name: Email }
    password: { by: name, name: Password }
    submit: { by: role, role: button, name: Sign in }
---
Work on {{ issue.title }}.
`
    /** A repository whose commit holds the files, with the check's and the pre-push hook's answers on it. */
    const judged = (files: Record<string, string>) => {
      const repo = temp()
      gitAt(repo, 'init', '--quiet')
      for (const [path, content] of Object.entries(files)) {
        mkdirSync(join(repo, path, '..'), { recursive: true })
        writeFileSync(join(repo, path), content)
      }
      gitAt(repo, 'add', '-A')
      gitAt(repo, 'commit', '--quiet', '-m', 'definitions')
      const sha = gitAt(repo, 'rev-parse', 'HEAD')
      const run = (argv: string[], stdin = '') => {
        const out: string[] = []
        const err: string[] = []
        const code = main(argv, {
          cwd: repo,
          stdin: () => stdin,
          out: (line) => out.push(line),
          err: (line) => err.push(line),
        })
        return { code, out: out.join('\n'), err: err.join('\n') }
      }
      const check = run(['check'])
      // A push to a URL no remote has checks every definition the pushed commit holds.
      const push = run(
        ['pre-push', 'https://example.test/repository.git'],
        `refs/heads/main ${sha} refs/heads/main ${'0'.repeat(40)}\n`
      )
      return { code: check.code, checks: JSON.parse(check.out).checks, push }
    }

    it('passes local fixture values', () => {
      const { code, checks, push } = judged({ [FACTORY_PATH]: uiTest('local-only-pass') })
      expect(code).toBe(0)
      expect(checks[0]).toMatchObject({ path: FACTORY_PATH, status: 'valid', ignored: [] })
      expect(push).toMatchObject({ code: 0, err: '' })
    })

    it.each([
      ['a provider token', 'sk-ant-local'],
      ['an upper-case token', 'SK-LOCAL'],
      ['a private key header', "'-----BEGIN RSA PRIVATE KEY-----'"],
    ])('refuses %s in it before the push', (_label, password) => {
      const { code, checks, push } = judged({ [FACTORY_PATH]: uiTest(password) })
      expect(code).toBe(1)
      expect(checks[0]).toMatchObject({
        path: FACTORY_PATH,
        status: 'invalid',
        problems: ['정의에 비밀처럼 보이는 값이 있습니다.'],
      })
      expect(push.code).toBe(1)
      expect(push.err).toContain(`${FACTORY_PATH} at refs/heads/main is not a valid factory definition`)
      expect(push.err).toContain('push refused')
    })

    it('reads no whole comment line as a value, and leaves the factory loop, which ignores the key, alone', () => {
      const commented = judged({
        [FACTORY_PATH]: uiTest('local-only-pass', '      # never sk-live keys here\n'),
      })
      expect(commented.code).toBe(0)
      expect(commented.checks[0]).toMatchObject({ status: 'valid' })
      const loop = judged({
        [FACTORY_LOOP_PATH]: uiTest('sk-ant-local').replace(
          'Work on {{ issue.title }}.',
          'Improve the factory.'
        ),
      })
      expect(loop.code).toBe(0)
      expect(loop.checks[1]).toMatchObject({ path: FACTORY_LOOP_PATH, status: 'valid' })
      expect(loop.push.err).toContain(`${FACTORY_LOOP_PATH} at refs/heads/main: key uiTest is ignored`)
    })
  })
})
