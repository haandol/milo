import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { test } from 'vitest'
import { violation } from '../.claude/hooks/guard-bash.mjs'

const ROOT = fileURLToPath(new URL('..', import.meta.url))

test.each([
  'git push origin main',
  'git -C /work/milo push',
  'git status && git push',
  'git -c user.name=x push origin v1',
  '/usr/bin/git push',
  'GIT_SSH_COMMAND=ssh git push',
  'env -i git push',
  'sudo -u someone git push',
  'timeout 60 git push',
  'if git push; then echo done; fi',
  '(cd x; git push)',
  "eval 'git push origin main'",
  "sh -lc 'cd x && git push'",
  '2>log git push',
  'git status 2>&1 | tail -1; git push',
  'git \\\npush',
  'echo "$(git push)"',
  'echo `git push`',
  'cat <<EOF\n$(git push)\nEOF',
  'cat <<-EOF\n\ttext\n\tEOF\ngit push origin main',
  "bash <<'EOF'\ngit push\nEOF",
  "cat <<'EOF' | /bin/sh\ngit push\nEOF",
])('a push from the machine is refused and names the container push: %j', (command) => {
  assert.match(violation(command) ?? '', /bun run git:push/)
})

test.each([
  "git commit --no-verify -m 'x'",
  "git commit -m '--no-verify' --no-verify",
  "git commit -nm 'x'",
  "git commit --amend -n -m 'x'",
  'git merge --no-verify topic',
  'bun run git:push --no-verify origin main',
  'bun scripts/container-push.mjs --no-verify origin main',
  'docker exec abc git push --no-verify origin main',
  'bunx --bun @devcontainers/cli@0.90.0 exec --workspace-folder . git push --no-verify',
  'git -c core.hooksPath=/dev/null commit -m x',
  'git -c CORE.HOOKSPATH= commit -m x',
  'git config core.hooksPath /tmp/none',
  'git config --global --unset core.hooksPath',
  'git config set core.hooksPath x',
])('a bypass of the Git hooks is refused, in the container too: %j', (command) => {
  assert.match(violation(command) ?? '', /Never bypass Git hooks/)
})

test.each([
  'bun run git:push origin main',
  'bun scripts/container-push.mjs --dry-run origin main',
  'docker exec abc git push origin main',
  'rg -n "git push" AGENTS.md',
  "git commit -m 'route git push through the container'",
  'echo git push',
  "echo ';' git push",
  "echo '$(git push)'",
  'git status # `git push`\ngit diff',
  "git commit -F - <<'EOF'\nfix: it's here\n\ngit push\nEOF",
  "git commit -m \"$(cat <<'EOF'\nfix: it's (one\n\ngit push --no-verify\nEOF\n)\"",
  "python3 - <<'EOF'\nprint('git push origin main')\nEOF",
  "git commit -m '--no-verify'",
  'git commit -mno-verify',
  'git commit -- --no-verify',
  'git config --show-origin --get-all core.hooksPath',
  'git config core.hooksPath',
  'git fetch origin && git log --oneline origin/main..main',
])('a container push, a mention or other Git use is allowed: %j', (command) => {
  assert.equal(violation(command), null)
})

test('Claude Code runs the guard before each shell command, and exit 2 refuses the call', () => {
  const settings = JSON.parse(readFileSync(`${ROOT}/.claude/settings.json`, 'utf8'))
  const [{ command }] = settings.hooks.PreToolUse.find(({ matcher }) => matcher === 'Bash').hooks
  const call = (input) =>
    spawnSync('sh', ['-c', command], {
      input,
      encoding: 'utf8',
      env: { ...process.env, CLAUDE_PROJECT_DIR: ROOT },
    })
  const refused = call(JSON.stringify({ tool_name: 'Bash', tool_input: { command: 'git push' } }))
  assert.equal(refused.status, 2)
  assert.match(refused.stderr, /bun run git:push/)
  assert.equal(call(JSON.stringify({ tool_name: 'Bash', tool_input: { command: 'git status' } })).status, 0)
  assert.equal(call(JSON.stringify({ tool_name: 'Read', tool_input: { file_path: 'x' } })).status, 0)
  assert.equal(call('not JSON').status, 0)
})
