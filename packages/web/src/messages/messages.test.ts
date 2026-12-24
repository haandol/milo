import { readdirSync, readFileSync } from 'node:fs'
import { join, relative } from 'node:path'
import ts from 'typescript'
import { describe, expect, it } from 'vitest'
import { parse } from 'vue/compiler-sfc'
import english from './en/index.js'

const ROOT = join(import.meta.dirname, '../../../..')
const HANGUL = /[가-힣]/
const PLACEHOLDER = /\{(\d+)(?:\|[^}]*)?\}/g

function files(directory: string, keep: (name: string) => boolean): string[] {
  return readdirSync(directory, { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile() && keep(entry.name))
    .map((entry) => join(entry.parentPath, entry.name))
}

/** The Korean texts of TypeScript code, as the catalogs write them: a template's values are `{0}`, `{1}`, …. */
function texts(code: string): string[] {
  const found: string[] = []
  const visit = (node: ts.Node) => {
    const text = ts.isTemplateExpression(node)
      ? node.templateSpans.reduce(
          (all, span, index) => `${all}{${index}}${span.literal.text}`,
          node.head.text
        )
      : ts.isStringLiteralLike(node)
        ? node.text
        : ''
    if (HANGUL.test(text)) found.push(text)
    ts.forEachChild(node, visit)
  }
  visit(ts.createSourceFile('source.ts', code, ts.ScriptTarget.Latest, true))
  return found
}

type Node = NonNullable<
  NonNullable<ReturnType<typeof parse>['descriptor']['template']>['ast']
>['children'][number]
/** The code of a component: its script and every expression of its template; and the Korean text outside both. */
function component(source: string): { code: string[]; bare: string[] } {
  const { descriptor } = parse(source)
  const code = [descriptor.scriptSetup?.content ?? ''],
    bare: string[] = []
  const visit = (node: Node) => {
    if ('content' in node && typeof node.content === 'string' && node.type === 2) bare.push(node.content)
    if (node.type === 5) code.push(`(${node.content.loc.source})`)
    if ('props' in node)
      for (const prop of node.props) {
        if (prop.type === 6) bare.push(prop.value?.content ?? '')
        else if (prop.exp)
          code.push(
            prop.name === 'for'
              ? `(${prop.exp.loc.source.replace(/^[\s\S]*?\s(?:in|of)\s/, '')})`
              : prop.name === 'on'
                ? prop.exp.loc.source
                : `(${prop.exp.loc.source})`
          )
      }
    if ('children' in node) for (const child of node.children) visit(child as Node)
  }
  for (const child of descriptor.template?.ast?.children ?? []) visit(child)
  return { code, bare: bare.filter((text) => HANGUL.test(text)) }
}

/**
 * Files whose Korean is mostly written for people outside the console, or for Milo's own records. The reasons they
 * also give the console are in the catalog but not checked here. Everything else the server writes needs English.
 */
const OUTSIDE_THE_CONSOLE = new Map<string, string>([
  ['internal/api/features/delivery/handler/delivery_support.go', 'PR bodies'],
  ['internal/api/features/delivery/handler/landing_rules.go', 'conflict markers in files'],
  ['internal/api/features/delivery/handler/publication.go', 'the initialization PR body'],
  ['internal/api/features/factory-loop/domain/factory_loop.go', 'comments of the default definition file'],
  ['internal/api/features/factory-loop/domain/improvement_enforcement.go', 'the improvement PR body'],
  ['internal/api/features/observability/domain/canary.go', 'the canary request body'],
  ['internal/api/features/requests/handler/decomposition.go', 'request bodies'],
  ['internal/api/features/requests/handler/discoveries.go', 'request bodies'],
  ['internal/api/features/review/domain/tier_display.go', 'PR comments'],
  ['internal/api/features/tickets/handler/tickets.go', 'ticket comments'],
  ['internal/domain/requestanswers/requestanswers.go', 'request bodies'],
  ['internal/domain/ticket/review.go', 'the ticket section'],
  ['internal/domain/ticket/section.go', 'the ticket section'],
  ['internal/runtime/prompts/prompts.go', 'prompts'],
])

/** The CodeCommit review request, a PR comment in a file that otherwise writes for the console. */
const REVIEW_REQUEST = ['Milo 리뷰 요청: 필요 승인', '건 · 요청 대상']

/** The pieces of Korean text in Go code, comments aside: a literal split at its format verbs. */
function goPieces(code: string): string[] {
  const pieces: string[] = []
  // Comments and rune literals are matched first so that what they hold is not read as a string.
  for (const [literal] of code.matchAll(
    /\/\/.*|\/\*[\s\S]*?\*\/|'(?:\\.|[^'\\\n])+'|"(?:\\.|[^"\\\n])*"|`[^`]*`/g
  )) {
    if (!/^["`]/.test(literal) || !HANGUL.test(literal)) continue
    const text = literal.startsWith('"') ? (JSON.parse(literal) as string) : literal.slice(1, -1)
    pieces.push(...text.split(/%[a-z]/).map((piece) => piece.replace(/^[\s·]+/, '').trimEnd()))
  }
  return pieces.filter((piece) => HANGUL.test(piece))
}

describe('the English texts', () => {
  const web = join(ROOT, 'packages/web/src')
  const sources = files(web, (name) => /\.(vue|ts)$/.test(name) && !name.endsWith('.test.ts')).filter(
    (file) => !relative(web, file).startsWith('messages')
  )
  const own = new Set<string>()
  for (const file of sources) {
    const source = readFileSync(file, 'utf8')
    for (const code of file.endsWith('.vue') ? component(source).code : [source])
      for (const text of texts(code)) own.add(text)
  }

  it('hold every text of the console', () => {
    // The language names itself and a recorded reason stay Korean in the source; the latter is a supplied text.
    const missing = [...own].filter(
      (text) => !(text in english.console) && !(text in english.supplied) && !['한국어'].includes(text)
    )
    expect(missing).toEqual([])
  })

  it('hold no text the console no longer has', () => {
    expect(Object.keys(english.console).filter((text) => !own.has(text))).toEqual([])
  })

  it('leave no Korean outside an expression, where it would never be translated', () => {
    const bare = sources
      .filter((file) => file.endsWith('.vue'))
      .flatMap((file) => component(readFileSync(file, 'utf8')).bare)
    expect(bare).toEqual(['언어 · Language'])
  })

  it('hold every text packages/core supplies', () => {
    const core = files(
      join(ROOT, 'packages/core/src'),
      (name) => name.endsWith('.ts') && !name.endsWith('.test.ts')
    ).flatMap((file) => texts(readFileSync(file, 'utf8')))
    expect(core.length).toBeGreaterThan(0)
    const known = Object.keys(english.supplied)
    const missing = core.filter(
      (text) =>
        !(text in english.supplied) && !known.some((key) => key.includes(text.replace(PLACEHOLDER, '')))
    )
    expect(missing).toEqual([])
  })

  it('hold every text the server may show in the console', () => {
    const server = join(ROOT, 'server')
    const known = Object.keys(english.supplied)
      .flatMap((key) => key.split(PLACEHOLDER))
      .join('\n')
    const missing = files(server, (name) => name.endsWith('.go') && !name.endsWith('_test.go'))
      .map((file) => relative(server, file))
      .filter((file) => !file.includes('browserfixture') && !OUTSIDE_THE_CONSOLE.has(file))
      .flatMap((file) =>
        goPieces(readFileSync(join(server, file), 'utf8'))
          .filter((piece) => !known.includes(piece) && !REVIEW_REQUEST.includes(piece))
          .map((piece) => `${file}: ${piece}`)
      )
    expect(missing).toEqual([])
  })

  it('name every recorded state and kind the console names', () => {
    const display = readFileSync(join(web, 'display.ts'), 'utf8')
    const table = /const labels: Record<string, string> = \{([\s\S]*?)\n\}/.exec(display)![1]!
    const values = [...table.matchAll(/^ {2}(\w+):/gm)].map((match) => match[1]!)
    expect(values.length).toBeGreaterThan(50)
    expect(Object.keys(english.labels).toSorted()).toEqual(values.toSorted())
  })

  it('are English and use only the values of their Korean text', () => {
    const wrong: string[] = []
    for (const [key, text] of [...Object.entries(english.console), ...Object.entries(english.supplied)]) {
      const given = new Set([...key.matchAll(PLACEHOLDER)].map((match) => match[1]))
      const used = new Set([...text.matchAll(PLACEHOLDER)].map((match) => match[1]))
      if (HANGUL.test(text) || !text.trim() || [...given].toSorted().join() !== [...used].toSorted().join())
        wrong.push(key)
    }
    expect(wrong).toEqual([])
    expect(Object.values(english.labels).filter((text) => HANGUL.test(text))).toEqual([])
  })
})
