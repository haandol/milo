// The language-neutral contracts between Milo's components. Each contract is a set of JSON Schema documents:
// written by hand where the documents are the contract's source, otherwise generated from the schemas that
// define it. The server embeds a copy to validate what crosses the boundary and gets its types generated
// from the same documents (contracts-rust.ts). `bun run contracts` rewrites every generated file; `bun run
// contracts --check` fails when a committed one differs from what the current sources generate.
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, join, posix, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import ts from 'typescript'
import * as TJS from 'typescript-json-schema'
import { z } from 'zod'
import * as core from '@milo/core'
import * as runtime from '../packages/runner/src/remote-contract.js'
import { rustDocuments, rustTypes } from './contracts-rust.js'

const root = fileURLToPath(new URL('..', import.meta.url))

/**
 * Every contract: its JSON Schema documents by path within the contract, the crate that reads it, and the
 * schemas a model answers in, which are written as the model receives them. A contract whose documents are
 * its source (`source`) is read from `contracts/` and never written there.
 */
const CONTRACTS: Record<
  string,
  {
    documents: () => Map<string, string>
    crate: string
    answers?: () => Map<string, z.ZodType>
    source?: boolean
  }
> = {
  runtime: {
    documents: () => schemaFiles(runtime as Record<string, unknown>),
    crate: 'server/crates/cruntime',
    answers: runtime.modelAnswerSchemas,
  },
  store: {
    documents: storeFiles,
    crate: 'server/crates/cstore',
  },
  'http/auth': {
    documents: () => sourceFiles('contracts/http/auth'),
    crate: 'server/crates/chttp',
    source: true,
  },
}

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
 * These types are the source of the store contract.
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
 * its own (null): it is written where it is used, and its Rust type takes its name from that place.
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

/** The Rust sources generated into a crate's `src/`. */
const SOURCES = ['answer_documents.rs', 'documents.rs', 'types.rs']

/** Every generated file of every contract, by repository path. */
function generatedFiles(): Map<string, string> {
  const files = new Map<string, string>()
  // The answers first: generating the documents names their schemas in zod's registry, which would turn the
  // answers' shared parts into references.
  for (const [name, { crate, answers }] of Object.entries(CONTRACTS)) {
    if (!answers) continue
    const names: string[] = []
    for (const [answer, schema] of answers()) {
      const text = JSON.stringify(core.modelAnswerSchema(schema), null, 2) + '\n'
      files.set(`contracts/${name}/answers/${answer}.json`, text)
      files.set(`${crate}/answers/${answer}.json`, text)
      names.push(`${answer}.json`)
    }
    files.set(
      `${crate}/src/answer_documents.rs`,
      rustDocuments('ANSWERS', 'The schemas a model answers in, by name.', 'answers', names)
    )
  }
  const documents = new Map(Object.entries(CONTRACTS).map(([name, { documents }]) => [name, documents()]))
  const every = new Map(
    [...documents].flatMap(([name, schemas]) =>
      [...schemas].map(([file, text]) => [posix.join(name, file), text] as const)
    )
  )
  for (const [name, { crate, source }] of Object.entries(CONTRACTS)) {
    const schemas = documents.get(name)!
    if (!source) for (const [file, text] of schemas) files.set(`contracts/${name}/${file}`, text)
    // A contract referencing another is embedded with the documents it references, each at its path under
    // contracts/, so the references between them read as they do there.
    const closure = withReferences(name, schemas, every)
    const alone = closure.size === schemas.size
    const embedded = alone ? schemas : closure
    for (const [file, text] of embedded) files.set(`${crate}/schema/${file}`, text)
    files.set(
      `${crate}/src/documents.rs`,
      rustDocuments('DOCUMENTS', "The contract's documents, by name.", 'schema', embedded.keys())
    )
    const top = [...schemas.keys()].filter((file) => !file.includes('/'))
    files.set(
      `${crate}/src/types.rs`,
      rustTypes(embedded, alone ? top : top.map((file) => `${name}/${file}`))
    )
  }
  return files
}

/** The files below `directory` that only this generator writes. */
function presentFiles(directory: string): string[] {
  return Object.entries(CONTRACTS).flatMap(([name, { crate, source }]) => {
    const documents = [`${crate}/schema`, `${crate}/answers`, ...(source ? [] : [`contracts/${name}`])]
      .filter((place) => existsSync(join(directory, place)))
      .flatMap((place) =>
        readdirSync(join(directory, place), { recursive: true, encoding: 'utf8' })
          .filter((file) => file.endsWith('.json'))
          .map((file) => `${place}/${file}`)
      )
    const sources = SOURCES.map((file) => `${crate}/src/${file}`)
    return [...documents, ...sources.filter((path) => existsSync(join(directory, path)))]
  })
}

/**
 * The paths below `directory` that are not as `files` has them: changed, missing, or there though no contract
 * generates them.
 */
export function staleFiles(files: Map<string, string>, directory: string): string[] {
  const differs = ([path, text]: [string, string]) => {
    const file = join(directory, path)
    return !existsSync(file) || readFileSync(file, 'utf8') !== text
  }
  return [
    ...[...files].filter(differs).map(([path]) => path),
    ...presentFiles(directory).filter((path) => !files.has(path)),
  ]
}

/** Writes the stale files below `directory` as `files` has them, and removes those it has not. */
export function writeFiles(files: Map<string, string>, stale: string[], directory: string): void {
  for (const path of stale) {
    const file = join(directory, path)
    const text = files.get(path)
    if (text === undefined) {
      rmSync(file)
      continue
    }
    mkdirSync(dirname(file), { recursive: true })
    writeFileSync(file, text)
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const files = generatedFiles()
  const stale = staleFiles(files, root)
  if (process.argv.includes('--check') && stale.length) {
    process.stderr.write(`Generated contract files differ; use bun run contracts:\n${stale.join('\n')}\n`)
    process.exitCode = 1
  } else {
    writeFiles(files, stale, root)
    process.stdout.write(
      stale.length ? `wrote ${stale.length} contract files\n` : 'contracts are up to date\n'
    )
  }
}
