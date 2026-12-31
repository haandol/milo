import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { afterEach, describe, expect, it } from 'vitest'
import { z } from 'zod'
import { rustTypes } from '../scripts/contracts-rust.js'
import { schemaFiles, staleFiles, writeFiles } from '../scripts/contracts.js'

const directories: string[] = []

afterEach(() => {
  for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true })
})

/** A new directory with the files, by path. */
function tree(files: Map<string, string>): string {
  const directory = mkdtempSync(join(tmpdir(), 'milo-contracts-test-'))
  directories.push(directory)
  put(directory, files)
  return directory
}

function put(directory: string, files: Map<string, string>) {
  for (const [path, text] of files) {
    mkdirSync(dirname(join(directory, path)), { recursive: true })
    writeFileSync(join(directory, path), text)
  }
}

const object = (properties: Record<string, unknown>, required: string[]) => ({
  type: 'object',
  properties,
  required,
  additionalProperties: false,
})

/** The Rust types of a contract with these documents, each at its top level. */
const typed = (documents: Record<string, unknown>) =>
  rustTypes(
    new Map(Object.entries(documents).map(([name, schema]) => [`${name}.json`, JSON.stringify(schema)])),
    Object.keys(documents).map((name) => `${name}.json`)
  )

/** A field's type and what serde is told about it. */
function field(source: string, name: string): { type: string; serde: string } {
  const found = new RegExp(`(?:#\\[serde\\(([^\\]]*)\\)\\]\\s*)?pub ${name}: (.+),\\n`).exec(source)
  if (!found) throw new Error(`no field ${name} in\n${source}`)
  return { type: found[2]!, serde: found[1] ?? '' }
}

describe('the check of the generated contract files', () => {
  const generated = new Map([
    ['contracts/runtime/work.json', '{}\n'],
    ['contracts/runtime/answers/plan.json', '{}\n'],
    ['contracts/store/definitions/User.json', '{}\n'],
    ['server/crates/cruntime/schema/work.json', '{}\n'],
    ['server/crates/cruntime/answers/plan.json', '{}\n'],
    ['server/crates/cruntime/src/types.rs', 'pub struct Work;\n'],
  ])
  const written = new Map([
    ['contracts/http/auth/sessionRequest.json', '{"source":true}\n'],
    ['contracts/http/openapi.yaml', 'openapi: 3.1.0\n'],
    ['server/crates/cruntime/src/lib.rs', 'mod types;\n'],
    ['server/crates/cruntime/tests/contract.rs', '\n'],
    ['server/crates/cstore/Cargo.toml', '[package]\n'],
  ])

  it('finds a changed, a missing and a superfluous file, and leaves what people write alone', () => {
    const directory = tree(new Map([...generated, ...written]))
    expect(staleFiles(generated, directory)).toEqual([])

    const superfluous = [
      'contracts/store/old.json',
      'server/crates/cruntime/schema/old.json',
      // In a directory no contract has a file in any more, and in a crate whose contract has no answers.
      'server/crates/chttp/schema/store/definitions/Old.json',
      'server/crates/cstore/answers/old.json',
      'server/crates/cstore/src/answer_documents.rs',
    ]
    put(directory, new Map(superfluous.map((path) => [path, '{}\n'])))
    put(directory, new Map([['server/crates/cruntime/src/types.rs', 'pub struct Other;\n']]))
    rmSync(join(directory, 'contracts/runtime/work.json'))

    const stale = staleFiles(generated, directory)
    expect([...stale].sort()).toEqual(
      ['contracts/runtime/work.json', 'server/crates/cruntime/src/types.rs', ...superfluous].sort()
    )

    writeFiles(generated, stale, directory)
    expect(staleFiles(generated, directory)).toEqual([])
    for (const path of superfluous) expect(existsSync(join(directory, path)), path).toBe(false)
    for (const [path, text] of written) expect(readFileSync(join(directory, path), 'utf8'), path).toBe(text)
  })

  it('writes every file into a tree that has none', () => {
    const directory = tree(new Map())
    const stale = staleFiles(generated, directory)
    expect(stale).toEqual([...generated.keys()])
    writeFiles(generated, stale, directory)
    expect(staleFiles(generated, directory)).toEqual([])
  })
})

describe('the documents of zod schemas', () => {
  it('refuses a refinement without a contract form', () => {
    const odd = z.number().refine((value) => value % 2 === 1)
    const named = odd.meta({ 'x-milo-rules': ['odd'] })
    try {
      expect(JSON.parse(schemaFiles({ namedSchema: named }).get('named.json')!)).toMatchObject({
        type: 'number',
        'x-milo-rules': ['odd'],
      })
      expect(() => schemaFiles({ bareSchema: odd.clone() })).toThrow('has no contract form')
    } finally {
      z.globalRegistry.clear()
    }
  })
})

describe('the Rust types of a contract', () => {
  const nullable = { anyOf: [{ type: 'string' }, { type: 'null' }] }

  it('keeps absent, null and a value apart', () => {
    const source = typed({
      work: object({ changed: nullable, reason: nullable, note: { type: 'string' } }, ['reason']),
    })
    expect(field(source, 'changed')).toMatchObject({
      type: 'Nullable<String>',
      serde: expect.stringContaining('Nullable::is_absent') as string,
    })
    // Always present: null is written.
    expect(field(source, 'reason')).toMatchObject({ type: 'Option<String>' })
    expect(field(source, 'reason').serde).not.toContain('skip_serializing_if')
    expect(field(source, 'note')).toMatchObject({
      type: 'Option<String>',
      serde: expect.stringContaining('Option::is_none') as string,
    })
  })

  it('lets a property one variant of a union requires and another has none of be absent', () => {
    const source = typed({
      work: {
        anyOf: [
          object({ kind: { const: 'ended' }, reason: nullable }, ['kind', 'reason']),
          object({ kind: { const: 'running' } }, ['kind']),
        ],
      },
    })
    expect(field(source, 'reason').type).toBe('Nullable<String>')
    expect(source).toMatch(/Ended = "ended"/)
    expect(source).toMatch(/Running = "running"/)
  })

  it('types counts, measures, data keys, texts of a list and words Rust keeps', () => {
    const source = typed({
      work: object(
        {
          round: { type: 'integer' },
          usedPercent: { type: 'number' },
          tools: { type: 'object', additionalProperties: { type: 'string' } },
          state: { enum: ['timed_out', 'queued'] },
          type: { type: 'boolean' },
          retry_after: { type: 'integer' },
          result: {},
        },
        ['round', 'usedPercent', 'tools', 'state', 'type', 'retry_after', 'result']
      ),
    })
    expect(field(source, 'round').type).toBe('i64')
    expect(field(source, 'used_percent').type).toBe('f64')
    expect(field(source, 'tools').type).toBe('Record<String>')
    expect(field(source, 'r#type').type).toBe('bool')
    expect(field(source, 'result').type).toBe('Value')
    expect(field(source, 'retry_after').serde).toContain('rename = "retry_after"')
    const state = field(source, 'state').type
    expect(source).toMatch(new RegExp(`pub enum ${state} \\{[^}]*TimedOut = "timed_out"`))
    // The state has no empty value, so a missing one is refused where every other field is empty.
    expect(field(source, 'state').serde).not.toContain('default')
    expect(field(source, 'round').serde).toContain('default')
  })

  it('types a document several others reference once', () => {
    const source = typed({
      user: object({ id: { type: 'string' } }, ['id']),
      team: object(
        { lead: { $ref: 'user.json' }, members: { type: 'array', items: { $ref: 'user.json' } } },
        ['lead', 'members']
      ),
    })
    expect(source.match(/pub struct User \{/g)).toHaveLength(1)
    expect(field(source, 'lead').type).toBe('User')
    expect(field(source, 'members').type).toBe('Vec<User>')
  })

  it('refuses a reference to a document the contract does not have and two documents of one name', () => {
    expect(() => typed({ team: object({ lead: { $ref: 'user.json' } }, []) })).toThrow('missing document')
    const user = JSON.stringify(object({}, []))
    expect(() =>
      rustTypes(
        new Map([
          ['user.json', user],
          ['definitions/user.json', user],
        ]),
        ['user.json']
      )
    ).toThrow('Two contract documents')
  })
})
