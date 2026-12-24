import { spawnSync } from 'node:child_process'
import type { FactoryAdjustment, FactoryGoal } from '@milo/core'
import { goBinary } from './go-server.js'

/** A factory definition as the server's definition parser reads it, or the problems that refuse it. */
export type ParsedDefinition =
  | { definition: Record<string, unknown>; body: string; ignored: string[]; adjusted: FactoryAdjustment[] }
  | { problems: string[] }

const CHECKER_PACKAGE = './cmd/contract-check'

/** Builds the definition parser for this test process, so a test's own timeout never includes the build. */
export function buildDefinitionParser(): void {
  goBinary(CHECKER_PACKAGE)
}

/** Reads a factory definition's text for `goal` with the Go server's definition parser. */
export function parseFactoryDefinition(text: string, goal: FactoryGoal = 'product'): ParsedDefinition {
  const result = spawnSync(goBinary(CHECKER_PACKAGE), ['-contract', 'definition'], {
    input: JSON.stringify({ name: goal, value: text }) + '\n',
    encoding: 'utf8',
  })
  if (result.status !== 0) throw new Error('The definition parser failed: ' + result.stderr)
  const answer = JSON.parse(result.stdout) as { ok: boolean; value: unknown }
  return answer.ok
    ? (answer.value as Exclude<ParsedDefinition, { problems: string[] }>)
    : { problems: answer.value as string[] }
}
