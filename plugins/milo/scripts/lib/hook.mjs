// The local pre-push hook that checks the factory definitions before a push leaves the clone. It lives in the
// clone's git directory only: the hook in its hooks directory and a copy of this plugin's checker next to it, so
// no tracked file and no git setting changes. A clone whose hooks belong to someone else is left alone.
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { isAbsolute, join } from 'node:path'

const MARKER = '# milo-definition-check'
/** The checker's files, copied from the plugin into `<git directory>/milo/`. */
export const CHECKER_FILES = ['check.mjs', 'checker.mjs', 'checker.wasm.br']

/**
 * The hook script: it runs the copied checker, and refuses the push when it cannot. Bun is told to read neither the
 * repository's .env nor its bunfig.toml, which can name code to run first.
 */
export const HOOK = `#!/bin/sh
${MARKER}
# Installed by the Milo setup skill. Refuses a push whose MILO.md or .milo/factory/MILO.md is not a valid
# factory definition. Run the skill's hook step again to update the checker.
check="$(git rev-parse --git-common-dir)/milo/check.mjs"
if [ ! -f "$check" ] || ! command -v bun >/dev/null 2>&1; then
  echo "Milo: the definition check cannot run (bun or $check is missing); push refused." >&2
  echo "Milo: run the Milo setup skill's hook step again, or push with --no-verify to skip the check." >&2
  exit 1
fi
exec bun --no-env-file --config=/dev/null "$check" pre-push "$@"
`

/**
 * An absolute path git answers for the repository.
 * @param {import('./run.mjs').Run} run
 * @param {string[]} args
 */
async function gitPath(run, args) {
  const answer = String(
    await run.git(run.options.repo, ['rev-parse', '--path-format=absolute', ...args])
  ).trim()
  return isAbsolute(answer) ? answer : join(run.options.repo, answer)
}

/**
 * The `hook` subcommand: plan, and after confirmation install or update, the pre-push hook and its checker. A
 * clone with a hooks path setting or another pre-push hook gets nothing and the remaining work says why.
 * @param {import('./run.mjs').Run} run
 */
export async function hookStep(run) {
  const hooksPath = await run.git(run.options.repo, ['config', '--get', 'core.hooksPath'], {
    allowFailure: true,
  })
  const hooks = await gitPath(run, ['--git-path', 'hooks'])
  const hook = join(hooks, 'pre-push')
  const checker = join(await gitPath(run, ['--git-common-dir']), 'milo')
  const existing = existsSync(hook) ? readFileSync(hook, 'utf8') : null
  run.result.hook = hook
  if (hooksPath !== null && String(hooksPath).trim()) {
    run.remain(
      'pre_push_hook',
      `This clone runs its hooks from core.hooksPath (${String(hooksPath).trim()}), so the Milo definition check was not installed: add \`<git directory>/milo/check.mjs pre-push "$@"\` to that pre-push hook after copying the plugin's scripts/definitions there, or check before pushing with \`<plugin root>/scripts/definitions/check.mjs check\`.`
    )
    return run.confirm([])
  }
  if (existing !== null && !existing.includes(MARKER)) {
    run.remain(
      'pre_push_hook',
      `This clone already has a pre-push hook (${hook}), so the Milo definition check was not installed: call \`<git directory>/milo/check.mjs pre-push "$@"\` from it after copying the plugin's scripts/definitions there, or check before pushing with \`<plugin root>/scripts/definitions/check.mjs check\`.`
    )
    return run.confirm([])
  }
  const source = join(run.io.pluginRoot, 'scripts', 'definitions')
  const files = [
    { path: hook, content: Buffer.from(HOOK), executable: true },
    ...CHECKER_FILES.map((name) => ({
      path: join(checker, name),
      content: readFileSync(join(source, name)),
      executable: name === 'check.mjs',
    })),
  ]
  const stale = files.filter(
    (file) => !existsSync(file.path) || !readFileSync(file.path).equals(file.content)
  )
  const changes = stale.map((file) => ({
    action: existsSync(file.path) ? 'update' : 'create',
    target: file.path,
    detail:
      file.path === hook
        ? 'the local pre-push hook that refuses a push with an invalid MILO.md or .milo/factory/MILO.md'
        : "the plugin's definition checker the hook runs",
  }))
  if (!run.confirm(changes)) return
  if (!stale.length) {
    run.reuse(hook, 'the Milo definition check is installed with this plugin version')
    return
  }
  stale.forEach((file, index) => {
    mkdirSync(join(file.path, '..'), { recursive: true })
    writeFileSync(file.path, file.content, { mode: file.executable ? 0o755 : 0o644 })
    // A file that existed keeps its mode through a write; what is run must be executable whatever it had.
    if (file.executable) chmodSync(file.path, 0o755)
    run.change(changes[index].action, file.path, changes[index].detail)
  })
}
