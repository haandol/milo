// The checks of `bun run verify`, in their order, run one way for the whole run (scripts/verify.mjs).

export const STAGES = [
  [
    // The server's builds and tests, vitest, the native runtime gate, the delivery flows and TLC each load every
    // core, so none runs beside another.
    ['server:verify', 'test', 'test:runtime', 'test:flow', 'verify:tla:protocols'],
    // `build` writes the same `tsc -b` output as `typecheck`.
    ['typecheck', 'build'],
    ['format', 'lint', 'quality', 'infra:verify'],
  ],
]
/** The checks that run in a container of their own wherever the others run. */
export const CONTAINED = ['test:runtime', 'test:flow', 'verify:tla:protocols']

/**
 * Run every check the one way the machine takes: `containers` when they are given, and `direct` otherwise. Each runs
 * a check by its name and says what stopped a failed one beside its own output.
 * Stages run one after another, a stage's lanes side by side, and a lane's checks one at a time. After a failure
 * no lane starts another check and no later stage starts; the checks already running finish. Every check is
 * named in the results once, those that did not run with why.
 */
export async function runChecks({ containers, direct, log = () => {} }) {
  const results = []
  let failure
  const check = async (name) => {
    log(`Check: bun run ${name}`)
    const started = performance.now()
    const way = containers ?? direct
    const passed = await way.run(name)
    const reason = passed ? undefined : await way.reason(name)
    results.push({
      check: name,
      status: passed ? 'passed' : 'failed',
      seconds: (performance.now() - started) / 1000,
      ranOn: containers || CONTAINED.includes(name) ? 'linux/arm64 container' : 'linux/arm64',
      ...(reason ? { reason } : {}),
    })
    if (!passed) failure ??= `${name} failed`
  }
  try {
    await containers?.start()
  } catch (error) {
    failure = error.message
  }
  for (const stage of STAGES) {
    if (failure) break
    await Promise.all(
      stage.map(async (lane) => {
        for (const name of lane) if (!failure) await check(name)
      })
    )
  }
  await containers?.close()
  for (const name of STAGES.flat(2))
    if (!results.some((result) => result.check === name))
      results.push({ check: name, status: 'not run', reason: failure })
  return { status: failure ? 'failed' : 'passed', mode: containers ? 'containers' : 'direct', results }
}

/** The way the run takes and why, as the command prints it before any check. */
export const chosenWay = (unmet) =>
  unmet.length > 0
    ? `The checks run in linux/arm64 containers: ${unmet.join('; ')}.`
    : 'The checks run directly: this machine has every tool they need.'
