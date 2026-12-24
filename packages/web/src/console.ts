import { ref, computed, inject, type InjectionKey } from 'vue'
import type {
  AuthConfigResponseMode,
  AuthConfigResponse,
  Baseline,
  Decision,
  EventConnection,
  Example,
  Feedback,
  Membership,
  VisibleProjectReviewer,
  Ontology,
  PolicyView,
  Profile,
  Project,
  Pull,
  Role,
  Run,
  SessionEndResponse,
  SessionRequest,
  SessionResponse,
  ToolReadiness,
  User,
  WorkRequest,
  Review,
  Evolution,
  EvaluationCase,
  Benchmark,
  FactoryDefinitionRecord,
  FactoryLoopDefinition,
  TensionMeasure,
  UiTestReport,
} from '@milo/core'
import { t } from './language.js'

export interface State {
  project: Project
  role: Role
  domainExpert?: boolean
  profiles: Profile[]
  baselines: Baseline[]
  ontologies: Ontology[]
  requests: WorkRequest[]
  decisions: Decision[]
  runs: Run[]
  pulls: Pull[]
  examples: Example[]
  evaluationCases: EvaluationCase[]
  benchmarks: Benchmark[]
  factoryDefinitions: FactoryDefinitionRecord[]
  factoryLoopDefinitions: FactoryLoopDefinition[]
  /** Each rubric revision with the activation problems and required validation cases the API decides. */
  policies: PolicyView[]
  eventConnections: EventConnection[]
  feedback: Feedback[]
  reviews: Review[]
  evolutions: Evolution[]
  members: (Membership & { name: string })[]
  /** Commit author emails are present only when the current member is an administrator. */
  reviewers: VisibleProjectReviewer[]
  /** That the project has a factory-definition draft; only an administrator reads its text. */
  factoryDraft?: { revision: number; digest: string; submittedBy: string; updatedAt: number } | null
  /** Writes whose outcome is unclear and that an administrator may settle as not applied; a merge's target is its PR. */
  unsettledWrites?: {
    id: string
    kind: 'publish' | 'integrate' | 'ci_repair' | 'merge'
    targetId: string
    state: 'sent' | 'unknown'
    revision: number
    updatedAt: number
  }[]
}

/**
 * The controls the server accepts for an improvement batch now: ending it, comparing its merged definition
 * again, and the committed points a redo may leave out.
 */
export interface BatchActions {
  end: boolean
  recompare: boolean
  leaveOut: string[]
}

/** The read-only dashboard: canvas and lists from canonical state, header values from CloudWatch. */
export type DashboardStage =
  | 'intake'
  | 'analysis'
  | 'decision'
  | 'plan'
  | 'change'
  | 'checks'
  | 'evaluation'
  | 'delivery'
  | 'tier'
  | 'approval'
  | 'fastlane'
  | 'merged'
export type DashboardItemState = 'active' | 'queued' | 'waiting_human' | 'stopped' | 'done'
export interface DashboardItem {
  key: string
  label: string
  title: string
  stage: DashboardStage
  state: DashboardItemState
  since: number
  activity: string
  reason: string | null
  requestId: string | null
  runId: string | null
  pullId: string | null
}
export interface DashboardView {
  project: { id: string; name: string }
  generatedAt: number
  stages: { id: DashboardStage; label: string }[]
  edges: { from: DashboardStage; to: DashboardStage; kind: 'flow' | 'repair' | 'feedback' }[]
  items: DashboardItem[]
  runs: {
    id: string
    kind: string
    status: string
    stage: string
    title: string | null
    rounds: number
    activeMs: number
    updatedAt: number
  }[]
  activity: { sequence: number; at: number; action: string; text: string }[]
  /** Each loop's tension pair over its own window, from Milo's records. */
  tension: {
    product: TensionMeasure
    factory: TensionMeasure
    productDays: number
    factoryDays: number
    /** The share of the product loop's ended requests whose token limit stopped them; null when none ended. */
    productTokenLimitEnded: number | null
    /**
     * Over the factory loop's window: the points of the batches activated in it, those only guidance enforces and
     * their share (null without points), and the product runs that failed on a check an activated batch added.
     */
    factoryEnforcement: {
      points: number
      guidance: number
      guidanceShare: number | null
      checkFailures: number
    }
  }
}
type DashboardValue = { value: number; reason: null } | { value: null; reason: string }
export interface DashboardMetrics {
  source: 'cloudwatch' | null
  consoleUrl: string | null
  values: Record<'inFlight' | 'awaitingHuman' | 'merged' | 'ciFirstPass' | 'spans', DashboardValue>
}

/**
 * A plain copy of displayed state that later refreshes leave alone: what the user began reviewing. Displayed
 * state is reactive, which `structuredClone` refuses, and it is JSON the API sent.
 */
export const snapshot = <T>(value: T): T => JSON.parse(JSON.stringify(value))

/** The message of a failed request, or `fallback` when what failed carries none. */
export const failureMessage = (caught: unknown, fallback: string) =>
  caught instanceof Error ? caught.message : fallback

/**
 * The installation's settings. The tool status is what the Code Runtime's probes last recorded for its current
 * image, and when; `tools` is null while no execution has checked them yet.
 */
export interface InstallationSettings {
  origins: string[]
  tools: ToolReadiness | null
  toolsCheckedAt: number | null
}

/** Responses are scoped to the captured project so late requests cannot mix project state. */
export function createConsole() {
  const authentication = ref<AuthConfigResponseMode>('local')
  const user = ref<User | null>(null),
    projects = ref<(Project & { role: Role })[]>([]),
    selected = ref(''),
    state = ref<State | null>(null)
  const error = ref(''),
    notice = ref(''),
    busy = ref(false),
    loading = ref(true),
    settings = ref<InstallationSettings | null>(null),
    settingsPending = ref(false)
  const area = ref<'projects' | 'requests' | 'runs' | 'policies' | 'dashboard'>('projects'),
    newProject = ref(false)
  const canWrite = computed(() => state.value?.role !== 'viewer'),
    isAdmin = computed(() => state.value?.role === 'admin'),
    /** Administrators and designated domain experts confirm business-model meaning. */
    ownsBusinessModel = computed(
      () =>
        state.value?.role === 'admin' || (state.value?.role === 'contributor' && !!state.value.domainExpert)
    )
  let refreshing = false,
    actionEpoch = 0
  async function api<T>(path: string, method = 'GET', body?: unknown): Promise<T> {
    const encoded = body === undefined ? undefined : JSON.stringify(body)
    const digest =
      encoded === undefined
        ? undefined
        : [...new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(encoded)))]
            .map((value) => value.toString(16).padStart(2, '0'))
            .join('')
    const response = await fetch('/api' + path, {
      method,
      credentials: 'same-origin',
      headers: {
        ...(body !== undefined
          ? { 'content-type': 'application/json', 'x-amz-content-sha256': digest! }
          : {}),
      },
      body: encoded,
    })
    const result = await response.json()
    if (!response.ok) {
      if (response.status === 401) {
        user.value = null
        state.value = null
        projects.value = []
      }
      throw new Error(result.error?.message ?? t`요청을 완료하지 못했습니다.`)
    }
    return result as T
  }
  async function refresh() {
    if (!user.value || refreshing) return
    const actorId = user.value.id
    refreshing = true
    try {
      const projectList = await api<{ projects: (Project & { role: Role })[] }>('/projects')
      if (user.value?.id !== actorId) return
      projects.value = projectList.projects
      if (!projects.value.some((project) => project.id === selected.value)) {
        state.value = null
        selected.value = projects.value[0]?.id ?? ''
      }
      if (selected.value) {
        const id = selected.value
        const next = await api<State>(`/projects/${id}/state`)
        if (user.value?.id === actorId && selected.value === id) state.value = next
      }
    } catch (caught) {
      if (user.value?.id === actorId) error.value = failureMessage(caught, t`상태를 불러오지 못했습니다.`)
    } finally {
      refreshing = false
    }
  }
  /** The console never waits for the settings: they only fill in the tool status and the default origins. */
  async function loadSettings() {
    const actorId = user.value?.id
    if (!actorId) return
    settingsPending.value = true
    try {
      const next = await api<InstallationSettings>('/settings')
      if (user.value?.id === actorId) settings.value = next
    } catch {
      /* Without settings the tool status stays hidden; the console still works. */
    } finally {
      if (user.value?.id === actorId) settingsPending.value = false
    }
  }
  async function initialize() {
    try {
      authentication.value = (await api<AuthConfigResponse>('/auth/config')).mode
      user.value = (await api<SessionResponse>('/session')).user
      void loadSettings()
      await refresh()
    } catch {
      /* A missing session shows the login form. */
    } finally {
      loading.value = false
    }
  }
  async function login(token: string) {
    busy.value = true
    error.value = ''
    try {
      const request: SessionRequest = { token }
      user.value = (await api<SessionResponse>('/session', 'POST', request)).user
      void loadSettings()
      await refresh()
    } catch (caught) {
      error.value = failureMessage(caught, t`로그인하지 못했습니다.`)
    } finally {
      busy.value = false
    }
  }
  async function logout() {
    await api<SessionEndResponse>('/session', 'DELETE')
    user.value = null
    state.value = null
    selected.value = ''
    projects.value = []
    settings.value = null
    settingsPending.value = false
  }
  async function select(id: string) {
    selected.value = id
    state.value = null
    error.value = ''
    notice.value = ''
    newProject.value = false
    await refresh()
  }
  async function action<T>(
    path: string,
    body: unknown = {},
    message = t`변경을 저장했습니다.`,
    method = 'POST'
  ): Promise<T | undefined> {
    busy.value = true
    error.value = ''
    notice.value = ''
    const id = selected.value
    const epoch = ++actionEpoch,
      actorId = user.value?.id
    try {
      let result: T | { deferred: true; jobId: string } = await api<T | { deferred: true; jobId: string }>(
        path.startsWith('/') ? path : `/projects/${id}/${path}`,
        method,
        body
      )
      if (
        result &&
        typeof result === 'object' &&
        'deferred' in result &&
        result.deferred === true &&
        'jobId' in result
      ) {
        const jobId = String(result.jobId)
        notice.value = t`작업을 등록했습니다. 처리 결과를 확인하고 있습니다.`
        // The queued job no longer holds the form submission lock; pause/cancel and other actions stay usable.
        if (epoch === actionEpoch) busy.value = false
        for (;;) {
          await new Promise((resolve) => setTimeout(resolve, 1000))
          if (selected.value !== id || user.value?.id !== actorId) return undefined
          const job = await api<{ state: string; result: T; error: { message: string } | null }>(
            `/projects/${id}/control-jobs/${jobId}`
          )
          if (job.state === 'completed') {
            result = job.result
            break
          }
          if (['failed', 'cancelled', 'unknown'].includes(job.state))
            throw new Error(job.error?.message ?? t`작업 결과를 확인해야 합니다.`)
        }
      }
      if (selected.value === id && epoch === actionEpoch) notice.value = message
      await refresh()
      return result as T
    } catch (caught) {
      if (selected.value === id && epoch === actionEpoch)
        error.value = failureMessage(caught, t`작업을 완료하지 못했습니다.`)
      return undefined
    } finally {
      if (epoch === actionEpoch) busy.value = false
    }
  }
  const dashboard = (projectId: string) => api<DashboardView>(`/projects/${projectId}/dashboard`)
  const screens = (projectId: string, runId: string) =>
    api<{
      screens: {
        screenId: string | null
        route: string
        side: 'base' | 'candidate'
        status: 'captured' | 'failed'
        reason: string | null
        png: string | null
      }[]
    }>(`/projects/${projectId}/runs/${runId}/screens`)
  /**
   * The UI test report of the run's latest evaluation with its steps and the ids of its captures, but no image;
   * null when the run shows none or the stored report is not that evaluation's.
   */
  const uiTests = (projectId: string, runId: string) =>
    api<{ report: UiTestReport | null }>(`/projects/${projectId}/runs/${runId}/ui-tests`)
  /** One UI test capture of the run with its image; the image is null unless the capture is this run's. */
  const uiTestScreen = (projectId: string, runId: string, screenId: string) =>
    api<{ screenId: string; png: string | null }>(
      `/projects/${projectId}/runs/${runId}/ui-tests/screens/${encodeURIComponent(screenId)}`
    )
  /** What the current member may do with an improvement batch now, as the server decides each request. */
  const batchActions = (projectId: string, runId: string) =>
    api<BatchActions>(`/projects/${projectId}/runs/${runId}/improvement/actions`)
  const dashboardMetrics = (projectId: string) =>
    api<DashboardMetrics>(`/projects/${projectId}/dashboard/metrics`)
  return {
    authentication,
    user,
    projects,
    selected,
    state,
    error,
    notice,
    busy,
    loading,
    settings,
    settingsPending,
    area,
    newProject,
    canWrite,
    isAdmin,
    ownsBusinessModel,
    initialize,
    login,
    logout,
    select,
    refresh,
    action,
    api,
    dashboard,
    dashboardMetrics,
    screens,
    uiTests,
    uiTestScreen,
    batchActions,
  }
}
export type Console = ReturnType<typeof createConsole>
export const consoleKey: InjectionKey<Console> = Symbol('milo-console')
export function useConsole(): Console {
  const context = inject(consoleKey)
  if (!context) throw new Error('Console provider missing')
  return context
}

export function commands(text: string) {
  return text
    .split('\n')
    .filter((line) => line.trim())
    .map((line, index) => {
      const tokens = line.match(/(?:[^\s"']+|"[^"]*"|'[^']*')+/g) ?? []
      return {
        name: t`검사 ${index + 1}`,
        command: tokens.map((token) => token.replace(/^(["'])(.*)\1$/, '$2')),
      }
    })
}
