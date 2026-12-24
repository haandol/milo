import { readFileSync } from 'node:fs'
import { pathToFileURL, fileURLToPath } from 'node:url'

export async function validateOntologyCandidate(candidate, root = '/tools/ontology-writer') {
  const { validateModel, elementId, RDFS, ruleReach } = await import(
    pathToFileURL(root + '/scripts/ontology-lib.mjs')
  )
  const validation = validateModel([{ doc: 'model.ttl', text: candidate.turtle }])
  if (!validation.ok) {
    return { valid: false, codes: validation.findings.map((item) => item.code) }
  }
  const graph = validation.index
  const model = candidate.businessModel
  if (!model) return { valid: false, codes: ['business-model-missing'] }
  const named = (iri) => ({
    id: elementId(iri),
    name: graph.literal(iri, RDFS + 'label')[0]?.value,
    meaning: graph.literal(iri, 'definition')[0]?.value,
  })
  const context = (iri) => elementId(graph.out(iri, 'inContext')[0])
  const equalIds = (left, right) =>
    Array.isArray(right) &&
    left.length === right.length &&
    new Set(right).size === right.length &&
    left.every((id) => right.includes(id))
  const matchesName = (iri, item) => Object.entries(named(iri)).every(([key, value]) => item[key] === value)
  const stepIris = graph.ofType('Step')
  const processIris = graph.ofType('Process')
  const reached = (rule) => ruleReach(graph, rule)
  const contextIris = graph.ofType('BoundedContext')
  const ruleIris = graph.ofType('BusinessRule')
  const contextsMatch =
    contextIris.length === model.contexts.length &&
    contextIris.every((iri) => model.contexts.some((item) => matchesName(iri, item)))
  const rulesMatch =
    ruleIris.length === model.rules.length &&
    ruleIris.every((iri) =>
      model.rules.some(
        (item) =>
          matchesName(iri, item) &&
          equalIds(reached(iri).map(elementId), item.stepIds) &&
          reached(iri).some((step) => context(step) === item.contextId)
      )
    )
  const stepsMatch =
    stepIris.length === model.steps.length &&
    stepIris.every((iri) =>
      model.steps.some(
        (item) =>
          matchesName(iri, item) &&
          context(iri) === item.contextId &&
          processIris.some(
            (process) => elementId(process) === item.processId && graph.out(process, 'hasStep').includes(iri)
          ) &&
          equalIds(
            stepIris.filter((step) => graph.out(step, 'flowsTo').includes(iri)).map(elementId),
            item.predecessors
          ) &&
          equalIds(ruleIris.filter((rule) => reached(rule).includes(iri)).map(elementId), item.ruleIds)
      )
    )
  const eventIris = graph.ofType('BusinessEvent')
  const missingHandoffSource = eventIris.some(
    (event) =>
      graph.out(event, 'triggers').length &&
      !stepIris.some((step) => graph.out(step, 'emits').includes(event))
  )
  const handoffs = eventIris.flatMap((event) =>
    graph.out(event, 'triggers').flatMap((policy) =>
      graph.out(policy, 'starts').flatMap((target) =>
        stepIris
          .filter((step) => graph.out(step, 'emits').includes(event))
          .map((source) => ({
            eventId: elementId(event),
            policyId: elementId(policy),
            fromStepId: elementId(source),
            toStepId: elementId(target),
            contextId: context(source),
            name: named(policy).name,
            meaning: named(policy).meaning,
            condition: graph.literal(policy, 'reactionCondition')[0]?.value,
          }))
      )
    )
  )
  const handoffsMatch =
    handoffs.length === model.handoffs.length &&
    handoffs.every((handoff) =>
      model.handoffs.some((item) => Object.entries(handoff).every(([key, value]) => item[key] === value))
    )
  const concepts = graph.ofType('BusinessConcept').map((iri) => ({
    id: elementId(iri),
    name: graph.literal(iri, RDFS + 'label')[0]?.value,
    meaning: graph.literal(iri, 'definition')[0]?.value,
    contextId: context(iri),
  }))
  const relations = graph
    .ofType('BusinessConcept')
    .flatMap((iri) =>
      ['hasPart', 'refersTo', 'correspondsTo'].flatMap((kind) =>
        graph.out(iri, kind).map((target) => ({ from: elementId(iri), to: elementId(target), kind }))
      )
    )
  const sameConcepts =
    concepts.length === candidate.concepts.length &&
    concepts.every((concept) =>
      candidate.concepts.some(
        (item) =>
          item.id === concept.id &&
          item.contextId === concept.contextId &&
          item.name === concept.name &&
          item.meaning === concept.meaning
      )
    )
  const sameRelations =
    relations.length === candidate.relations.length &&
    relations.every((relation) =>
      candidate.relations.some(
        (item) => item.from === relation.from && item.to === relation.to && item.kind === relation.kind
      )
    )
  return {
    valid:
      sameConcepts &&
      sameRelations &&
      contextsMatch &&
      rulesMatch &&
      stepsMatch &&
      handoffsMatch &&
      !missingHandoffSource,
    concepts: concepts.length,
    relations: relations.length,
    contexts: contextIris.length,
    rules: ruleIris.length,
    steps: stepIris.length,
    handoffs: handoffs.length,
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const result = await validateOntologyCandidate(JSON.parse(readFileSync('/run/milo/ontology.json', 'utf8')))
  process.stdout.write(JSON.stringify(result))
  if (!result.valid) process.exitCode = 1
}
