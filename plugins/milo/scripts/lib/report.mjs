// The session's final report: every change the steps made, what is left to people, the failures by category,
// and the console address. It reads the session journal, which holds no secret.

import { REFUSALS } from './run.mjs'

/**
 * Remaining work that a later successful run of one of these steps settles when it no longer reports it: the
 * steps that look at that work again. A key is `step`, `step operation` or either with `:mode`.
 */
const SETTLED_BY = {
  wait_install: ['install'],
  confirm_update: ['install'],
  wait_baseline: ['milo wait', 'milo status'],
  merge_init_pr: ['milo finish:apply'],
  operator_sign_in: ['milo setup:apply', 'milo finish:apply'],
  activate_profile: ['milo finish:apply'],
}

/** Whether an entry is a run of one of `keys`. */
function runOf(entry, keys) {
  const step = entry.operation ? `${entry.step} ${entry.operation}` : entry.step
  return keys.some((key) =>
    [entry.step, step, `${entry.step}:${entry.mode}`, `${step}:${entry.mode}`].includes(key)
  )
}

/**
 * The `report` subcommand.
 * @param {import('./run.mjs').Run} run
 * @param {{ journal: import('./run.mjs').Journal, installation: any }} context
 */
export function reportStep(run, { journal, installation }) {
  const entries = journal.entries()
  /** @type {Map<string, string>} */
  const remaining = new Map()
  const failures = []
  const changed = []
  let consoleUrl = installation?.consoleUrl ?? null
  for (const entry of entries) {
    if (entry.ok)
      for (const [id, keys] of Object.entries(SETTLED_BY))
        if (runOf(entry, keys) && !(entry.remaining ?? []).some((item) => item.id === id))
          remaining.delete(id)
    for (const item of entry.remaining ?? []) remaining.set(item.id, item.text)
    for (const change of entry.changed ?? [])
      changed.push({ step: entry.operation ? `${entry.step} ${entry.operation}` : entry.step, ...change })
    if (
      entry.failure &&
      !REFUSALS.has(entry.failure.category) &&
      !failures.some((item) => item.step === entry.step && item.category === entry.failure.category)
    )
      failures.push({
        step: entry.step,
        ...(entry.operation ? { operation: entry.operation } : {}),
        ...entry.failure,
      })
    consoleUrl = entry.consoleUrl ?? consoleUrl
  }
  if (failures.length)
    remaining.set(
      'after_failure',
      'A step failed: nothing it or earlier steps made was rolled back or deleted. Fix the cause the failure category names and run the setup skill again from preflight; it reuses what exists.'
    )
  run.result.session = journal.session()
  run.result.changed = changed
  for (const [id, text] of remaining) run.remain(id, text)
  run.result.failures = failures
  run.result.consoleUrl = consoleUrl
}
