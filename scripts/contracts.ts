// The language-neutral contracts between Milo's components. Each contract is a set of JSON Schema documents:
// written by hand where the documents are the contract's source, otherwise generated from the schemas that
// define it today. The Go server embeds a copy to validate what crosses the boundary and gets its types
// generated from the same documents; a contract whose source is its documents also gets the TypeScript types the
// console reads it with. `pnpm contracts` rewrites every generated file; `pnpm contracts
// --check` fails when a committed one differs from what the current sources generate.
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, posix, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import * as prettier from 'prettier'
import ts from 'typescript'
import * as TJS from 'typescript-json-schema'
import { z } from 'zod'
import * as core from '@milo/core'
import * as runtime from '../packages/runner/src/remote-contract.js'

const root = fileURLToPath(new URL('..', import.meta.url))

/**
 * Every contract: its JSON Schema documents by path within the contract, the Go package that reads it, and the
 * schemas a model answers in, which are written as the model receives them. A contract whose documents are
 * its source (`source`) is read from `contracts/` and never written there; its TypeScript types are generated
 * into `typescript`.
 */
const CONTRACTS: Record<
  string,
  {
    documents: () => Map<string, string>
    goPackage: string
    answers?: () => Map<string, z.ZodType>
    source?: boolean
    typescript?: { types: string }
  }
> = {
  runtime: {
    documents: () => schemaFiles(runtime as Record<string, unknown>),
    goPackage: 'server/internal/contract/runtime',
    answers: runtime.modelAnswerSchemas,
  },
  store: {
    documents: storeFiles,
    goPackage: 'server/internal/contract/store',
  },
  'http/auth': {
    documents: () => sourceFiles('contracts/http/auth'),
    goPackage: 'server/internal/contract/httpauth',
    source: true,
    typescript: { types: 'packages/core/src/contracts/http-auth.ts' },
  },
}

/**
 * The TypeScript module of each generated contract's types, by contract: a document a source contract
 * references there is typed by the type of its name in that module rather than generated again.
 */
const TYPESCRIPT_SOURCES: Record<string, string> = { store: 'packages/core/src/model.ts' }

/** The hand-written documents of a contract whose documents are its source, by path within the contract. */
function sourceFiles(directory: string): Map<string, string> {
  const files = new Map<string, string>()
  const walk = (relative: string) => {
    for (const entry of readdirSync(join(root, directory, relative), { withFileTypes: true }).sort((a, b) =>
      a.name.localeCompare(b.name)
    )) {
      const path = relative ? `${relative}/${entry.name}` : entry.name
      if (entry.isDirectory()) walk(path)
      else if (entry.name.endsWith('.json'))
        files.set(path, readFileSync(join(root, directory, path), 'utf8'))
    }
  }
  walk('')
  return files
}

/** Shared schemas a contract may reference, each written once under its own name. */
const SHARED: Record<string, unknown> = core

/**
 * The metadata keywords that carry a refinement into a document: the JSON Schema form of its rule (a pattern
 * goes in `allOf`, so it never replaces the schema's own), or `x-milo-rules`, the names of rules JSON Schema
 * cannot state, which every language implements in code under that name.
 */
const RULE_KEYWORDS: readonly string[] = core.CONTRACT_RULE_KEYWORDS

/** Whether a schema's metadata states the contract form of its refinements. */
const statesRule = (schema: z.core.$ZodType) => {
  const meta = z.globalRegistry.get(schema as z.ZodType) as Record<string, unknown> | undefined
  return RULE_KEYWORDS.some((keyword) => meta && keyword in meta)
}

/** Whether a zod schema has a refinement, which its JSON Schema form would otherwise drop silently. */
const refined = (schema: z.core.$ZodType) =>
  (schema._zod.def.checks ?? []).some((check) => check._zod.def.check === 'custom')

/** The JSON Schema documents of one contract, by file name: one per named schema, sharing parts by `$ref`. */
export function schemaFiles(module: Record<string, unknown>): Map<string, string> {
  const named = new Map<z.ZodType, string>()
  for (const source of [SHARED, module])
    for (const [name, value] of Object.entries(source).sort(([a], [b]) => a.localeCompare(b)))
      if (value instanceof z.ZodType && name.endsWith('Schema') && !named.has(value))
        named.set(value, name.replace(/Schema$/, ''))
  // The documents are named in the global registry, which also holds the schemas' metadata (a rule's contract
  // form), so the generated documents carry both.
  for (const [schema, id] of named) z.globalRegistry.add(schema, { ...z.globalRegistry.get(schema), id })
  const expressed = new Set<z.core.$ZodType>()
  const unexpressed = new Map<z.core.$ZodType, (string | number)[]>()
  const { schemas } = z.toJSONSchema(z.globalRegistry, {
    io: 'input',
    unrepresentable: 'throw',
    uri: (id) => `${id}.json`,
    override: ({ zodSchema, path }) => {
      if (statesRule(zodSchema)) expressed.add(zodSchema)
      else if (refined(zodSchema)) unexpressed.set(zodSchema, path)
    },
  })
  // `.meta()` returns a copy whose parent is the refined schema, so a refinement is expressed when it or a copy
  // of it carries the contract form.
  const parents = new Set<z.core.$ZodType>()
  for (const schema of expressed)
    for (let parent = schema._zod.parent; parent; parent = parent._zod.parent) parents.add(parent)
  for (const [schema, path] of unexpressed)
    if (!parents.has(schema))
      throw new Error(
        `A refinement at ${path.join('/') || '(root)'} has no contract form: give it the JSON Schema form ` +
          'of its rule, or name the rule in x-milo-rules, with .meta()'
      )
  const files = new Map<string, string>()
  for (const id of Object.keys(schemas).sort())
    files.set(`${id}.json`, JSON.stringify(schemas[id], null, 2) + '\n')
  return files
}

/**
 * The canonical store's records: the TypeScript map of every record kind to the entity type its documents hold.
 * These types stay the source of the store contract until its source moves to its documents.
 */
const STORE = {
  tsconfig: 'packages/core/tsconfig.json',
  file: 'packages/core/src/model.ts',
  type: 'EntityMap',
}

/** The directory, within the store contract, of the named types the record kinds share. */
const STORE_DEFINITIONS = 'definitions'

/** TypeScript's utility types, whose definitions are named after their arguments rather than a declaration. */
const UTILITY_TYPE =
  /^(?:Exclude|Extract|Omit|Pick|Partial|Required|Readonly|Record|NonNullable|ReturnType|Awaited)(?:_\d+)?$/

type JsonSchema = Record<string, unknown>

/**
 * The name a generated definition is written under: its declared type name, without the module path the
 * generator qualifies it with, which differs between checkouts. A utility type or a type literal has no name of
 * its own (null): it is written where it is used, and the Go type takes its name from that place.
 */
function declaredName(definition: string): string | null {
  const name = definition.replace(/^import\(.*\)\.(?=[A-Za-z_$][\w$]*$)/, '')
  return /^[A-Za-z_$][\w$]*$/.test(name) && !UTILITY_TYPE.test(name) ? name : null
}

/**
 * The JSON Schema documents of the store contract, by path: one per record kind, and one per named type they
 * share under `definitions/`, referenced by `$ref`. The generator reads the TypeScript types with the type
 * checker: every property is required unless optional, no other property is allowed, and null is a value only
 * where the type allows it.
 */
export function storeFiles(): Map<string, string> {
  const config = ts.getParsedCommandLineOfConfigFile(
    join(root, STORE.tsconfig),
    {},
    {
      ...ts.sys,
      onUnRecoverableConfigFileDiagnostic: (diagnostic) => {
        throw new Error(ts.flattenDiagnosticMessageText(diagnostic.messageText, '\n'))
      },
    }
  )
  if (!config) throw new Error(`${STORE.tsconfig} cannot be read`)
  const program = ts.createProgram([join(root, STORE.file)], {
    ...config.options,
    noEmit: true,
    composite: false,
    declaration: false,
    sourceMap: false,
  })
  const generator = TJS.buildGenerator(program, {
    required: true,
    noExtraProps: true,
    strictNullChecks: true,
  })
  if (!generator) throw new Error(`The store contract cannot be generated from ${STORE.file}`)
  // The generator reads an index signature only where a type declares one, so an object a mapped type keys by
  // any string (`Record<string, V>`) would allow no property at all; its values' type is read from the checker.
  const checker = program.getTypeChecker()
  const internals = generator as unknown as {
    getClassDefinition(type: ts.Type, definition: JsonSchema): JsonSchema
    getTypeDefinition(type: ts.Type, asRef?: boolean, unionModifier?: string): JsonSchema
  }
  const classDefinition = internals.getClassDefinition.bind(generator)
  internals.getClassDefinition = (type, definition) => {
    const shaped = classDefinition(type, definition)
    const index = checker.getIndexInfoOfType(type, ts.IndexKind.String)
    if (index && typeof shaped.additionalProperties !== 'object')
      shaped.additionalProperties = internals.getTypeDefinition.call(
        generator,
        index.type,
        undefined,
        'anyOf'
      )
    return shaped
  }
  const generated = generator.getSchemaForSymbol(STORE.type)
  const raw = (generated.definitions ?? {}) as Record<string, JsonSchema>
  const target = (ref: string) => decodeURIComponent(ref.slice('#/definitions/'.length))
  // Each named type once: the generator may define one type under two module paths, never two types under one
  // name, which the documents could not tell apart.
  const names = new Map<string, string>()
  for (const definition of Object.keys(raw)) {
    const name = declaredName(definition)
    if (!name) continue
    const base = /^(.*)_\d+$/.exec(name)?.[1]
    if (base && Object.keys(raw).some((other) => declaredName(other) === base))
      throw new Error(`Two store types are named ${base}; rename one`)
    names.set(definition, name)
  }
  /** A schema with every reference to a named type pointing at its document and every other one written in place. */
  const written = (node: unknown, prefix: string, inlining: string[]): unknown => {
    if (Array.isArray(node)) return node.map((item) => written(item, prefix, inlining))
    if (!node || typeof node !== 'object') return node
    const { $ref, ...rest } = node as JsonSchema
    const siblings = Object.fromEntries(
      Object.entries(rest).map(([key, value]) => [
        key,
        key === 'properties' && value && typeof value === 'object'
          ? Object.fromEntries(
              Object.entries(value).map(([name, child]) => [name, written(child, prefix, inlining)])
            )
          : written(value, prefix, inlining),
      ])
    )
    if (typeof $ref !== 'string') return siblings
    if (!$ref.startsWith('#/definitions/')) throw new Error(`Unexpected reference ${$ref}`)
    const definition = target($ref)
    const name = names.get(definition)
    if (name) return { $ref: `${prefix}${name}.json`, ...siblings }
    if (inlining.includes(definition))
      throw new Error(`The unnamed store type ${definition} refers to itself`)
    const body = written(raw[definition], prefix, [...inlining, definition]) as JsonSchema
    // A description where it is used says more than the type's own.
    return { ...body, ...siblings }
  }
  const document = (id: string, schema: unknown) =>
    JSON.stringify(
      { $schema: 'https://json-schema.org/draft/2020-12/schema', $id: id, ...(schema as JsonSchema) },
      null,
      2
    ) + '\n'
  const files = new Map<string, string>()
  const kinds = (generated.properties ?? {}) as Record<string, unknown>
  for (const kind of Object.keys(kinds).sort()) {
    if (kind === STORE_DEFINITIONS) throw new Error(`A record kind cannot be named ${STORE_DEFINITIONS}`)
    files.set(`${kind}.json`, document(`${kind}.json`, written(kinds[kind], `${STORE_DEFINITIONS}/`, [])))
  }
  const shared = new Map<string, string>()
  for (const [definition, name] of names) {
    const text = document(`${name}.json`, written(raw[definition], '', [definition]))
    if (shared.has(name) && shared.get(name) !== text)
      throw new Error(`Two different store types are named ${name}; rename one`)
    shared.set(name, text)
  }
  for (const name of [...shared.keys()].sort())
    files.set(`${STORE_DEFINITIONS}/${name}.json`, shared.get(name)!)
  return files
}

/**
 * The mark of a property that may be absent and may be null, written into its description for the type
 * generator: the comment it writes above the Go field carries it to the rewrite that types the field as a
 * Nullable (see withNullables), whatever name the generator gives the field's struct.
 */
const NULLABLE_MARK = 'milo-contract-nullable'

function markNullable(property: Record<string, unknown>) {
  const description = typeof property.description === 'string' ? property.description : ''
  if (!description.includes(NULLABLE_MARK))
    property.description = description ? `${description}\n${NULLABLE_MARK}` : NULLABLE_MARK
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
 * A schema as the type generator reads it. Every object and enum gets a title from where it sits (its document's
 * name, then property names, singular for array items), so each Go type is named after its place in the contract
 * rather than after the generator's guesses. A constant that is not a string becomes its value's type, since the
 * generator types only string constants. The embedded copy the server validates with keeps the schema as is.
 */
function typeShape(node: unknown, title: string): unknown {
  if (Array.isArray(node)) return node.map((item, index) => typeShape(item, `${title}${index}`))
  if (!node || typeof node !== 'object') return node
  const source = node as Record<string, unknown>
  const shaped: Record<string, unknown> = {}
  for (const [key, value] of Object.entries(source)) {
    // Rules constrain values, not their shape; the type generator reads only the shape.
    if (['x-milo-rules', 'if', 'then', 'else', 'not'].includes(key)) continue
    if (key === 'properties' && value && typeof value === 'object')
      shaped[key] = Object.fromEntries(
        Object.entries(value).map(([name, child]) => [name, typeShape(child, title + pascal(name))])
      )
    else if (key === 'items') shaped[key] = typeShape(value, singular(title))
    else if (key === 'additionalProperties' && value && typeof value === 'object')
      shaped[key] = typeShape(value, `${title}Value`)
    else if ((key === 'anyOf' || key === 'oneOf') && Array.isArray(value))
      // The variants of a union become one Go type named after the union's place.
      shaped[key] = value.map((variant) => typeShape(variant, title))
    else if (key === '$defs' && value && typeof value === 'object')
      shaped[key] = Object.fromEntries(
        Object.entries(value).map(([name, child]) => [name, typeShape(child, pascal(name))])
      )
    else shaped[key] = typeShape(value, title)
  }
  // A property that may be absent and may be null keeps the difference in Go: the generated field becomes a
  // Nullable, which writes nothing when absent and null when null (see nullable.go).
  if (shaped.properties && typeof shaped.properties === 'object') {
    const required = new Set((shaped.required as string[]) ?? [])
    for (const [name, property] of Object.entries(
      shaped.properties as Record<string, Record<string, unknown>>
    ))
      if (!required.has(name) && allowsNull(property)) markNullable(property)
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
let definitions: Record<string, Record<string, unknown>> = {}

/** Whether a schema accepts null: its type includes null, one of its alternatives is null, or what it references. */
function allowsNull(schema: Record<string, unknown> | undefined): boolean {
  if (!schema) return false
  if (typeof schema.$ref === 'string' && schema.$ref.startsWith('#/$defs/'))
    return allowsNull(definitions[schema.$ref.slice('#/$defs/'.length)])
  if (schema.type === 'null' || (Array.isArray(schema.type) && schema.type.includes('null'))) return true
  return ['anyOf', 'oneOf'].some(
    (key) =>
      Array.isArray(schema[key]) &&
      (schema[key] as Record<string, unknown>[]).some((option) => allowsNull(option))
  )
}

/**
 * The variants of a union become one Go struct, so a property one variant requires and lets be null while
 * another has none of may also be absent there: it is a Nullable too. Variants are followed through references.
 */
function markUnionNullables(node: unknown, shaped: Record<string, Record<string, unknown>>) {
  if (Array.isArray(node)) return node.forEach((item) => markUnionNullables(item, shaped))
  if (!node || typeof node !== 'object') return
  const schema = node as Record<string, unknown>
  for (const key of ['anyOf', 'oneOf'])
    if (Array.isArray(schema[key])) {
      const resolve = (variant: Record<string, unknown>): Record<string, unknown> =>
        typeof variant.$ref === 'string' && variant.$ref.startsWith('#/$defs/')
          ? resolve(shaped[variant.$ref.slice('#/$defs/'.length)] ?? {})
          : variant
      const variants = (schema[key] as Record<string, unknown>[])
        .map(resolve)
        .filter((variant) => variant.properties && typeof variant.properties === 'object')
      const properties = (variant: Record<string, unknown>) =>
        variant.properties as Record<string, Record<string, unknown>>
      const names = new Set(variants.flatMap((variant) => Object.keys(properties(variant))))
      for (const name of names) {
        const nullable = variants.some((variant) => allowsNull(properties(variant)[name]))
        const sometimesAbsent = variants.some(
          (variant) => !((variant.required as string[] | undefined) ?? []).includes(name)
        )
        if (nullable && sometimesAbsent)
          for (const variant of variants)
            if (allowsNull(properties(variant)[name])) markNullable(properties(variant)[name]!)
      }
    }
  for (const value of Object.values(schema)) markUnionNullables(value, shaped)
}

/**
 * The generated Go with every optional field marked nullable typed as a Nullable of its value, and the marks
 * taken out of the comments.
 */
function withNullables(go: string): string {
  const lines: string[] = []
  let marked = false
  for (const line of go.split('\n')) {
    if (/^\s*\/\//.test(line) && line.includes(NULLABLE_MARK)) {
      const rest = line.replace(new RegExp(`\\s*${NULLABLE_MARK}`), '')
      if (!/^\s*\/\/\s*$/.test(rest)) lines.push(rest)
      marked = true
      continue
    }
    if (marked && !/^\s*\/\//.test(line)) {
      marked = false
      lines.push(
        line.replace(
          /^(\t\w+\s+)(\S+)(\s+)`json:"([^",]+),omitempty"`$/,
          (_line: string, field: string, type: string, space: string, json: string) =>
            `${field}Nullable[${type.startsWith('*') ? type.slice(1) : type}]${space}\`json:"${json},omitzero"\``
        )
      )
      continue
    }
    lines.push(line)
  }
  return lines.join('\n')
}

/**
 * A contract's documents as one schema the type generator reads: every document under `$defs` by its file name,
 * with references between documents pointing into `$defs`, so a schema several documents reference is one Go
 * type. The documents at the contract's top level are its properties.
 */
function bundled(
  files: Map<string, string>,
  top: string[] = [...files.keys()].filter((file) => !file.includes('/'))
): JsonSchema {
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

/** The Go types of a contract, generated from its documents and formatted as Go formats them. */
function goTypes(files: Map<string, string>, goPackage: string, top?: string[]): string {
  const directory = mkdtempSync(join(tmpdir(), 'milo-contracts-'))
  try {
    const bundle = bundled(files, top)
    const input = join(directory, 'contract.json')
    writeFileSync(input, JSON.stringify(bundle))
    const output = join(directory, 'types.go')
    execFileSync(
      join(root, 'node_modules/.bin/quicktype'),
      [
        '--lang',
        'go',
        '--src-lang',
        'schema',
        '--package',
        goPackage.split('/').at(-1)!,
        '--just-types-and-package',
        '--omit-empty',
        '--top-level',
        'Contract',
        '-o',
        output,
        input,
      ],
      { stdio: ['ignore', 'ignore', 'inherit'] }
    )
    const header = '// Code generated by `pnpm contracts` from contracts/; DO NOT EDIT.\n\n'
    return execFileSync('gofmt', [], {
      // An optional field is left out only when it is unset: omitzero writes an empty list or map that is set,
      // which a variant of a union may require, where omitempty would drop it.
      // A record keeps its keys in the order the JSON states them, which a Go map would lose (see record.go).
      input:
        header +
        withNullables(readFileSync(output, 'utf8'))
          .replaceAll(',omitempty"`', ',omitzero"`')
          .replace(/map\[string\]([A-Za-z0-9_.*[\]]+)/g, 'Record[$1]'),
      encoding: 'utf8',
    })
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
}

/** The documents a JSON Schema document references, by path relative to its own. */
function references(text: string): string[] {
  const found: string[] = []
  const visit = (node: unknown): void => {
    if (Array.isArray(node)) return node.forEach(visit)
    if (!node || typeof node !== 'object') return
    for (const [key, value] of Object.entries(node))
      if (key === '$ref' && typeof value === 'string') {
        if (!value.startsWith('#')) found.push(value.split('#')[0]!)
      } else visit(value)
  }
  visit(JSON.parse(text))
  return found
}

/**
 * A contract's documents with every document of another contract they reference, directly or through another,
 * by path under `contracts/`.
 */
function withReferences(
  name: string,
  files: Map<string, string>,
  every: Map<string, string>
): Map<string, string> {
  const closure = new Map<string, string>()
  const pending = [...files].map(([file, text]) => [posix.join(name, file), text] as const)
  while (pending.length) {
    const [path, text] = pending.pop()!
    if (closure.has(path)) continue
    closure.set(path, text)
    for (const reference of references(text)) {
      const target = posix.join(posix.dirname(path), reference)
      const referenced = every.get(target)
      if (referenced === undefined)
        throw new Error(`contracts/${path} refers to the missing document ${reference}`)
      pending.push([target, referenced])
    }
  }
  return new Map([...closure].sort(([a], [b]) => a.localeCompare(b)))
}

/** A generated TypeScript file, formatted as the repository formats it. */
async function formatted(path: string, text: string): Promise<string> {
  const options = await prettier.resolveConfig(join(root, path))
  return await prettier.format(text, { ...options, filepath: join(root, path) })
}

/**
 * The TypeScript types of a contract, generated from its documents (`top` are the contract's own, each a type
 * named after it), and the contract's type: every own document by name, typed as its instances. A document of
 * another contract is typed by the type of its name in that contract's TypeScript source, imported rather than
 * generated again.
 */
async function typescriptTypes(
  name: string,
  files: Map<string, string>,
  top: string[],
  path: string
): Promise<string> {
  const contract = `${pascal(name)}Contract`
  const directory = mkdtempSync(join(tmpdir(), 'milo-contracts-'))
  try {
    const input = join(directory, 'contract.json')
    // The contract's type has every document, and nothing else.
    const bundle = bundled(files, top)
    writeFileSync(
      input,
      JSON.stringify({
        ...bundle,
        description: `Every document of the ${name} contract by name, typed as its instances.`,
        required: Object.keys(bundle.properties as JsonSchema),
        additionalProperties: false,
      })
    )
    const output = join(directory, 'types.ts')
    execFileSync(
      join(root, 'node_modules/.bin/quicktype'),
      [
        '--lang',
        'typescript',
        '--src-lang',
        'schema',
        '--just-types',
        '--prefer-unions',
        '--acronym-style',
        'original',
        '--top-level',
        contract,
        '-o',
        output,
        input,
      ],
      { stdio: ['ignore', 'ignore', 'inherit'] }
    )
    // One declaration, with the comment above it, per paragraph.
    const declarations = new Map<string, string>()
    for (const block of readFileSync(output, 'utf8')
      .trim()
      .split(/\n\s*\n/)) {
      const declared = /^export (?:interface|type|enum) (\w+)/m.exec(block)?.[1]
      if (!declared) throw new Error(`Unexpected generated TypeScript: ${block.slice(0, 80)}`)
      // A value the contract leaves open is unknown to the code reading it.
      declarations.set(declared, block.replace(/: any\b/g, ': unknown'))
    }
    const own = new Set([contract, ...top.map((file) => pascal(posix.basename(file, '.json')))])
    const imports = new Map<string, string[]>()
    for (const file of files.keys()) {
      if (top.includes(file)) continue
      const source = Object.keys(TYPESCRIPT_SOURCES).find((other) => file.startsWith(`${other}/`))
      if (!source) throw new Error(`contracts/${file} has no TypeScript source to type it`)
      const type = posix.basename(file, '.json')
      if (!declarations.delete(type)) throw new Error(`contracts/${file} is not typed as ${type}`)
      const module = posix.relative(posix.dirname(path), TYPESCRIPT_SOURCES[source]!).replace(/\.ts$/, '.js')
      imports.set(module, [...(imports.get(module) ?? []), type])
    }
    // The types only another contract's documents used go with them.
    for (let removed = true; removed;) {
      removed = false
      for (const type of declarations.keys()) {
        const used = [...declarations].some(
          ([other, text]) => other !== type && new RegExp(`\\b${type}\\b`).test(text)
        )
        if (!used && !own.has(type)) {
          declarations.delete(type)
          removed = true
        }
      }
    }
    const header =
      `// Code generated by \`pnpm contracts\` from contracts/${name}; DO NOT EDIT.\n` +
      [...imports]
        .sort(([a], [b]) => a.localeCompare(b))
        .map(([module, names]) => `import type { ${names.sort().join(', ')} } from '${module}'\n`)
        .join('')
    return await formatted(path, `${header}\n${[...declarations.values()].join('\n\n')}\n`)
  } finally {
    rmSync(directory, { recursive: true, force: true })
  }
}

/** Every generated file of every contract, by repository path. */
export async function generatedFiles(): Promise<Map<string, string>> {
  const files = new Map<string, string>()
  // The answers first: generating the documents names their schemas in zod's registry, which would turn the
  // answers' shared parts into references.
  for (const [name, { goPackage, answers }] of Object.entries(CONTRACTS))
    for (const [answer, schema] of answers?.() ?? []) {
      const text = JSON.stringify(core.modelAnswerSchema(schema), null, 2) + '\n'
      files.set(`contracts/${name}/answers/${answer}.json`, text)
      files.set(`${goPackage}/answers/${answer}.json`, text)
    }
  const documents = new Map(Object.entries(CONTRACTS).map(([name, { documents }]) => [name, documents()]))
  const every = new Map(
    [...documents].flatMap(([name, schemas]) =>
      [...schemas].map(([file, text]) => [posix.join(name, file), text] as const)
    )
  )
  for (const [name, { goPackage, source, typescript }] of Object.entries(CONTRACTS)) {
    const schemas = documents.get(name)!
    if (!source) for (const [file, text] of schemas) files.set(`contracts/${name}/${file}`, text)
    const closure = withReferences(name, schemas, every)
    const top = [...schemas.keys()].filter((file) => !file.includes('/')).map((file) => `${name}/${file}`)
    if (closure.size === schemas.size) {
      for (const [file, text] of schemas) files.set(`${goPackage}/schema/${file}`, text)
      files.set(`${goPackage}/types.go`, goTypes(schemas, goPackage))
    } else {
      // A contract referencing another is embedded with the documents it references, each at its path under
      // contracts/, so the references between them read as they do there.
      for (const [file, text] of closure) files.set(`${goPackage}/schema/${file}`, text)
      files.set(`${goPackage}/types.go`, goTypes(closure, goPackage, top))
    }
    if (typescript) files.set(typescript.types, await typescriptTypes(name, closure, top, typescript.types))
  }
  return files
}

/** Generated files present on disk that the current schemas no longer generate. */
function leftovers(files: Map<string, string>): string[] {
  const directories = new Set(
    [...files.keys()].filter((path) => path.endsWith('.json')).map((path) => dirname(path))
  )
  const extra: string[] = []
  for (const directory of directories) {
    let names: string[] = []
    try {
      names = readdirSync(join(root, directory))
    } catch {
      continue
    }
    for (const name of names)
      if (name.endsWith('.json') && !files.has(`${directory}/${name}`)) extra.push(`${directory}/${name}`)
  }
  return extra
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const check = process.argv.includes('--check')
  const files = await generatedFiles()
  const stale: string[] = []
  for (const [path, text] of files) {
    let current: string | null = null
    try {
      current = readFileSync(join(root, path), 'utf8')
    } catch {
      // A new generated file.
    }
    if (current === text) continue
    stale.push(path)
    if (!check) {
      mkdirSync(dirname(join(root, path)), { recursive: true })
      writeFileSync(join(root, path), text)
    }
  }
  for (const path of leftovers(files)) {
    stale.push(path)
    if (!check) rmSync(join(root, path))
  }
  if (check && stale.length) {
    process.stderr.write(`Generated contract files differ; run pnpm contracts:\n${stale.join('\n')}\n`)
    process.exitCode = 1
  } else
    process.stdout.write(
      stale.length ? `wrote ${stale.length} contract files\n` : 'contracts are up to date\n'
    )
}
