import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { beforeAll, describe, expect, it } from 'vitest'
import { validateOntologyCandidate } from '../packages/runner/assets/ontology-check.mjs'
import { toolsCheckout } from '../scripts/tools-lock.mjs'

// The runtime's ontology check against the real ontology-writer release tools.lock.json pins, which
// `bun run tools:prepare` checks out. Kernel isolation is a separate runtime gate (`bun run test:runtime`).
const root = join(toolsCheckout(), 'plugins/ontology-writer')
const fixture = (name: string) => readFileSync(new URL(`fixtures/${name}`, import.meta.url), 'utf8')
const ONTOLOGY = fixture('ontology.ttl')
const BUSINESS_MODEL = fixture('business-model.json')
const CONTEXT_HANDOFF = fixture('context-handoff.ttl')

type Candidate = {
  turtle: string
  concepts: { id: string; contextId: string; name: string; meaning: string }[]
  // The business model's shape is the ontology-writer's; the fixture holds a valid one.
  businessModel: Record<'contexts' | 'rules' | 'steps' | 'handoffs', Record<string, unknown>[]>
  relations: { from: string; to: string; kind: string }[]
}
const valid = async (candidate: Candidate) => (await validateOntologyCandidate(candidate, root)).valid

function order(): Candidate {
  return {
    turtle: ONTOLOGY,
    concepts: [{ id: 'order', contextId: 'orders', name: 'Order', meaning: 'An authorized order lookup' }],
    businessModel: JSON.parse(BUSINESS_MODEL),
    relations: [],
  }
}

/** The order model with a shipping context that receives a permitted order across a handoff. */
function crossing(): Candidate {
  const candidate = order()
  candidate.turtle += '\n' + CONTEXT_HANDOFF
  candidate.concepts.push({
    id: 'shipping-order',
    contextId: 'shipping',
    name: 'Order',
    meaning: 'A shipment instruction',
  })
  candidate.relations.push({ from: 'order', to: 'shipping-order', kind: 'correspondsTo' })
  candidate.businessModel.contexts.push({
    id: 'shipping',
    name: 'Shipping',
    meaning: 'Shipment instructions.',
    responsibility: 'Prepare shipment instructions.',
    evidence: [],
    sourceVerdict: 'inferred',
  })
  candidate.businessModel.steps.push({
    id: 'dispatch-instruction',
    name: 'Dispatch instruction',
    meaning: 'The shipment instruction is prepared.',
    contextId: 'shipping',
    processId: 'shipping-process',
    inputs: ['permitted order'],
    outputs: ['shipment instruction'],
    predecessors: [],
    ruleIds: [],
    evidence: [],
    sourceVerdict: 'inferred',
    realizations: [],
    unresolvedReason: 'Verify the shipping contract.',
  })
  candidate.businessModel.handoffs.push({
    id: 'order-to-shipping',
    name: 'Begin shipping',
    meaning: 'Shipping receives a permitted order.',
    contextId: 'orders',
    fromStepId: 'return-order',
    toStepId: 'dispatch-instruction',
    eventId: 'order-read',
    policyId: 'begin-shipping',
    condition: 'Lookup completed with a permitted order.',
    evidence: [],
    sourceVerdict: 'inferred',
    realizations: [],
    unresolvedReason: 'Verify the handoff contract.',
  })
  return candidate
}

describe('the ontology check with the pinned ontology-writer', () => {
  beforeAll(() => {
    if (!existsSync(join(root, '.codex-plugin/plugin.json')))
      throw new Error(`The pinned ontology-writer is missing at ${root}: use bun run tools:prepare.`)
  })

  it('accepts native contexts, rules and flows, and rejects missing or altered metadata', async () => {
    expect(await valid(order())).toBe(true)
    for (const mutate of [
      (value: Candidate) => delete (value as Partial<Candidate>).businessModel,
      (value: Candidate) => (value.concepts[0]!.contextId = 'other'),
      (value: Candidate) => (value.businessModel.contexts = []),
      (value: Candidate) => (value.businessModel.rules[0]!.meaning = 'Any user may read an order.'),
      (value: Candidate) => (value.businessModel.rules[0]!.stepIds = ['request-lookup']),
      (value: Candidate) => (value.businessModel.steps[1]!.predecessors = []),
      (value: Candidate) => (value.turtle += '\nm:order onto:importance "low" .\n'),
      (value: Candidate) => (value.concepts[0]!.meaning = 'An unsupported meaning'),
    ]) {
      const invalid = order()
      mutate(invalid)
      expect(await valid(invalid), String(mutate)).toBe(false)
    }
  })

  it('accepts a declared cross-context handoff and rejects a missing, misdirected or unconfirmed one', async () => {
    expect(await valid(crossing())).toBe(true)
    for (const mutate of [
      (value: Candidate) => (value.businessModel.handoffs = []),
      (value: Candidate) => (value.businessModel.handoffs[0]!.toStepId = 'request-lookup'),
      (value: Candidate) => (value.businessModel.handoffs[0]!.condition = 'An unconfirmed lookup is enough.'),
      (value: Candidate) => (value.concepts[1]!.contextId = 'orders'),
    ]) {
      const invalid = crossing()
      mutate(invalid)
      expect(await valid(invalid), String(mutate)).toBe(false)
    }
  })
})
