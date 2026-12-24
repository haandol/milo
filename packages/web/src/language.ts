import { shallowRef } from 'vue'

/**
 * The console's languages. Every fixed text is written in Korean in the source, and that text is its key in the
 * catalogs of the other languages (`messages/`). The API's own messages arrive in Korean as they were recorded,
 * so they are found by the same key when they are shown.
 */
export const languages = [
  { id: 'ko', name: '한국어', tag: 'ko-KR' },
  { id: 'en', name: 'English', tag: 'en-US' },
] as const
export type Language = (typeof languages)[number]['id']

/**
 * A language's texts by their Korean text. `{0}`, `{1}`, … stand for the values of a text in order, and
 * `{0|run|runs}` in a translation picks a word by whether that value is one.
 */
export interface Catalog {
  /** The console's own texts. */
  console: Record<string, string>
  /** The texts the API and the core package supply. */
  supplied: Record<string, string>
  /** The names of recorded states and kinds, by their value: one Korean word may name several of them. */
  labels: Record<string, string>
}

const STORAGE_KEY = 'milo.language'
const HANGUL = /[가-힣]/
const PLACEHOLDER = /\{(\d+)(?:\|([^|}]*)\|([^|}]*))?\}/g
/** A text with less fixed wording than this, such as a time, takes no Korean value: people write those words too. */
const FIXED_MIN = 4
/** Recorded texts repeat on every refresh; beyond this many, the remembered translations start over. */
const REMEMBERED_MAX = 2_000

interface Loaded {
  catalog: Catalog
  /** The supplied texts that carry values, the most specific first. */
  patterns: { expression: RegExp; order: number[]; text: string; fixed: number }[]
  remembered: Map<string, string | null>
}
const active = shallowRef<{ language: Language; loaded: Loaded | null }>({ language: 'ko', loaded: null })

/** The language the console shows now. */
export const language = (): Language => active.value.language
/** The locale its numbers and dates are written in. */
export const languageTag = () => languages.find((item) => item.id === active.value.language)!.tag

const escaped = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')

function load(catalog: Catalog): Loaded {
  const patterns = Object.entries(catalog.supplied)
    .filter(([key]) => key.search(PLACEHOLDER) >= 0)
    .map(([key, text]) => {
      const order: number[] = []
      let expression = '',
        end = 0
      for (const match of key.matchAll(PLACEHOLDER)) {
        expression += escaped(key.slice(end, match.index)) + '([\\s\\S]*?)'
        order.push(Number(match[1]))
        end = match.index + match[0].length
      }
      return {
        expression: new RegExp(`^${expression}${escaped(key.slice(end))}$`),
        order,
        text,
        fixed: key.replace(PLACEHOLDER, '').length,
      }
    })
    .sort((a, b) => b.fixed - a.fixed)
  return { catalog, patterns, remembered: new Map() }
}

const catalogs: Record<Exclude<Language, 'ko'>, () => Promise<{ default: Catalog }>> = {
  en: () => import('./messages/en/index.js'),
}

/** Shows the console in a language from now on. What a form holds and what was selected stay as they are. */
export async function setLanguage(next: Language): Promise<void> {
  const loaded = next === 'ko' ? null : load((await catalogs[next]()).default)
  active.value = { language: next, loaded }
  if (typeof document !== 'undefined') {
    document.documentElement.lang = next
    document.title = t`Milo · 프로젝트 콘솔`
  }
}

/** Keeps the member's choice in this browser; without storage it lasts until the page is closed. */
export async function chooseLanguage(next: Language): Promise<void> {
  await setLanguage(next)
  try {
    localStorage.setItem(STORAGE_KEY, next)
  } catch {
    /* A browser that refuses storage asks again next time. */
  }
}

/** The language chosen in this browser, else the first of the browser's languages the console has, else English. */
export function preferredLanguage(): Language {
  const known = (value: string | null) => languages.find((item) => item.id === value)?.id
  try {
    const chosen = known(localStorage.getItem(STORAGE_KEY))
    if (chosen) return chosen
  } catch {
    /* A browser that refuses storage has no earlier choice. */
  }
  for (const tag of navigator.languages) {
    const match = known(tag.toLowerCase().split('-')[0]!)
    if (match) return match
  }
  return 'en'
}

function fill(text: string, values: readonly unknown[]): string {
  return text.replace(PLACEHOLDER, (_, index: string, one?: string, many?: string) => {
    const value = values[Number(index)]
    if (many === undefined) return String(value ?? '')
    return Number(String(value).replaceAll(',', '')) === 1 ? one! : many
  })
}

/** A fixed text of the console in its language: the Korean text with its values, as t`실행 ${count}건`. */
export function t(parts: TemplateStringsArray, ...values: unknown[]): string {
  const key = parts.reduce((text, part, index) => `${text}{${index - 1}}${part}`)
  return fill(active.value.loaded?.catalog.console[key] ?? key, values)
}

/** Where the API joins several texts into one, from the widest to the narrowest. */
const JOINTS = [/(\n+)/, /( · )/, /(; )/, /((?<=[.?!]) )/, /(, )/]

/**
 * A value that ends its message without a full stop takes in the message the API joined after it, as in
 * `<reason>: <run id> <next reason>`.
 */
function followed(value: string, loaded: Loaded): string | null {
  const start = value.search(HANGUL)
  const space = value.lastIndexOf(' ', start)
  if (space < 1) return null
  const next = translated(value.slice(space + 1), loaded)
  return next === null ? null : value.slice(0, space + 1) + next
}

function translated(text: string, loaded: Loaded): string | null {
  if (!HANGUL.test(text)) return text
  const exact = loaded.catalog.supplied[text] ?? loaded.catalog.console[text]
  if (exact !== undefined) return exact
  for (const { expression, order, text: translation, fixed } of loaded.patterns) {
    const match = expression.exec(text)
    if (!match || (fixed < FIXED_MIN && match.slice(1).some((value) => HANGUL.test(value)))) continue
    const values: string[] = []
    // A value the catalog does not know, such as a scenario's name, stays as it was written.
    order.forEach((index, position) => {
      const value = match[position + 1]!
      values[index] = translated(value, loaded) ?? followed(value, loaded) ?? value
    })
    return fill(translation, values)
  }
  for (const joint of JOINTS) {
    const parts = text.split(joint)
    if (parts.length === 1) continue
    const each = parts.map((part) => translated(part, loaded))
    // Text a person or an agent wrote is never translated in part.
    if (each.every((part) => part !== null)) return each.join('')
  }
  return null
}

/** The name of a recorded state or kind: `korean` in Korean, the catalog's name of the value elsewhere. */
export const named = (value: string, korean: string): string =>
  active.value.loaded?.catalog.labels[value] ?? say(korean)

/**
 * A text the API or the core package supplied, in the console's language. Text the catalog does not know, which
 * people and agents wrote, is shown as it is.
 */
export function say<T extends string | null | undefined>(text: T): T | string {
  const { loaded } = active.value
  if (!loaded || !text) return text
  let result = loaded.remembered.get(text)
  if (result === undefined) {
    if (loaded.remembered.size >= REMEMBERED_MAX) loaded.remembered.clear()
    result = translated(text, loaded)
    loaded.remembered.set(text, result)
  }
  return result ?? text
}
