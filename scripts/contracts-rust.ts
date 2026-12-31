// The Rust sources generated from a contract's documents. quicktype decides which types the documents hold and what
// they are called; this module shapes the documents for it, reads what it wrote and writes the types as the server
// uses them: enums of texts through `schemaset::text_enum!`, optional and nullable fields kept apart, and every
// field that has an empty value defaulted when it is missing.
import { execFileSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, posix } from 'node:path'
import { fileURLToPath } from 'node:url'

const server = fileURLToPath(new URL('../server', import.meta.url))
const QUICKTYPE = fileURLToPath(new URL('../node_modules/quicktype/dist/index.js', import.meta.url))

type JsonSchema = Record<string, unknown>

/** The mark of a property that may be absent and may be null: its Rust field is a `Nullable`. */
const NULLABLE_MARK = 'milo-contract-nullable'

/** The mark of a property that is always present and may be null: its Rust field is an `Option` written as null. */
const NULL_MARK = 'milo-contract-null'

/** Writes a mark into a property's description, from where it reaches the comment above the type's field. */
function mark(property: JsonSchema, text: string) {
  const description = typeof property.description === 'string' ? property.description : ''
  if (!description.split('\n').includes(text))
    property.description = description ? `${description}\n${text}` : text
}

const pascal = (text: string) =>
  text
    .split(/[^A-Za-z0-9]+/)
    .filter(Boolean)
    .map((part) => part[0]!.toUpperCase() + part.slice(1))
    .join('')

/** The singular of a property name for its array items: `steps` → `step`, `entries` → `entry`. */
const singular = (name: string) =>
  name.endsWith('ies')
    ? name.slice(0, -3) + 'y'
    : name.endsWith('s') && !name.endsWith('ss')
      ? name.slice(0, -1)
      : name

/**
 * A schema as quicktype reads it. Every object and enum gets a title from where it sits (its document's
 * name, then property names, singular for array items), so each type is named after its place in the contract
 * rather than after quicktype's guesses. A constant that is not a string becomes its value's type, since quicktype
 * types only string constants. The embedded copy the server validates with keeps the schema as is.
 */
function typeShape(node: unknown, title: string): unknown {
  if (Array.isArray(node)) return node.map((item, index) => typeShape(item, `${title}${index}`))
  if (!node || typeof node !== 'object') return node
  const source = node as JsonSchema
  const shaped: JsonSchema = {}
  for (const [key, value] of Object.entries(source)) {
    // Rules constrain values, not their shape.
    if (['x-milo-rules', 'if', 'then', 'else', 'not'].includes(key)) continue
    if (key === 'properties' && value && typeof value === 'object')
      shaped[key] = Object.fromEntries(
        Object.entries(value).map(([name, child]) => [name, typeShape(child, title + pascal(name))])
      )
    else if (key === 'items') shaped[key] = typeShape(value, singular(title))
    else if (key === 'additionalProperties' && value && typeof value === 'object')
      shaped[key] = typeShape(value, `${title}Value`)
    else if ((key === 'anyOf' || key === 'oneOf') && Array.isArray(value))
      // The variants of a union become one type named after the union's place.
      shaped[key] = value.map((variant) => typeShape(variant, title))
    else if (key === '$defs' && value && typeof value === 'object')
      shaped[key] = Object.fromEntries(
        Object.entries(value).map(([name, child]) => [name, typeShape(child, pascal(name))])
      )
    else shaped[key] = typeShape(value, title)
  }
  if (shaped.properties && typeof shaped.properties === 'object') {
    const required = new Set((shaped.required as string[]) ?? [])
    for (const [name, property] of Object.entries(shaped.properties as Record<string, JsonSchema>))
      if (allowsNull(property)) mark(property, required.has(name) ? NULL_MARK : NULLABLE_MARK)
  }
  if (
    (shaped.type === 'object' || Array.isArray(shaped.enum) || shaped.anyOf || shaped.oneOf) &&
    !shaped.title
  )
    shaped.title = title
  if ('const' in shaped && typeof shaped.const !== 'string') {
    const value = shaped.const
    delete shaped.const
    shaped.type = typeof value === 'boolean' ? 'boolean' : Number.isInteger(value) ? 'integer' : 'number'
  }
  return shaped
}

/** The schemas being typed, by id, so a reference can be followed. */
let definitions: Record<string, JsonSchema> = {}

/** Whether a schema accepts null: its type includes null, one of its alternatives is null, or what it references. */
function allowsNull(schema: JsonSchema | undefined): boolean {
  if (!schema) return false
  if (typeof schema.$ref === 'string' && schema.$ref.startsWith('#/$defs/'))
    return allowsNull(definitions[schema.$ref.slice('#/$defs/'.length)])
  if (schema.type === 'null' || (Array.isArray(schema.type) && schema.type.includes('null'))) return true
  return ['anyOf', 'oneOf'].some(
    (key) => Array.isArray(schema[key]) && (schema[key] as JsonSchema[]).some((option) => allowsNull(option))
  )
}

/**
 * The variants of a union become one struct, so a property one variant requires and lets be null while
 * another has none of may also be absent there: it is a Nullable too. Variants are followed through references.
 */
function markUnionNullables(node: unknown, shaped: Record<string, JsonSchema>) {
  if (Array.isArray(node)) return node.forEach((item) => markUnionNullables(item, shaped))
  if (!node || typeof node !== 'object') return
  const schema = node as JsonSchema
  for (const key of ['anyOf', 'oneOf'])
    if (Array.isArray(schema[key])) {
      const resolve = (variant: JsonSchema): JsonSchema =>
        typeof variant.$ref === 'string' && variant.$ref.startsWith('#/$defs/')
          ? resolve(shaped[variant.$ref.slice('#/$defs/'.length)] ?? {})
          : variant
      const variants = (schema[key] as JsonSchema[])
        .map(resolve)
        .filter((variant) => variant.properties && typeof variant.properties === 'object')
      const properties = (variant: JsonSchema) => variant.properties as Record<string, JsonSchema>
      const names = new Set(variants.flatMap((variant) => Object.keys(properties(variant))))
      for (const name of names) {
        const nullable = variants.some((variant) => allowsNull(properties(variant)[name]))
        const sometimesAbsent = variants.some(
          (variant) => !((variant.required as string[] | undefined) ?? []).includes(name)
        )
        if (nullable && sometimesAbsent)
          for (const variant of variants)
            if (allowsNull(properties(variant)[name])) mark(properties(variant)[name]!, NULLABLE_MARK)
      }
    }
  for (const value of Object.values(schema)) markUnionNullables(value, shaped)
}

/**
 * A contract's documents as one schema quicktype reads: every document under `$defs` by its file name,
 * with references between documents pointing into `$defs`, so a schema several documents reference is one
 * type. The documents at `top` are its properties.
 */
function bundled(files: Map<string, string>, top: string[]): JsonSchema {
  const ids = new Map<string, string>()
  for (const file of files.keys()) {
    const id = posix.basename(file, '.json')
    if ([...ids.values()].includes(id)) throw new Error(`Two contract documents are named ${id}`)
    ids.set(file, id)
  }
  const local = (node: unknown, file: string): unknown => {
    if (Array.isArray(node)) return node.map((item) => local(item, file))
    if (!node || typeof node !== 'object') return node
    return Object.fromEntries(
      Object.entries(node).map(([key, value]) => {
        if (key !== '$ref' || typeof value !== 'string' || value.startsWith('#'))
          return [key, local(value, file)]
        const [path, pointer] = value.split('#') as [string, string | undefined]
        const id = ids.get(posix.join(posix.dirname(file), path))
        if (!id) throw new Error(`${file} refers to the missing document ${path}`)
        return [key, pointer ? `#/$defs/${id}${pointer}` : `#/$defs/${id}`]
      })
    )
  }
  const parsed = [...files].map(([file, text]) => {
    const { $id: _id, $schema: _schema, ...schema } = local(JSON.parse(text), file) as JsonSchema
    return [ids.get(file)!, schema] as const
  })
  definitions = Object.fromEntries(parsed)
  const shaped = Object.fromEntries(
    parsed.map(([id, schema]) => [id, typeShape(schema, pascal(id)) as Record<string, unknown>])
  )
  definitions = shaped
  markUnionNullables(shaped, shaped)
  // A top-level document that only refers to another is typed as the one it refers to.
  const alias = (schema: JsonSchema) =>
    Object.keys(schema).length === 1 && typeof schema.$ref === 'string' ? schema.$ref : null
  const topIds = top.map((file) => ids.get(file)!)
  return {
    $schema: 'https://json-schema.org/draft/2020-12/schema',
    title: 'Contract',
    type: 'object',
    properties: Object.fromEntries(
      topIds.map((id) => [id, { $ref: alias(definitions[id]!) ?? `#/$defs/${id}` }])
    ),
    $defs: Object.fromEntries(
      Object.entries(shaped).filter(([id, schema]) => !(topIds.includes(id) && alias(schema)))
    ),
  }
}

/** The Rust types of a contract from its documents, with an own type for each one at `top` that describes one. */
export function rustTypes(files: Map<string, string>, top: string[]): string {
  const directory = mkdtempSync(join(tmpdir(), 'milo-contracts-'))
  try {
    const bundle = bundled(files, top)
    const input = join(directory, 'contract.json')
    writeFileSync(input, JSON.stringify(bundle))
    const output = join(directory, 'types.rs')
    const options = {
      '--lang': 'rust',
      '--src-lang': 'schema',
      '--visibility': 'public',
      '--integer-type': 'force-i64',
      '--density': 'dense',
      '--top-level': 'Contract',
      '-o': output,
    }
    execFileSync(process.execPath, [QUICKTYPE, ...Object.entries(options).flat(), input], {
      stdio: ['ignore', 'ignore', 'inherit'],
    })
    return rustfmt(serverTypes(readFileSync(output, 'utf8'), bundle))
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
}

/** The source as the workspace's release of rustfmt writes it, which rustup finds in the workspace. */
const rustfmt = (source: string) =>
  execFileSync('rustfmt', ['--edition', '2024', '--config-path', join(server, 'rustfmt.toml')], {
    input: source,
    encoding: 'utf8',
    cwd: server,
  })

type Field = { name: string; json: string; type: string; doc: string[] }
type Struct = { kind: 'struct'; name: string; doc: string[]; fields: Field[] }
type Enum = { kind: 'enum'; name: string; doc: string[]; variants: { name: string; json: string }[] }

const words = (name: string) => name.split('_')
const capital = (word: string) => word.slice(0, 1).toUpperCase() + word.slice(1)

/** The JSON name serde's `rename_all` gives a field or variant, which quicktype leaves unstated. */
function renamed(rule: string | undefined, name: string): string {
  // Variants are written in PascalCase; serde splits them before each capital letter.
  const snake = /^[A-Z]/.test(name)
    ? name.replace(/[A-Z]/g, (letter, at: number) => (at ? '_' : '') + letter.toLowerCase())
    : name
  switch (rule) {
    case undefined:
      return name
    case 'camelCase':
      return words(snake)
        .map((word, index) => (index ? capital(word) : word))
        .join('')
    case 'snake_case':
      return snake
    case 'kebab-case':
      return snake.replaceAll('_', '-')
    case 'lowercase':
      return name.toLowerCase()
    case 'UPPERCASE':
      return name.toUpperCase()
    case 'PascalCase':
      return words(snake).map(capital).join('')
    case 'SCREAMING_SNAKE_CASE':
      return snake.toUpperCase()
    default:
      throw new Error(`quicktype wrote the unknown naming rule ${rule}`)
  }
}

/** The types quicktype wrote. A line it cannot be read from is an error, so none is dropped silently. */
function read(source: string): (Struct | Enum)[] {
  const items: (Struct | Enum)[] = []
  let current: Struct | Enum | null = null
  let doc: string[] = []
  let rule: string | undefined
  let rename: string | undefined
  for (const line of source.split('\n')) {
    const text = line.trim()
    if (!text || /^(\/\/(?!\/)|use |#\[derive)/.test(text)) continue
    if (text.startsWith('///')) {
      doc.push(text.slice(3).trim())
      continue
    }
    const all = /^#\[serde\(rename_all = "([^"]+)"\)\]$/.exec(text)
    if (all) {
      rule = all[1]
      continue
    }
    const one = /^#\[serde\(rename = "((?:[^"\\]|\\.)*)"\)\]$/.exec(text)
    if (one) {
      rename = JSON.parse(`"${one[1]}"`) as string
      continue
    }
    const opening = /^pub (struct|enum) (\w+) \{$/.exec(text)
    if (opening) {
      const base = { name: opening[2]!, doc }
      current =
        opening[1] === 'struct'
          ? { kind: 'struct', fields: [], ...base }
          : { kind: 'enum', variants: [], ...base }
      items.push(current)
      doc = []
      continue
    }
    if (text === '}') {
      current = null
      rule = undefined
      continue
    }
    const field = /^pub (\w+): (.+),$/.exec(text)
    if (field && current?.kind === 'struct') {
      const name = field[1]!
      current.fields.push({ name, json: rename ?? renamed(rule, name), type: field[2]!, doc })
    } else if (/^\w+,$/.test(text) && current?.kind === 'enum') {
      const name = text.slice(0, -1)
      current.variants.push({ name, json: rename ?? renamed(rule, name) })
    } else throw new Error(`quicktype wrote a line this generator cannot read: ${text}`)
    doc = []
    rename = undefined
  }
  return items
}

const KEYWORDS = new Set([
  'type',
  'ref',
  'match',
  'use',
  'move',
  'where',
  'loop',
  'in',
  'for',
  'if',
  'else',
  'fn',
  'mod',
])

/** A property's Rust field name: its JSON name in snake case, raw when Rust keeps the word for itself. */
function fieldName(json: string): string {
  const snake = json
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .replace(/([A-Z])([A-Z][a-z])/g, '$1_$2')
    .replace(/[^A-Za-z0-9]+/g, '_')
    .toLowerCase()
  const name = /^[0-9]/.test(snake) ? `_${snake}` : snake
  return KEYWORDS.has(name) ? `r#${name}` : name
}

/** The documentation without the marks, and which marks it held. */
function unmarked(doc: string[]): { doc: string[]; nullable: boolean; nulls: boolean } {
  const text = doc.join('\n')
  const kept = doc
    .map((line) => line.replaceAll(NULLABLE_MARK, '').replaceAll(NULL_MARK, '').trimEnd())
    .filter((line, index) => line || !/milo-contract-/.test(doc[index]!))
  while (kept.length && !kept.at(-1)) kept.pop()
  while (kept.length && !kept[0]) kept.shift()
  return {
    doc: kept.filter((line, index) => line || kept[index - 1]),
    nullable: text.includes(NULLABLE_MARK),
    nulls: new RegExp(`${NULL_MARK}(?!able)`).test(text),
  }
}

/**
 * A documentation comment of the text, wrapped again: quicktype broke its lines where the text already had
 * breaks and at a width of its own. What rustdoc would read as a link or as HTML is escaped.
 */
function comment(indent: string, doc: string[]): string {
  const lines: string[] = []
  let line = ''
  for (const text of doc)
    if (!text) {
      lines.push(line, '')
      line = ''
    } else
      for (const word of text.replace(/([[\]<>])/g, '\\$1').split(' '))
        if (line && indent.length + 4 + line.length + 1 + word.length > 116) {
          lines.push(line)
          line = word
        } else line = line ? `${line} ${word}` : word
  lines.push(line)
  return lines.join('') ? lines.map((text) => `${indent}///${text ? ' ' : ''}${text}\n`).join('') : ''
}

/**
 * Whether every object of a title requires a property. A variant of a union that is a type of its own carries the
 * mark of the union's type, where the property may be absent, though its own type always has it.
 */
function requires(schema: unknown): (title: string, property: string) => boolean {
  const objects = new Map<string, Set<string>[]>()
  const visit = (node: unknown): void => {
    if (Array.isArray(node)) return node.forEach(visit)
    if (!node || typeof node !== 'object') return
    const { title, properties, required } = node as JsonSchema
    if (typeof title === 'string' && properties)
      objects.set(title, [...(objects.get(title) ?? []), new Set((required as string[] | undefined) ?? [])])
    Object.values(node).forEach(visit)
  }
  visit(schema)
  return (title, property) => objects.get(title)?.every((required) => required.has(property)) ?? false
}

/** The Rust source of the types quicktype wrote for a contract from its bundled schema. */
function serverTypes(source: string, schema: unknown): string {
  const always = requires(schema)
  const every = read(source)
  const items = every.filter((item) => item.name !== 'Contract')
  const kinds = new Map(items.map((item) => [item.name, item]))
  const type = (written: string) =>
    written
      .replace(/HashMap<String, /g, 'Record<')
      .replace(/serde_json::Value/g, 'Value')
      .replace(/^Option<Value>$/, 'Value')
  /** Whether a type has an empty value: every one but an enum and a struct that needs one. */
  const settled = new Map<string, boolean>()
  const empties = (written: string): boolean => {
    const name = /^(?:Box<)?(\w+)>?$/.exec(written)?.[1]
    const item = name ? kinds.get(name) : undefined
    if (!item) return true
    if (item.kind === 'enum') return false
    if (!settled.has(item.name)) {
      settled.set(item.name, false)
      settled.set(
        item.name,
        item.fields.every((field) => empties(type(field.type)))
      )
    }
    return settled.get(item.name)!
  }

  // Each document whose type is its own is found by that type, so what is read and as what cannot disagree.
  const contract = every.find((item) => item.name === 'Contract')
  if (contract?.kind !== 'struct') throw new Error('quicktype wrote no type for the contract')
  const documents = contract.fields.map((field) => ({
    name: field.json,
    type: /^Option<(\w+)>$/.exec(field.type)?.[1] ?? '',
  }))
  const owned = documents.filter(
    ({ type: name }) => kinds.has(name) && documents.filter((other) => other.type === name).length === 1
  )
  const owners = owned.map(({ name, type: owner }) => `    ${owner} = ${JSON.stringify(name)},\n`).join('')

  const enums: string[] = []
  const structs: string[] = []
  const named: string[] = []
  for (const item of items) {
    if (item.kind === 'enum') {
      const variants = item.variants
        .map((one) => `        ${one.name} = ${JSON.stringify(one.json)},\n`)
        .join('')
      enums.push(`${comment('    ', unmarked(item.doc).doc)}    pub enum ${item.name} {\n${variants}    }\n`)
      continue
    }
    const fields = item.fields.map((field) => {
      const marks = unmarked(field.doc)
      const name = fieldName(field.json)
      let written = type(field.type)
      const attributes: string[] = []
      // serde's own camelCase of the field's name.
      if (renamed('camelCase', name.replace(/^r#/, '')) !== field.json)
        attributes.push(`rename = ${JSON.stringify(field.json)}`)
      const optional = /^Option<(.+)>$/.exec(written)
      if (optional && marks.nullable && !always(item.name, field.json)) {
        written = `Nullable<${optional[1]}>`
        attributes.push('skip_serializing_if = "Nullable::is_absent"')
      } else if (optional && !marks.nulls) attributes.push('skip_serializing_if = "Option::is_none"')
      return { doc: marks.doc, name, type: written, attributes, empty: empties(written) }
    })
    const needed = fields.filter((field) => !field.empty)
    const derived = `Clone, Debug, ${needed.length ? '' : 'Default, '}PartialEq, Serialize, Deserialize`
    // A field that is missing is empty: for the whole struct when each one has an empty value.
    if (needed.length) for (const field of fields) if (field.empty) field.attributes.push('default')
    const naming = `rename_all = "camelCase", remote = "Self"${needed.length ? '' : ', default'}`
    let text = `${comment('', unmarked(item.doc).doc)}#[derive(${derived})]\n#[serde(${naming})]\npub struct ${item.name} {\n`
    for (const field of fields)
      text +=
        comment('    ', field.doc) +
        (field.attributes.length ? `    #[serde(${field.attributes.join(', ')})]\n` : '') +
        `    pub ${field.name}: ${field.type},\n`
    text += '}\n'
    if (needed.length) {
      const parameters = needed.map((field) => `${field.name}: ${field.type}`).join(', ')
      const members = fields
        .map((field) => (field.empty ? `${field.name}: Default::default()` : field.name))
        .join(', ')
      text += `\nimpl ${item.name} {\n    /// The value with these fields, which have no empty value, and every other one empty.\n    pub fn new(${parameters}) -> ${item.name} {\n        ${item.name} { ${members} }\n    }\n}\n`
    }
    structs.push(text)
    named.push(item.name)
  }
  const body = structs.join('\n')
  const used = (names: string[]) => names.filter((name) => new RegExp(`\\b${name}\\b`).test(body))
  const shared = used(['Nullable', 'Record'])
  return (
    '// Code generated by `bun run contracts` from contracts/; DO NOT EDIT.\n\n' +
    (used(['Value']).length ? 'use jsjson::Value;\n' : '') +
    (shared.length ? `use schemaset::{${shared.join(', ')}};\n` : '') +
    'use serde::{Deserialize, Serialize};\n\n' +
    body +
    `\nschemaset::once! {\n${named.map((name) => `    ${name},\n`).join('')}}\n` +
    `\nschemaset::documents! {\n${owners}}\n` +
    `\nschemaset::text_enum! {\n${enums.join('\n')}}\n`
  )
}

/** The Rust source that embeds a set of JSON files: each one's name without its suffix, and its text. */
export function rustDocuments(
  name: string,
  about: string,
  directory: string,
  files: Iterable<string>
): string {
  const entries = [...files]
    .sort()
    .map(
      (file) =>
        `    (${JSON.stringify(file.replace(/\.json$/, ''))}, include_str!("../${directory}/${file}")),\n`
    )
  return rustfmt(
    '// Code generated by `bun run contracts` from contracts/; DO NOT EDIT.\n\n' +
      `/// ${about}\npub static ${name}: &[(&str, &str)] = &[\n${entries.join('')}];\n`
  )
}
