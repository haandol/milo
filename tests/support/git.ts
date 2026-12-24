import { execFileSync } from 'node:child_process'

/** Git options that commit as a fixed test identity, so no developer's or CI's configuration decides a commit. */
export const TEST_IDENTITY = ['-c', 'user.email=t@example.test', '-c', 'user.name=t']

/** Runs git in `dir` as the fixed test identity and answers its output, trimmed. */
export const gitAt = (dir: string, ...args: string[]) =>
  execFileSync('git', ['-C', dir, ...TEST_IDENTITY, ...args], { encoding: 'utf8' }).trim()
