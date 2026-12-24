import { z } from 'zod'
import type { DevelopmentCheck, Entity } from './model.js'
import { patternScheduleSchema, type PatternSchedule } from './pattern-schedule.js'
import {
  MAX_CONCURRENCY,
  MAX_TOKEN_LIMIT,
  ROUTE_PATTERN,
  STALL_MS,
  UI_ACCOUNT_NAME,
  checkSchema,
  uiAssertSchema,
  uiTargetSchema,
} from './schemas.js'
import { TICKET_REVIEW_LABEL } from './ticket-review.js'

/**
 * The factory definition a project keeps in its own repository: YAML front matter for settings and a
 * Markdown body that is the work prompt template. It is untrusted repository input. It accepts the Symphony
 * workflow keys Milo can honour. Operational settings (polling, concurrency, Codex time limits) apply without
 * adoption; everything else becomes a profile candidate, and only an administrator's activation of that exact
 * candidate applies it.
 */
export const FACTORY_PATH = 'MILO.md'
/**
 * The same project's factory loop definition: the same format and adoption rules as `MILO.md`, for the loop that
 * improves the factory itself. The two goals differ only in the code they change and what they change it for.
 */
export const FACTORY_LOOP_PATH = '.milo/factory/MILO.md'
/** `product`: tickets become code changes. `factory`: recurring review findings become factory changes. */
export type FactoryGoal = 'product' | 'factory'
/** Bounds of a definition's limits: the service capacity, never an unbounded allowance. */
export const FACTORY_MAX_ROUNDS = 100
export const FACTORY_MAX_ACTIVE_MINUTES = 480
/** Bounds and defaults of the Symphony-compatible settings, in milliseconds where the name says so. */
export const FACTORY_TURNS = { default: 20, min: 1, max: 50 } as const
export const FACTORY_POLL_MS = { default: 60_000, min: 60_000, max: 600_000 } as const
export const FACTORY_RETRY_BACKOFF_MS = { default: 300_000, min: 10_000, max: 3_600_000 } as const
export const FACTORY_STALL_MS = { default: STALL_MS, min: 60_000, max: 1_800_000 } as const
export const FACTORY_TURN_TIMEOUT_MS = { default: 3_600_000, min: 60_000, max: 3_600_000 } as const
export const FACTORY_READ_TIMEOUT_MS = { default: 5_000, min: 1_000, max: 60_000 } as const
export const FACTORY_HOOK_TIMEOUT_MS = { default: 60_000, min: 1_000, max: 600_000 } as const
/** The most language tools a definition declares: each one is installed before every round that uses them. */
export const FACTORY_TOOLS_MAX = 10
const HOOK_MAX = 20_000
const LIST_MAX = 50

const stateName = z.string().trim().min(1).max(100)
const stateList = z.array(stateName).max(LIST_MAX)
/** A required label, trimmed. A blank one stays: as in Symphony it matches no ticket, so no work starts. */
const label = z.string().trim().max(100)
const labelList = z.array(label).max(LIST_MAX)
/** An integer inside one of the bounds above. */
export const within = (bounds: { min: number; max: number }) =>
  z.number().int().min(bounds.min).max(bounds.max)
const concurrency = z.number().int().min(1).max(MAX_CONCURRENCY)
const hookScript = z.string().min(1).max(HOOK_MAX)

/** An empty list or map a definition writes is its way to clear a setting, so it reads as null. */
function emptied(value: unknown): unknown {
  return value !== null && typeof value === 'object' && Object.keys(value).length === 0 ? null : value
}
/**
 * A definition key: absent inherits the active profile's value, an empty value (null, an empty list or map)
 * clears it, and anything else must be a valid value.
 */
const clearable = <T extends z.ZodType>(schema: T) => z.preprocess(emptied, schema.nullable()).optional()
/**
 * Symphony also writes a list of names as one comma-separated string; a string naming nothing stays invalid. Blank
 * parts are dropped, except where a blank name has a meaning of its own (`blanks: 'keep'`).
 */
const names = <T extends z.ZodType>(item: T, blanks: 'drop' | 'keep' = 'drop') =>
  z.preprocess(
    (value) =>
      typeof value === 'string' && value.split(',').some((part) => part.trim())
        ? value
            .split(',')
            .map((part) => part.trim())
            .filter((part) => blanks === 'keep' || part)
        : value,
    z.array(item).max(LIST_MAX)
  )
/** Symphony also writes an integer setting as a string of digits; anything else is returned as it is. */
function integerOf(value: unknown): unknown {
  return typeof value === 'string' && /^\s*-?\d+\s*$/.test(value) ? Number(value) : value
}
const integer = <T extends z.ZodType>(schema: T) => z.preprocess(integerOf, schema)
/**
 * A Symphony integer setting. Symphony takes any positive integer, and reading a definition moves one outside
 * Milo's range to the nearest bound (`readableDefinition`), so only a value Symphony refuses fails here.
 */
const symphonyWithin = (bounds: { min: number; max: number }) =>
  integer(
    z
      .number()
      .int()
      .min(bounds.min, 'must be a positive integer')
      .max(bounds.max, `must be at most ${bounds.max}`)
  )
/** The stall time Milo pins for a run's executions: 0 turns quiet-time stall judgement off. */
export const stallTime = z.union([z.literal(0), within(FACTORY_STALL_MS)])
const route = z.string().max(500).regex(ROUTE_PATTERN, 'a route is an absolute path such as /orders')
const writeStates = z
  .object({
    ticketReviewed: stateName.optional(),
    started: stateName.optional(),
    review: stateName.optional(),
    done: stateName.optional(),
  })
  .strict()
const landing = z
  .object({ enabled: z.boolean().optional(), ciRetries: z.number().int().min(0).max(1).optional() })
  .strict()
const preview = z
  .object({
    command: z.array(z.string().min(1).max(4000)).min(1).max(100),
    port: z.number().int().min(1024).max(65535),
    routes: z.array(route).min(1).max(5),
    readySeconds: z.number().int().min(1).max(120).optional(),
  })
  .strict()
/** The most test accounts a UI test declares. */
export const UI_TEST_ACCOUNTS_MAX = 5
/** The seed command's time limit in seconds. */
export const UI_TEST_SEED_SECONDS = { default: 60, min: 1, max: 300 } as const
/** A test account's value: a local fixture, never a secret, and never a control character. */
const FIXTURE_TEXT = String.raw`^[^\x00-\x1f\x7f]+$`
const fixtureText = z
  .string()
  .min(1)
  .max(200)
  .regex(new RegExp(FIXTURE_TEXT), 'a value holds no control characters')
const uiTestAccount = z.object({ username: fixtureText, password: fixtureText }).strict()
const uiTestAccounts = z
  .record(z.string(), uiTestAccount)
  .superRefine((accounts, context) => {
    const names = Object.keys(accounts)
    if (names.length > UI_TEST_ACCOUNTS_MAX)
      context.addIssue({ code: 'custom', message: `at most ${UI_TEST_ACCOUNTS_MAX} accounts` })
    for (const name of names)
      if (!UI_ACCOUNT_NAME.test(name))
        context.addIssue({
          code: 'custom',
          path: [name],
          message: 'an account name is lowercase letters, digits and "-"',
        })
  })
  .meta({ maxProperties: UI_TEST_ACCOUNTS_MAX, propertyNames: { pattern: UI_ACCOUNT_NAME.source } })
/** The administrator's sign-in the runner performs before a test that names an account. */
const uiTestLogin = z
  .object({
    route,
    username: uiTargetSchema,
    password: uiTargetSchema,
    submit: uiTargetSchema,
    success: uiAssertSchema.optional(),
  })
  .strict()
/**
 * A UI test report lane over the preview: the local seed accounts, the command that creates them in the started
 * app, and the declared login. Review evidence only; the accounts are local fixture values, never secrets.
 */
const uiTest = z
  .object({
    seed: preview.shape.command.optional(),
    seedSeconds: within(UI_TEST_SEED_SECONDS).optional(),
    accounts: uiTestAccounts.optional(),
    login: uiTestLogin.optional(),
  })
  .strict()

/**
 * Workspace hooks of an adopted profile. They run inside the task session's isolation, with egress only through
 * the filtering proxy to public addresses, never with secrets or Milo/AWS credentials.
 */
export const factoryHooksSchema = z
  .object({
    afterCreate: hookScript.optional(),
    beforeRun: hookScript.optional(),
    afterRun: hookScript.optional(),
    beforeRemove: hookScript.optional(),
    timeoutMs: within(FACTORY_HOOK_TIMEOUT_MS).optional(),
  })
  .strict()

/**
 * A mise registry short name. A backend prefix (`asdf:`, `ubi:`, `github:`, `vfox:` …), a plugin URL and a path
 * all need a `:` or a `/`, so none of them is a name: a declared tool always comes from mise's own registry, which
 * refuses a name it does not list.
 */
const LANGUAGE_TOOL_NAME = /^[a-z0-9][a-z0-9.-]{0,63}$/
/**
 * An explicit version or version prefix, such as `3.13`, `21` or `temurin-21`. A moving alias (`latest`, `lts`,
 * `stable`, `system`) holds no digit, and mise's own selectors (`ref:`, `path:`, `prefix:`) need a `:`, so a
 * definition can name neither.
 */
const toolVersion = z
  .string({ error: 'a version is a quoted string such as "3.13"' })
  .max(64)
  .regex(/^[A-Za-z0-9][A-Za-z0-9.+-]*$/, 'a version holds only letters, digits, ".", "+" and "-"')
  .refine((version) => /\d/.test(version), 'a version names explicit numbers, never an alias such as latest')
  .meta({ allOf: [{ pattern: '\\d' }] })

/**
 * Language tools of an adopted profile, by mise registry name and version. The runner installs exactly these,
 * outside the workspace and with the hooks' isolation, before the hooks of a modifying round and for an
 * evaluation's probes; a repository's own tool version files never install anything.
 */
export const factoryToolsSchema = z
  .record(z.string(), toolVersion)
  .superRefine((tools, context) => {
    const names = Object.keys(tools)
    if (names.length > FACTORY_TOOLS_MAX)
      context.addIssue({ code: 'custom', message: `at most ${FACTORY_TOOLS_MAX} tools` })
    for (const name of names)
      if (!LANGUAGE_TOOL_NAME.test(name))
        context.addIssue({
          code: 'custom',
          path: [name],
          message: 'a tool is a mise registry name such as python, never a backend, URL or path',
        })
  })
  .meta({ maxProperties: FACTORY_TOOLS_MAX, propertyNames: { pattern: LANGUAGE_TOOL_NAME.source } })
export type FactoryTools = z.infer<typeof factoryToolsSchema>

/**
 * The observed tension pair of a loop: the goal it works for and the cost that pulls against it, over a window.
 * Observation only: it never decides a pull request, a tier, a merge or an activation.
 */
export const METRIC_GOALS = ['completion_rate', 'ci_first_pass'] as const
export const METRIC_TENSIONS = ['cost', 'rounds'] as const
export const FACTORY_METRIC_WINDOW_DAYS = { default: 7, min: 1, max: 90 } as const
export const factoryMetricsSchema = z
  .object({
    goal: z.enum(METRIC_GOALS),
    tension: z.enum(METRIC_TENSIONS),
    windowDays: within(FACTORY_METRIC_WINDOW_DAYS),
  })
  .strict()
export type FactoryMetrics = z.infer<typeof factoryMetricsSchema>
/** Both loops' default tension: the share of ended requests that merged against tokens and active time. */
export const DEFAULT_METRICS: FactoryMetrics = {
  goal: 'completion_rate',
  tension: 'cost',
  windowDays: FACTORY_METRIC_WINDOW_DAYS.default,
}

/**
 * A loop's tension pair over a window, from the canonical records alone. Completion is the share of the requests
 * whose work ended in the window that merged; cost is the model tokens and active time spent per merged request.
 * The Factory Milo loop counts its own pattern reviews, improvement work and comparisons into the cost, since the
 * factory it improves pays for them. Every value is null where nothing ended, never 0 or success.
 */
export interface TensionMeasure {
  goal: FactoryMetrics['goal']
  tension: FactoryMetrics['tension']
  /** Requests whose work ended in the window, and those of them that merged. */
  ended: number
  completed: number
  completionRate: number | null
  /** Merged requests whose first published head passed every required CI, among those where it is known. */
  ciFirstPass: number | null
  tokensPerCompleted: number | null
  activeMsPerCompleted: number | null
  roundsPerCompleted: number | null
}

/**
 * Settings that travel with an adopted profile: ticket write-back and selection, landing, previews, the turn and
 * retry limits, workspace hooks and language tools. These change only through an administrator's activation.
 */
export const factorySettingsSchema = z
  .object({
    tracker: z
      .object({
        writeBack: z.boolean().optional(),
        states: writeStates.optional(),
        /** Ticket states in which work starts and continues; absent means every received ticket is eligible. */
        activeStates: stateList.optional(),
        /** Ticket states that end work. */
        terminalStates: stateList.optional(),
        /**
         * Labels a ticket must all carry for work to start or continue. Milo's ticket review label is not one: a ticket
         * gets it only once its review passed, and the review needs the ticket taken in first.
         */
        requiredLabels: labelList
          .refine((labels) => !labels.some((name) => normalizeTicketName(name) === TICKET_REVIEW_LABEL), {
            message: `${TICKET_REVIEW_LABEL} is Milo's ticket review label and cannot be a required label`,
          })
          .meta({ not: { contains: { pattern: reviewLabelPattern() } } })
          .optional(),
      })
      .strict()
      .optional(),
    landing: landing.optional(),
    preview: preview.optional(),
    /** A UI test report lane over the preview; review evidence only. */
    uiTest: uiTest.optional(),
    agent: z
      .object({
        /** Turns one round may take on the same Codex thread. */
        maxTurns: within(FACTORY_TURNS).optional(),
        /** The cap of the exponential wait before an infrastructure retry. */
        retryBackoffMaxMs: within(FACTORY_RETRY_BACKOFF_MS).optional(),
      })
      .strict()
      .optional(),
    hooks: factoryHooksSchema.optional(),
    tools: factoryToolsSchema.optional(),
    metrics: factoryMetricsSchema.optional(),
  })
  .strict()
export type FactorySettings = z.infer<typeof factorySettingsSchema>

/**
 * The repository file: Milo keys plus the Symphony keys Milo honours, in Symphony's own spelling. Every key may be
 * left out to keep the active profile's value or written empty to clear it (see `clearable`).
 */
export const factoryDefinitionSchema = z
  .object({
    name: clearable(z.string().trim().min(1).max(200)),
    checks: clearable(z.array(checkSchema).max(30)),
    requiredCi: clearable(z.array(z.string().min(1).max(200)).max(100)),
    limits: clearable(
      z
        .object({
          rounds: clearable(z.number().int().min(1).max(FACTORY_MAX_ROUNDS)),
          activeMinutes: clearable(z.number().int().min(1).max(FACTORY_MAX_ACTIVE_MINUTES)),
          tokens: clearable(z.number().int().min(1).max(MAX_TOKEN_LIMIT)),
        })
        .strict()
    ),
    tracker: clearable(
      z
        .object({
          writeBack: clearable(z.boolean()),
          states: clearable(
            z
              .object({
                ticketReviewed: clearable(stateName),
                started: clearable(stateName),
                review: clearable(stateName),
                done: clearable(stateName),
              })
              .strict()
          ),
          active_states: clearable(names(stateName)),
          terminal_states: clearable(names(stateName)),
          required_labels: clearable(names(label, 'keep')),
        })
        .strict()
    ),
    landing: clearable(
      z
        .object({
          enabled: clearable(z.boolean()),
          ciRetries: clearable(landing.shape.ciRetries.unwrap()),
        })
        .strict()
    ),
    preview: clearable(
      z
        .object({
          command: clearable(preview.shape.command),
          port: clearable(preview.shape.port),
          routes: clearable(preview.shape.routes),
          readySeconds: clearable(preview.shape.readySeconds.unwrap()),
        })
        .strict()
    ),
    /** One value like `tools`: it replaces the inherited UI test whole. */
    uiTest: clearable(uiTest),
    polling: clearable(z.object({ interval_ms: clearable(symphonyWithin(FACTORY_POLL_MS)) }).strict()),
    agent: clearable(
      z
        .object({
          max_concurrent_agents: clearable(symphonyWithin({ min: 1, max: MAX_CONCURRENCY })),
          max_concurrent_agents_by_state: clearable(z.record(stateName, integer(concurrency))),
          max_turns: clearable(symphonyWithin(FACTORY_TURNS)),
          max_retry_backoff_ms: clearable(symphonyWithin(FACTORY_RETRY_BACKOFF_MS)),
        })
        .strict()
    ),
    codex: clearable(
      z
        .object({
          stall_timeout_ms: clearable(integer(stallTime)),
          turn_timeout_ms: clearable(symphonyWithin(FACTORY_TURN_TIMEOUT_MS)),
          read_timeout_ms: clearable(symphonyWithin(FACTORY_READ_TIMEOUT_MS)),
        })
        .strict()
    ),
    hooks: clearable(
      z
        .object({
          after_create: clearable(hookScript),
          before_run: clearable(hookScript),
          after_run: clearable(hookScript),
          before_remove: clearable(hookScript),
          timeout_ms: clearable(symphonyWithin(FACTORY_HOOK_TIMEOUT_MS)),
        })
        .strict()
    ),
    /** The map is one value: it replaces the inherited tools whole, so a tool it leaves out is not installed. */
    tools: clearable(factoryToolsSchema),
    /** The factory goal's pattern review schedule. */
    schedule: clearable(patternScheduleSchema),
    /** The loop's tension pair; each key left out inherits, the defaults filling what nothing set. */
    metrics: clearable(
      z
        .object({
          goal: clearable(z.enum(METRIC_GOALS)),
          tension: clearable(z.enum(METRIC_TENSIONS)),
          window_days: clearable(symphonyWithin(FACTORY_METRIC_WINDOW_DAYS)),
        })
        .strict()
    ),
  })
  .strict()

/** A Symphony number outside the range Milo takes, and the bound it was moved to. */
export interface FactoryAdjustment {
  key: string
  value: number
}

/** Ticket states and labels compare after trimming and lowercasing; the provider's spelling is kept elsewhere. */
/**
 * The contract form of a name that normalizes to Milo's ticket review label: each letter in either case (a
 * Kelvin sign lowercases to k), with the whitespace `trim` removes around it.
 */
function reviewLabelPattern(): string {
  const letters = [...TICKET_REVIEW_LABEL].map((character) =>
    /[a-z]/.test(character)
      ? `[${character.toUpperCase()}${character}${character === 'k' ? '\\u212A' : ''}]`
      : character.replace(/[-.]/g, (symbol) => `\\${symbol}`)
  )
  return `^\\s*${letters.join('')}\\s*$`
}

export function normalizeTicketName(value: string): string {
  return value.trim().toLowerCase()
}

/**
 * Operational settings: applied without an administrator's adoption because they change neither authority,
 * budget, verification nor the agent's instructions. Absent values mean the installation default.
 */
export interface FactoryOperations {
  pollIntervalMs: number | null
  maxConcurrent: number | null
  /** Keyed by normalized ticket state. */
  maxConcurrentByState: Record<string, number>
  /** 0 turns quiet-time stall judgement off. */
  stallMs: number | null
  turnTimeoutMs: number | null
  readTimeoutMs: number | null
}

/**
 * The factory goal's adopted settings: when the pattern review runs, the allowance of the pattern review and
 * of each improvement request, checks every improvement build runs besides the product's registered checks, the
 * turn and retry limits, workspace hooks and language tools, and the work prompt template. Without an active one
 * the schedule is off and Milo's default instructions and limits apply.
 */
export interface FactoryLoopSettings {
  schedule: Omit<PatternSchedule, 'setAt'> | null
  limits: import('./model.js').Limits
  checks: DevelopmentCheck[]
  agent?: NonNullable<FactorySettings['agent']>
  hooks?: FactorySettings['hooks']
  tools?: FactorySettings['tools']
  /** The loop's tension pair; absent means `DEFAULT_METRICS`. */
  metrics?: FactoryMetrics
  /** The body: a strict template over the improvement request (`issue`) and `attempt`; empty for the default. */
  instructions: string
}

/** A factory loop definition a project's `.milo/factory/MILO.md` yielded, active once an administrator chose it. */
export interface FactoryLoopDefinition extends Entity, FactoryLoopSettings {
  name: string
  source: FactorySource
  /** The definition active when this one was built: the one it inherits omitted keys from. */
  parentId: string | null
}

/** What Milo last observed of a project's definition of one goal on its default branch. */
export interface FactoryDefinitionRecord extends Entity {
  goal: FactoryGoal
  path: string
  /** The default-branch commit the observation read. */
  commit: string
  /** The definition file's digest, or null when the branch has none. */
  digest: string | null
  /**
   * `proposed`: a new profile candidate; `unchanged`: an existing candidate already holds this content;
   * `applied`: only operational settings changed and they were applied without a candidate; `held`: an
   * improvement batch changed this definition, so it becomes no profile candidate of its own and only that
   * batch's bundle activates it, after the batch's comparison (`problems` says why).
   */
  status: 'absent' | 'proposed' | 'unchanged' | 'applied' | 'invalid' | 'held'
  problems: string[]
  /** The candidate: a profile for the product goal, an factory loop definition for the factory goal. */
  profileId: string | null
  /**
   * The MILO.md digests every observation of this project recorded `held`, kept across later observations: a
   * definition held as the merged one while an improvement batch waited for its decision stays that batch's,
   * so no profile of it is selected outside a bundle after the batch was decided either. A definition the
   * project had before the batch started is never held, so it is never kept here.
   */
  heldDigests?: string[]
  /**
   * The profile active when the definition was judged. A candidate inherits from it, so the same commit is
   * judged again once another profile is active.
   */
  activeProfileId?: string | null
  observedAt: number
  /**
   * The operational settings in effect for the project: the last valid definition's, or null (installation
   * defaults) when the branch has no definition. An invalid definition keeps the previous value.
   */
  operations?: FactoryOperations | null
  /**
   * Keys the definition carried that had no effect: the Symphony keys Milo does not take, unknown keys and the
   * per-state concurrency entries Symphony ignores.
   */
  ignored?: string[]
  /** Symphony numbers outside Milo's ranges, each with the bound it was moved to. */
  adjusted?: FactoryAdjustment[]
  /**
   * sha256 of the definition's text, null when it could not be read as text: a definition compared before it was
   * published is recognized by it once merged, whatever digest the provider gives the file.
   */
  contentDigest?: string | null
}

/** The provenance a profile candidate made from a repository definition keeps. */
export interface FactorySource {
  path: string
  commit: string
  /** The provider's digest of the file. */
  digest: string
  /**
   * sha256 of the file's text, the same whichever provider reads it: a definition an improvement request built
   * and compared before it was published is recognized by it once a person merges it.
   */
  contentDigest?: string
}

/**
 * A factory definition an administrator submitted for a project whose branch may have none yet. It is untrusted
 * input and has no effect of its own: only a baseline run verifies it, and only the `MILO.md` an administrator
 * merges through the reviewed initialization pull request becomes a profile candidate.
 */
export interface FactoryDraft extends Entity {
  /** The definition text, front matter and body, as submitted. */
  text: string
  /** sha256 of `text`. */
  digest: string
  /** Who submitted this revision. */
  submittedBy: string
}

export const FACTORY_CHECK_EXCLUSIONS = ['tool_missing', 'network', 'failed', 'timed_out'] as const
/**
 * Why a verified check is left out of the definition Milo registers: its tool could not be installed or found,
 * it needs the network or an external service, it failed, or it did not end in time.
 */
export type FactoryCheckExclusion = (typeof FACTORY_CHECK_EXCLUSIONS)[number]
/** How each exclusion reads in the candidate definition and on the console. */
export const FACTORY_CHECK_EXCLUSION_LABELS: Record<FactoryCheckExclusion, string> = {
  tool_missing: '도구 없음',
  network: '네트워크·외부 서비스 필요',
  failed: '실패',
  timed_out: '시간 초과',
}

/**
 * What a baseline run verifies of a factory definition in the registered checks' isolation: the checks it would
 * register, and the language tools and `after_create` hook that prepare them. `source` is the project's draft when
 * the baseline commit has no `MILO.md`, otherwise that commit's own definition.
 */
export interface FactoryVerificationInput {
  source: 'draft' | 'repository'
  /** sha256 of the verified definition's text. */
  digest: string
  checks: DevelopmentCheck[]
  afterCreate?: string
  /** The hooks' time limit, which the tool installation and `after_create` each have. */
  hookTimeoutMs?: number
  tools?: FactoryTools
}

/** One verified check: passed, or excluded with its reason and the step that decided it. */
export interface FactoryCheckVerification {
  name: string
  command: string[]
  status: 'passed' | 'excluded'
  reason: FactoryCheckExclusion | null
  /** `check` when the check itself ran; a preparation step's name when that step failed and the check never ran. */
  step: 'check' | 'installTools' | 'afterCreate'
  exitCode: number | null
  durationMs: number
}

/** What the runner established: the preparation steps it ran and each check's result, in the input's order. */
export interface FactoryVerificationOutput {
  digest: string
  preparation: import('./ports.js').HookResult[]
  checks: FactoryCheckVerification[]
}

/**
 * The verification evidence a baseline candidate keeps. `verified`: every check has a result; `invalid`: the
 * commit's own definition has errors (`problems`), so nothing ran; `missing`: the run returned no complete result.
 * `candidate` says whether the candidate's changes carry the `MILO.md` built from the draft; `noChecks` that no
 * check passed, so the definition it registers has none.
 */
export interface BaselineFactoryVerification {
  source: 'draft' | 'repository'
  digest: string
  status: 'verified' | 'invalid' | 'missing'
  problems: string[]
  preparation: import('./ports.js').HookResult[]
  checks: FactoryCheckVerification[]
  candidate: boolean
  noChecks: boolean
}
