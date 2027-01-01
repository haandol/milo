// Stand-ins for the setup plugin's outside world: real git on temporary repositories, a stateful AWS CLI that
// keeps the resources a run creates, gh, bun and the network. Each records exactly what the plugin would have
// run, so a test can check arguments, inputs and leftovers.
import { createHash } from 'node:crypto'
import {
  chmodSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { afterAll } from 'vitest'
import { DEFAULT_NAMESPACE, stackNames } from '../../plugins/milo/scripts/lib/installation.mjs'
import { exec as realExec } from '../../plugins/milo/scripts/lib/io.mjs'
import { stepOf, totp } from '../../plugins/milo/scripts/lib/totp.mjs'
import { TEST_IDENTITY } from './git.js'
import { main } from '../../plugins/milo/scripts/milo-setup.mjs'

export const PLUGIN_ROOT = join(import.meta.dirname, '../../plugins/milo')
export const MILO_ROOT = join(import.meta.dirname, '../..')
export const ACCOUNT = '123456789012'
export const OPERATING_REGION = 'ap-northeast-2'

const temporary: string[] = []
/** A new temporary directory, removed by `cleanTemporary`. */
export function temp(prefix = 'milo-plugin-test-') {
  const directory = mkdtempSync(join(tmpdir(), prefix))
  temporary.push(directory)
  return directory
}
export function cleanTemporary() {
  for (const directory of temporary.splice(0)) rmSync(directory, { recursive: true, force: true })
}

/**
 * Repositories each test copies instead of committing again: a developer host's own commit hooks can take
 * seconds a commit. A template is built once per test file and only ever copied.
 */
const templates = new Map<string, Promise<unknown>>()
const templateRoot = mkdtempSync(join(tmpdir(), 'milo-plugin-template-'))
afterAll(() => rmSync(templateRoot, { recursive: true, force: true }))

/** A new temporary copy of the template `key` names, which `build` fills on first use, and what `build` answered. */
async function fromTemplate<T>(key: unknown, build: (root: string) => Promise<T>) {
  const name = createHash('sha256').update(JSON.stringify(key)).digest('hex')
  const template = join(templateRoot, name)
  if (!templates.has(name)) {
    mkdirSync(template)
    templates.set(name, build(template))
  }
  const built = (await templates.get(name)) as T
  const root = temp()
  cpSync(template, root, { recursive: true, preserveTimestamps: true, verbatimSymlinks: true })
  return { root, built }
}

const git = async (cwd: string, ...args: string[]) => {
  const result = await realExec('git', ['-C', cwd, ...TEST_IDENTITY, ...args], {
    env: { ...process.env, GIT_TERMINAL_PROMPT: '0' },
  })
  if (result.code !== 0) throw new Error(`git ${args[0]} failed: ${result.stderr}`)
  return result.stdout.trim()
}

/**
 * A repository clone whose `origin` URL is `remoteUrl`, answered by a local bare repository holding `files` on
 * `main`. Executable paths are listed in `executables`. With `empty`, the remote has no commit at all.
 */
export async function repository(
  files: Record<string, string>,
  { remoteUrl = 'https://github.com/team/agent.git', executables = [] as string[], empty = false } = {}
) {
  const { root, built: sha } = await fromTemplate(
    ['repository', Object.entries(files), remoteUrl, executables, empty],
    async (template) => {
      const work = join(template, 'work')
      mkdirSync(work)
      await git(template, 'init', '--quiet', '--bare', '--initial-branch=main', 'origin.git')
      await git(work, 'init', '--quiet', '--initial-branch=main')
      await git(work, 'remote', 'add', 'origin', remoteUrl)
      if (empty) return ''
      for (const [path, content] of Object.entries(files)) {
        mkdirSync(dirname(join(work, path)), { recursive: true })
        writeFileSync(join(work, path), content)
        if (executables.includes(path)) chmodSync(join(work, path), 0o755)
      }
      await git(work, 'add', '-A')
      await git(work, 'commit', '--quiet', '--allow-empty', '-m', 'initial')
      await git(work, 'push', '--quiet', join(template, 'origin.git'), 'main')
      return await git(work, 'rev-parse', 'HEAD')
    }
  )
  const bare = join(root, 'origin.git')
  const work = join(root, 'work')
  // The copy's own bare repository answers for the remote, so no copy reaches the template or another test's.
  await git(work, 'config', `url.${bare}.insteadOf`, remoteUrl)
  if (empty) return { dir: work, bare, sha, commit: async () => '' }
  await git(work, 'fetch', '--quiet', 'origin')
  return {
    dir: work,
    bare,
    sha,
    commit: (message: string, change: Record<string, string>) => commitTo(work, message, change),
  }
}

async function commitTo(work: string, message: string, change: Record<string, string>) {
  for (const [path, content] of Object.entries(change)) {
    mkdirSync(dirname(join(work, path)), { recursive: true })
    writeFileSync(join(work, path), content)
  }
  await git(work, 'add', '-A')
  await git(work, 'commit', '--quiet', '-m', message)
  await git(work, 'push', '--quiet', 'origin', 'main')
  return await git(work, 'rev-parse', 'HEAD')
}

/**
 * A clean Milo checkout holding this plugin and the release planner: an older commit `previous` whose API
 * differs, and `head`, the plugin's commit. With `within`, Milo is that subdirectory of a repository that holds
 * another project beside it; `dir` is the Milo directory and `top` the repository.
 */
export async function miloCheckout({ within = '' }: { within?: string } = {}) {
  const { root: top, built } = await fromTemplate(['milo', within], async (top) => {
    await git(top, 'init', '--quiet', '--initial-branch=main')
    const root = within ? join(top, within) : top
    mkdirSync(join(root, 'scripts/cloud'), { recursive: true })
    // The release planner and the modules it reads its inputs from.
    for (const file of ['release-plan.mjs', 'common.mjs', 'context.mjs'])
      cpSync(join(MILO_ROOT, 'scripts/cloud', file), join(root, 'scripts/cloud', file))
    mkdirSync(join(root, 'packages/infra/src'), { recursive: true })
    cpSync(
      join(MILO_ROOT, 'packages/infra/src/lambda-packages.ts'),
      join(root, 'packages/infra/src/lambda-packages.ts')
    )
    mkdirSync(join(root, 'server/crates/api/src'), { recursive: true })
    writeFileSync(join(root, 'server/crates/api/src/main.rs'), 'const VERSION: u32 = 1;\n')
    writeFileSync(join(root, 'package.json'), '{"name":"milo","private":true}\n')
    if (within) {
      mkdirSync(join(top, 'other'), { recursive: true })
      writeFileSync(join(top, 'other/package.json'), '{"name":"other","private":true}\n')
    }
    await git(top, 'add', '-A')
    await git(top, 'commit', '--quiet', '-m', 'previous')
    const previous = await git(top, 'rev-parse', 'HEAD')
    writeFileSync(join(root, 'server/crates/api/src/main.rs'), 'const VERSION: u32 = 2;\n')
    cpSync(PLUGIN_ROOT, join(root, 'plugins/milo'), { recursive: true })
    await git(top, 'add', '-A')
    await git(top, 'commit', '--quiet', '-m', 'head')
    const head = await git(top, 'rev-parse', 'HEAD')
    return { previous, head }
  })
  return { dir: within ? join(top, within) : top, top, ...built }
}

type Role = {
  arn: string
  trust: unknown
  tags: { Key: string; Value: string }[]
  policies: Map<string, unknown>
}
type Project = {
  name: string
  arn: string
  region: string
  source: { type: string; location: string; buildspec?: string }
  environment?: {
    type: string
    image: string
    computeType: string
    privilegedMode?: boolean
    environmentVariables?: { name: string; value: string; type?: string }[]
  }
  timeoutInMinutes?: number
  tags?: { key: string; value: string }[]
}
type Rule = { name: string; arn: string; region: string; pattern: string; state: string; targets: unknown[] }
type Stack = { status: string; parameters: Record<string, string>; outputs: Record<string, string> }

const MUTATING =
  /^(create|put|update|delete|start|attach|detach|tag|untag|execute|set|remove|add|enable|disable)-/

/** The AWS CLI, with the state the plugin's calls create. `fail` makes chosen calls fail with an error code. */
export class FakeAws {
  calls: string[][] = []
  /** The content of each file:// and fileb:// input, by the operation that read it. */
  files: { operation: string; content: string }[] = []
  account = ACCOUNT
  region = OPERATING_REGION
  stacks = new Map<string, Stack>()
  roles = new Map<string, Role>()
  repositories = new Map<string, { region: string; arn: string; cloneUrl: string }>()
  projects = new Map<string, Project>()
  rules = new Map<string, Rule>()
  secrets = new Map<string, string>()
  idToken = 'id-token-value-of-the-agent-0123456789'
  /** The agent's password and TOTP secret as the installation step writes them. */
  agentPassword = 'agent-password-Secret-42!'
  agentTotp = 'JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP'
  /** The TOTP steps Cognito took a code of; a code is taken once. */
  answeredSteps: number[] = []
  /** The time the stand-in judges TOTP codes at; testIo gives it the run's clock. */
  clock: () => number = () => Date.now()
  fail: (service: string, operation: string, args: string[]) => string | null = () => null

  /** Every call that would change something in the account. */
  get mutations() {
    return this.calls.filter(
      ([, operation]) =>
        MUTATING.test(operation ?? '') &&
        operation !== 'admin-initiate-auth' &&
        operation !== 'admin-respond-to-auth-challenge'
    )
  }

  install(
    region = this.region,
    extra: {
      namespace?: string
      parameters?: Record<string, string>
      outputs?: Record<string, string>
    } = {}
  ) {
    const names = stackNames(extra.namespace ?? DEFAULT_NAMESPACE)
    this.stacks.set(`${region}/${names.foundation}`, {
      status: 'UPDATE_COMPLETE',
      parameters: {},
      outputs: {
        ApiRoleArn: `arn:aws:iam::${this.account}:role/milo-api`,
        WorkerRoleArn: `arn:aws:iam::${this.account}:role/milo-worker`,
      },
    })
    this.stacks.set(`${region}/${names.platform}`, {
      status: 'UPDATE_COMPLETE',
      parameters: { InstallationAgent: 'enabled', SourceRoleArns: '', ...extra.parameters },
      outputs: {
        PublicUrl: 'https://milo.example.test',
        CognitoUserPoolId: `${region}_Pool`,
        InstallationAgentClientId: 'agent-client',
        InstallationAgentUsername: 'installation-agent@milo.invalid',
        InstallationAgentSecretArn: `arn:aws:secretsmanager:${region}:${this.account}:secret:agent`,
        ...extra.outputs,
      },
    })
    this.secrets.set(
      `arn:aws:secretsmanager:${region}:${this.account}:secret:agent`,
      JSON.stringify({ password: this.agentPassword, totp: this.agentTotp })
    )
  }

  codecommit(name: string, region: string) {
    this.repositories.set(name, {
      region,
      arn: `arn:aws:codecommit:${region}:${this.account}:${name}`,
      cloneUrl: `https://git-codecommit.${region}.amazonaws.com/v1/repos/${name}`,
    })
  }

  handle(argv: string[]): { code: number; stdout: string; stderr: string } {
    this.calls.push([...argv])
    if (argv[0] === '--version') return { code: 0, stdout: 'aws-cli/2.31.0 Python/3.13 Linux\n', stderr: '' }
    if (argv[0] === 'configure') return { code: 0, stdout: this.region + '\n', stderr: '' }
    const [service = '', operation = '', ...rest] = argv
    const value = (name: string) => {
      const index = rest.indexOf(name)
      return index >= 0 ? rest[index + 1] : undefined
    }
    const values = (name: string) => {
      const index = rest.indexOf(name)
      if (index < 0) return []
      const list = []
      for (let i = index + 1; i < rest.length && !rest[i]!.startsWith('--'); i++) list.push(rest[i]!)
      return list
    }
    const region = value('--region') ?? this.region
    const input = (name: string) => {
      const raw = value(name)
      const prefix = /^fileb?:\/\//.exec(raw ?? '')?.[0]
      if (raw && prefix) {
        const content = readFileSync(raw.slice(prefix.length), 'utf8')
        this.files.push({ operation, content })
        return content
      }
      return raw
    }
    const ok = (body: unknown) => ({
      code: 0,
      stdout: body === undefined ? '' : JSON.stringify(body),
      stderr: '',
    })
    const error = (code: string) => ({
      code: 254,
      stdout: '',
      stderr: `\nAn error occurred (${code}) when calling the ${operation} operation: RAW PROVIDER TEXT that must not leak\n`,
    })
    const failed = this.fail(service, operation, rest)
    if (failed) return error(failed)
    switch (`${service} ${operation}`) {
      case 'sts get-caller-identity':
        return ok({
          Account: this.account,
          Arn: `arn:aws:sts::${this.account}:assumed-role/Operator/session`,
          UserId: 'X',
        })
      case 'cloudformation describe-stacks': {
        const stack = this.stacks.get(`${region}/${value('--stack-name')}`)
        if (!stack) return error('ValidationError')
        const pairs = (record: Record<string, string>, key: string, val: string) =>
          Object.entries(record).map(([k, v]) => ({ [key]: k, [val]: v }))
        return ok({
          Stacks: [
            {
              StackStatus: stack.status,
              Parameters: pairs(stack.parameters, 'ParameterKey', 'ParameterValue'),
              Outputs: pairs(stack.outputs, 'OutputKey', 'OutputValue'),
            },
          ],
        })
      }
      case 'codecommit get-repository': {
        const found = this.repositories.get(value('--repository-name') ?? '')
        if (!found || found.region !== region) return error('RepositoryDoesNotExistException')
        return ok({
          repositoryMetadata: { Arn: found.arn, accountId: this.account, cloneUrlHttp: found.cloneUrl },
        })
      }
      case 'codecommit put-file': {
        const found = this.repositories.get(value('--repository-name') ?? '')
        if (!found || found.region !== region) return error('RepositoryDoesNotExistException')
        input('--file-content')
        return ok({ commitId: 'f'.repeat(40), blobId: 'b'.repeat(40), treeId: 't'.repeat(40) })
      }
      case 'iam get-role': {
        const role = this.roles.get(value('--role-name') ?? '')
        if (!role) return error('NoSuchEntity')
        return ok({ Role: { Arn: role.arn, AssumeRolePolicyDocument: role.trust, Tags: role.tags } })
      }
      case 'iam get-role-policy': {
        const policy = this.roles.get(value('--role-name') ?? '')?.policies.get(value('--policy-name') ?? '')
        if (!policy) return error('NoSuchEntity')
        return ok({ PolicyDocument: policy })
      }
      case 'iam create-role': {
        const name = value('--role-name')!
        if (this.roles.has(name)) return error('EntityAlreadyExists')
        const tag = value('--tags')
        const [, key, val] = /^Key=([^,]+),Value=(.+)$/.exec(tag ?? '') ?? []
        this.roles.set(name, {
          arn: `arn:aws:iam::${this.account}:role/${name}`,
          trust: JSON.parse(input('--assume-role-policy-document')!),
          tags: key ? [{ Key: key, Value: val! }] : [],
          policies: new Map(),
        })
        return ok({ Role: { Arn: `arn:aws:iam::${this.account}:role/${name}` } })
      }
      case 'iam put-role-policy': {
        const role = this.roles.get(value('--role-name')!)
        if (!role) return error('NoSuchEntity')
        role.policies.set(value('--policy-name')!, JSON.parse(input('--policy-document')!))
        return ok(undefined)
      }
      case 'codebuild list-projects':
        return ok({
          projects: [...this.projects.values()].filter((p) => p.region === region).map((p) => p.name),
        })
      case 'codebuild batch-get-projects': {
        const names = values('--names')
        const found = names.map((name) => this.projects.get(name)).filter((p) => p && p.region === region)
        return ok({ projects: found, projectsNotFound: names.filter((name) => !this.projects.has(name)) })
      }
      case 'codebuild create-project': {
        const body = JSON.parse(input('--cli-input-json')!)
        if (this.projects.has(body.name)) return error('ResourceAlreadyExistsException')
        const project = {
          ...body,
          region,
          arn: `arn:aws:codebuild:${region}:${this.account}:project/${body.name}`,
        }
        this.projects.set(body.name, project)
        return ok({ project })
      }
      case 'codebuild update-project': {
        const body = JSON.parse(input('--cli-input-json')!)
        const project = this.projects.get(body.name)
        if (!project || project.region !== region) return error('ResourceNotFoundException')
        Object.assign(project, body)
        return ok({ project })
      }
      case 'events list-rule-names-by-target': {
        const target = value('--target-arn')
        return ok({
          RuleNames: [...this.rules.values()]
            .filter(
              (rule) =>
                rule.region === region && rule.targets.some((t) => (t as { Arn: string }).Arn === target)
            )
            .map((rule) => rule.name),
        })
      }
      case 'events describe-rule': {
        const rule = this.rules.get(value('--name')!)
        if (!rule || rule.region !== region) return error('ResourceNotFoundException')
        return ok({ Name: rule.name, Arn: rule.arn, EventPattern: rule.pattern, State: rule.state })
      }
      case 'events put-rule': {
        const name = value('--name')!
        const arn = `arn:aws:events:${region}:${this.account}:rule/${name}`
        this.rules.set(name, {
          name,
          arn,
          region,
          pattern: value('--event-pattern')!,
          state: value('--state')!,
          targets: [],
        })
        return ok({ RuleArn: arn })
      }
      case 'events list-targets-by-rule': {
        const rule = this.rules.get(value('--rule')!)
        if (!rule) return error('ResourceNotFoundException')
        return ok({ Targets: rule.targets })
      }
      case 'events put-targets': {
        const rule = this.rules.get(value('--rule')!)
        if (!rule) return error('ResourceNotFoundException')
        rule.targets.push(...JSON.parse(value('--targets')!))
        return ok({ FailedEntryCount: 0, FailedEntries: [] })
      }
      case 'secretsmanager get-secret-value': {
        const secret = this.secrets.get(value('--secret-id')!)
        if (!secret) return error('ResourceNotFoundException')
        return ok({ ARN: value('--secret-id'), SecretString: secret })
      }
      case 'cognito-idp admin-initiate-auth': {
        // The pool requires MFA and the agent has its TOTP registered: a right password is only a challenge.
        const request = JSON.parse(input('--cli-input-json')!)
        if (
          request.AuthFlow !== 'ADMIN_USER_PASSWORD_AUTH' ||
          request.ClientId !== 'agent-client' ||
          request.AuthParameters?.PASSWORD !== this.agentPassword
        )
          return error('NotAuthorizedException')
        return ok({
          ChallengeName: 'SOFTWARE_TOKEN_MFA',
          Session: `session-of-${request.AuthParameters.USERNAME}`,
          ChallengeParameters: {},
        })
      }
      case 'cognito-idp admin-respond-to-auth-challenge': {
        const request = JSON.parse(input('--cli-input-json')!)
        const now = this.clock()
        const code = request.ChallengeResponses?.SOFTWARE_TOKEN_MFA_CODE
        if (
          request.ChallengeName !== 'SOFTWARE_TOKEN_MFA' ||
          request.ClientId !== 'agent-client' ||
          request.Session !== `session-of-${request.ChallengeResponses?.USERNAME}` ||
          code !== totp(this.agentTotp, now) ||
          this.answeredSteps.includes(stepOf(now))
        )
          return error('CodeMismatchException')
        this.answeredSteps.push(stepOf(now))
        return ok({ AuthenticationResult: { IdToken: this.idToken, ExpiresIn: 900, TokenType: 'Bearer' } })
      }
    }
    return error('UnsupportedByTheStandIn')
  }
}

export type Call = {
  program: string
  args: string[]
  input?: string
  env?: Record<string, string | undefined>
}

/**
 * The plugin's I/O against the stand-ins. `bun` and `gh` answer through the given handlers; git is real; the
 * detached installation runs in this process.
 */
export function testIo({
  aws = new FakeAws(),
  env = {},
  fetch = async () => {
    throw new Error('unexpected network request')
  },
  gh = null as ((args: string[]) => { code: number; stdout: string }) | null,
  bun = (_args: string[], _options: { cwd?: string; env?: Record<string, string | undefined> }) => ({
    code: 0,
  }),
  bunVersion = '1.4.2',
  home = temp('milo-plugin-home-'),
  sleep = async (_ms: number) => {},
}: {
  aws?: FakeAws
  env?: Record<string, string>
  fetch?: (url: string, init?: RequestInit) => Promise<Response>
  gh?: ((args: string[]) => { code: number; stdout: string }) | null
  bun?: (
    args: string[],
    options: { cwd?: string; env?: Record<string, string | undefined> }
  ) => { code: number }
  bunVersion?: string
  home?: string
  sleep?: (ms: number) => Promise<void>
} = {}) {
  const calls: Call[] = []
  const requests: { url: string; method: string; headers: Record<string, string>; body?: string }[] = []
  const stdout: string[] = []
  const tmp = temp('milo-plugin-tmp-')
  let clock = Date.parse('2026-12-01T00:00:00Z')
  const io = {
    env: { PATH: process.env.PATH, HOME: home, XDG_STATE_HOME: join(home, 'state'), ...env } as Record<
      string,
      string | undefined
    >,
    home,
    tmp,
    pluginRoot: PLUGIN_ROOT,
    script: join(PLUGIN_ROOT, 'scripts/milo-setup.mjs'),
    now: () => clock,
    sleep: async (ms: number) => {
      clock += ms
      await sleep(ms)
    },
    uuid: (() => {
      let next = 0
      return () => `session-${++next}`
    })(),
    stdout: { write: (text: string) => (stdout.push(text), true) },
    alive: () => false,
    detached: [] as string[][],
    async detach(args: string[]) {
      io.detached.push(args)
      await main(args.slice(1), io)
      return 4242
    },
    async exec(
      program: string,
      args: string[],
      options: { cwd?: string; env?: Record<string, string | undefined>; input?: string } = {}
    ) {
      calls.push({
        program,
        args: [...args],
        ...(options.input ? { input: options.input } : {}),
        env: options.env,
      })
      if (program === 'git') return await realExec(program, args, options)
      if (program === 'aws') return aws.handle(args)
      if (program === 'gh') return gh ? { stderr: '', ...gh(args) } : { code: 127, stdout: '', stderr: '' }
      if (program === 'bun') {
        if (args[0] === '--version') return { code: 0, stdout: bunVersion + '\n', stderr: '' }
        return { stdout: '', stderr: '', ...bun(args, options) }
      }
      return { code: 127, stdout: '', stderr: '' }
    },
    async fetch(url: string, init: RequestInit = {}) {
      const headers = Object.fromEntries(Object.entries((init.headers ?? {}) as Record<string, string>))
      requests.push({
        url,
        method: init.method ?? 'GET',
        headers,
        ...(typeof init.body === 'string' ? { body: init.body } : {}),
      })
      return await fetch(url, init)
    },
  }
  aws.clock = io.now
  /** Run one subcommand as the skill would. */
  const run = async (...argv: string[]) => {
    const before = stdout.length
    const output = await main(argv, io)
    return { ...output, printed: stdout.slice(before).join('') } as Awaited<ReturnType<typeof main>> & {
      printed: string
    }
  }
  return { io, aws, calls, requests, stdout, run, tmp, home, printed: () => stdout.join('') }
}

/** Every file under `directory`, as text. */
export function filesUnder(directory: string): { path: string; text: string }[] {
  if (!existsSync(directory)) return []
  const found: { path: string; text: string }[] = []
  const visit = (path: string) => {
    for (const name of readdirSync(path, { withFileTypes: true })) {
      const full = join(path, name.name)
      if (name.isDirectory()) visit(full)
      else if (name.isFile()) found.push({ path: full, text: readFileSync(full, 'utf8') })
    }
  }
  visit(directory)
  return found
}
