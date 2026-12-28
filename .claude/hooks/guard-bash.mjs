// PreToolUse guard of the Bash tool: `git push` runs only in the devcontainer, and Git hooks are never bypassed.
// Exit 2 refuses the call and gives the agent the reason. Only words the shell would execute are judged, so a
// commit message, a search or a here-document may name these commands. It stops mistakes; it is no sandbox.
import { readFileSync } from 'node:fs'
import { basename } from 'node:path'

const HOST_PUSH =
  'Pushes run only in the devcontainer of this repository: `bun run git:push <git push arguments>` (AGENTS.md, ' +
  'Changes and Reviews). Never push from the machine itself or fall back to it.'
const HOOK_BYPASS = 'Never bypass Git hooks; stop and show the hook output to the user.'

const SHELLS = new Set(['bash', 'sh', 'zsh'])
/** Words before a command that leave it the command, with their options that take a value. */
const PREFIXES = {
  ...Object.fromEntries(
    ['!', '{', 'if', 'then', 'elif', 'else', 'while', 'until', 'do', 'command', 'nohup', 'time'].map(
      (word) => [word, []]
    )
  ),
  sudo: ['-u', '-g', '-h', '-p', '-C', '-D'],
  env: ['-u', '--unset', '-C', '--chdir'],
  exec: ['-a'],
  caffeinate: ['-t', '-w'],
  timeout: ['-s', '--signal', '-k', '--kill-after'],
  xargs: ['-I', '-L', '-n', '-P', '-s', '-E'],
}
const ASSIGNMENT = /^[A-Za-z_][A-Za-z0-9_]*\+?=/

/** Every simple command `text` executes, as its words: also those in substitutions and here-documents of a shell. */
export function commands(text) {
  const found = []
  /** Reads the commands from `at` up to the unquoted `)` that closes a substitution, or to the end. */
  function scan(source, at, nested) {
    let words = []
    let word = null
    let skipWord = false
    let depth = 0
    let pipeline = { commands: [], documents: [] }
    let piped = false
    let pending = []
    const add = (value) => (word = (word ?? '') + value)
    const endWord = () => {
      if (word === null) return
      if (skipWord) skipWord = false
      else words.push(word)
      word = null
    }
    const endCommand = () => {
      endWord()
      skipWord = false
      if (!words.length) return
      found.push(words)
      pipeline.commands.push(words)
      piped = false
      words = []
    }
    const endPipeline = () => {
      endCommand()
      if (pipeline.commands.some(readsScript)) for (const body of pipeline.documents) scan(body, 0, false)
      pipeline = { commands: [], documents: [] }
    }
    /** A substitution at `at`, whose commands run wherever it stands; returns where it ends. */
    const substitution = (from, start) => {
      if (from[start] === '`') {
        let end = start + 1
        while (end < from.length && from[end] !== '`') end += from[end] === '\\' ? 2 : 1
        scan(from.slice(start + 1, end).replace(/\\([`\\$])/g, '$1'), 0, false)
        return end + 1
      }
      return scan(from, start + 2, true)
    }
    const substitutes = (from, start) =>
      from[start] === '`' || (from.startsWith('$(', start) && !from.startsWith('$((', start))

    while (at < source.length) {
      const char = source[at]
      if (char === '\\') {
        if (source[at + 1] !== '\n') add(source[at + 1] ?? '')
        at += 2
      } else if (char === "'") {
        const end = source.indexOf("'", at + 1)
        add(source.slice(at + 1, end < 0 ? undefined : end))
        at = end < 0 ? source.length : end + 1
      } else if (char === '"') {
        add('')
        at++
        while (at < source.length && source[at] !== '"') {
          if (substitutes(source, at)) {
            at = substitution(source, at)
            add('$()')
          } else {
            if (source[at] === '\\') at++
            add(source[at] ?? '')
            at++
          }
        }
        at++
      } else if (substitutes(source, at)) {
        at = substitution(source, at)
        add('$()')
      } else if (char === '#' && word === null) {
        while (at < source.length && source[at] !== '\n') at++
      } else if (source.startsWith('<<', at) && source[at + 2] !== '<') {
        if (/^\d+$/.test(word ?? '')) word = null
        endWord()
        const [header, dash, delimiter] = /^<<(-?)[ \t]*((?:'[^']*'|"[^"]*"|\\.|[^\s;&|()<>'"\\])*)/.exec(
          source.slice(at)
        )
        pending.push({
          tabs: dash === '-',
          literal: /['"\\]/.test(delimiter),
          end: delimiter.replace(/['"\\]/g, ''),
        })
        at += header.length
      } else if (char === '<' || char === '>') {
        if (/^\d+$/.test(word ?? '')) word = null
        endWord()
        while ('<>&|'.includes(source[at] || ' ')) at++
        skipWord = true
      } else if (char === '&' && source[at + 1] === '>') {
        endWord()
        at++
      } else if (char === '\n') {
        at++
        endCommand()
        for (const { tabs, literal, end } of pending) {
          let body = ''
          while (at < source.length) {
            const stop = source.indexOf('\n', at)
            const line = source.slice(at, stop < 0 ? undefined : stop)
            at = stop < 0 ? source.length : stop + 1
            if ((tabs ? line.replace(/^\t+/, '') : line) === end) break
            body += line + '\n'
          }
          pipeline.documents.push(body)
          if (!literal)
            for (let index = 0; index < body.length;)
              if (substitutes(body, index)) index = substitution(body, index)
              else index += body[index] === '\\' ? 2 : 1
        }
        pending = []
        if (!piped) endPipeline()
      } else if (char === '|' && source[at + 1] !== '|') {
        endCommand()
        piped = true
        at += source[at + 1] === '&' ? 2 : 1
      } else if (';&|()'.includes(char)) {
        // Here-documents of this line are read at its end, so their pipeline stays open until then.
        if (pending.length) endCommand()
        else endPipeline()
        at++
        if (char === '(') depth++
        else if (char === ')' && nested && depth-- === 0) return at
      } else if (/\s/.test(char)) {
        endWord()
        at++
      } else {
        add(char)
        at++
      }
    }
    endPipeline()
    return at
  }
  scan(text, 0, false)
  return found
}

/** The words of the command itself, without assignments and the words that only introduce it. */
function command(words) {
  let rest = [...words]
  for (;;) {
    if (ASSIGNMENT.test(rest[0] ?? '')) {
      rest.shift()
      continue
    }
    const name = basename(rest[0] ?? '')
    if (!Object.hasOwn(PREFIXES, name)) return rest
    rest.shift()
    while (rest[0]?.startsWith('-')) if (PREFIXES[name].includes(rest.shift())) rest.shift()
    if (name === 'timeout') rest.shift()
  }
}
function readsScript(words) {
  const [name, ...args] = command(words)
  return SHELLS.has(basename(name ?? '')) && args.every((arg) => arg.startsWith('-'))
}

/** Why the shell command `text` is refused, or null. */
export function violation(text) {
  for (const words of commands(text)) {
    const reason = judge(command(words))
    if (reason) return reason
  }
  return null
}
function judge(words) {
  const name = basename(words[0] ?? '')
  if (name === 'eval') return violation(words.slice(1).join(' '))
  if (SHELLS.has(name)) {
    const script = words.findIndex((word, index) => index > 0 && /^-[a-z]*c$/.test(word))
    return script > 0 ? violation(words[script + 1] ?? '') : null
  }
  if (name === 'git') return judgeGit(words.slice(1), false)
  const wrapper = words.findIndex((word) => word === 'git:push' || basename(word) === 'container-push.mjs')
  if (wrapper >= 0 && ['bun', 'node', 'container-push.mjs'].includes(name))
    return judgeGit(['push', ...words.slice(wrapper + 1)], true)
  if (
    name === 'docker' ||
    name === 'devcontainer' ||
    words.some((word) => word.startsWith('@devcontainers/cli'))
  ) {
    const git = words.findIndex((word) => basename(word) === 'git')
    return git > 0 ? judgeGit(words.slice(git + 1), true) : null
  }
  return null
}

function judgeGit(args, contained) {
  let at = 0
  for (; args[at]?.startsWith('-'); at++) {
    const setting = args[at] === '-c' ? args[at + 1] : /^--config-env=(.*)/.exec(args[at])?.[1]
    if (/^core\.hookspath(?:=|$)/i.test(setting ?? ''))
      return `Overriding core.hooksPath disables the installed hooks. ${HOOK_BYPASS}`
    if (['-c', '-C', '--git-dir', '--work-tree', '--namespace', '--config-env'].includes(args[at])) at++
  }
  const subcommand = args[at]
  const rest = args.slice(at + 1)
  const given = options(rest, subcommand)
  if (
    ['commit', 'push', 'merge', 'rebase', 'am', 'pull'].includes(subcommand) &&
    given.includes('--no-verify')
  )
    return `\`--no-verify\` skips hooks. ${HOOK_BYPASS}`
  if (subcommand === 'commit' && given.includes('-n')) return `\`git commit -n\` skips hooks. ${HOOK_BYPASS}`
  if (subcommand === 'config' && changesHooksPath(rest))
    return `Changing core.hooksPath disables the installed hooks. ${HOOK_BYPASS}`
  return subcommand === 'push' && !contained ? HOST_PUSH : null
}
/** The options among a subcommand's arguments, short ones apart, without the values options take. */
function options(args, subcommand) {
  const valued = ['m', 'F', 'C', 'c', 't', ...(subcommand === 'push' ? ['o'] : [])]
  const long =
    /^--(?:message|file|reuse-message|reedit-message|template|author|date|fixup|squash|trailer|push-option|repo|receive-pack|exec|strategy|strategy-option)$/
  const found = []
  for (let at = 0; at < args.length && args[at] !== '--'; at++) {
    if (args[at].startsWith('--')) {
      found.push(args[at].split('=')[0])
      if (long.test(args[at])) at++
    } else if (args[at].startsWith('-')) {
      const flags = [...args[at].slice(1)]
      const value = flags.findIndex((flag) => valued.includes(flag))
      found.push(...(value < 0 ? flags : flags.slice(0, value + 1)).map((flag) => `-${flag}`))
      if (value === flags.length - 1 && value >= 0) at++
    }
  }
  return found
}
function changesHooksPath(args) {
  const words = args.map((word) => word.toLowerCase())
  const key = words.indexOf('core.hookspath')
  if (
    key < 0 ||
    ['get', 'list'].includes(words[0]) ||
    words.some((word) => /^(?:--get.*|--list|-l)$/.test(word))
  )
    return false
  return (
    ['set', 'unset'].includes(words[0]) ||
    key < words.length - 1 ||
    words.some((word) => /^(?:--unset|--unset-all|--add|--replace-all)$/.test(word))
  )
}

if (import.meta.main) {
  let call = {}
  try {
    call = JSON.parse(readFileSync(0, 'utf8'))
  } catch {
    // Not a hook call: there is nothing to judge.
  }
  const reason = call.tool_name === 'Bash' ? violation(String(call.tool_input?.command ?? '')) : null
  if (reason) {
    console.error(`Refused by .claude/hooks/guard-bash.mjs: ${reason}`)
    process.exitCode = 2
  }
}
