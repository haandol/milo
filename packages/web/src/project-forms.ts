import { computed, ref, watch } from 'vue'
import { defaultWorkflow, type Project } from '@milo/core'
import { commands, type Console } from './console.js'
import { withCurrentKinds } from './check-kinds.js'
import { t } from './language'

const checkNames = (value: string) =>
  value
    .split('\n')
    .map((name) => name.trim())
    .filter(Boolean)

/** Polling may refresh displayed state, but edits keep the project revision the user began reviewing. */
function useProjectFormBasis(c: Console) {
  const reviewed = ref<Pick<Project, 'id' | 'revision' | 'profileId'> | null>(null)
  const stale = computed(
    () =>
      reviewed.value !== null &&
      (reviewed.value.id !== c.state.value?.project.id ||
        reviewed.value.revision !== c.state.value?.project.revision)
  )
  function capture() {
    const project = c.state.value?.project
    if (project && !reviewed.value)
      reviewed.value = { id: project.id, revision: project.revision, profileId: project.profileId }
    return reviewed.value
  }
  function clear() {
    reviewed.value = null
  }
  function reviewCurrent() {
    clear()
    capture()
  }
  return { reviewed, stale, capture, clear, reviewCurrent }
}

type SourceChoice = 'github' | 'codecommit'
const CODECOMMIT = /^https:\/\/codecommit\.[a-z0-9-]+\.amazonaws\.com$/
/** The default address of each source: GitHub's API, and the CodeCommit endpoint the installation allows. */
function sourceOrigin(choice: SourceChoice, allowed: readonly string[] = []): string {
  if (choice === 'github') return 'https://api.github.com'
  return allowed.find((origin) => CODECOMMIT.test(origin)) ?? ''
}

export function useRepositoryForm(c: Console) {
  const { newProject } = c
  const defaultOrigin = (choice: SourceChoice) => sourceOrigin(choice, c.settings.value?.origins)
  const name = ref(''),
    provider = ref<SourceChoice>('github'),
    origin = ref<string>(defaultOrigin('github')),
    repository = ref(''),
    branch = ref('main'),
    token = ref(''),
    roleArn = ref(''),
    externalId = ref(''),
    checks = ref(''),
    ci = ref(''),
    ontology = ref(true)
  // Settings can arrive after the form opens; they replace only an untouched default endpoint.
  watch(
    () => c.settings.value?.origins,
    (next, previous) => {
      if (origin.value === sourceOrigin(provider.value, previous))
        origin.value = sourceOrigin(provider.value, next)
    }
  )
  // Switching providers replaces only an untouched default endpoint and never carries a credential across.
  watch(provider, (next, previous) => {
    if (origin.value === defaultOrigin(previous)) origin.value = defaultOrigin(next)
    token.value = ''
    roleArn.value = ''
    externalId.value = ''
  })
  async function createProject() {
    const credential =
      provider.value === 'codecommit'
        ? { roleArn: roleArn.value, ...(externalId.value ? { externalId: externalId.value } : {}) }
        : { token: token.value }
    const result = await c.action<Project>(
      '/projects',
      {
        name: name.value,
        provider: provider.value,
        origin: origin.value,
        repository: repository.value,
        branch: branch.value,
        ...credential,
        checks: commands(checks.value),
        requiredCi: checkNames(ci.value),
        ontologyEnabled: ontology.value,
      },
      t`프로젝트를 연결했습니다. 기준선을 준비해 주세요.`
    )
    if (result) {
      token.value = ''
      roleArn.value = ''
      externalId.value = ''
      newProject.value = false
      await c.select(result.id)
    }
  }
  return {
    name,
    provider,
    origin,
    repository,
    branch,
    token,
    roleArn,
    externalId,
    checks,
    ci,
    ontology,
    createProject,
  }
}

export function useEventForm(c: Console) {
  const eventProvider = ref('github'),
    eventOrigin = ref('https://api.github.com'),
    scope = ref(''),
    eventToken = ref(''),
    username = ref(''),
    filter = ref('')
  async function connectEvents() {
    const result = await c.action(
      'event-connections',
      {
        provider: eventProvider.value,
        origin: eventOrigin.value,
        scope: scope.value,
        token: eventToken.value,
        filter: filter.value,
        ...(username.value ? { username: username.value } : {}),
      },
      t`이벤트 연결을 저장했습니다. 인증된 조회 결과를 확인해 주세요.`
    )
    if (result) eventToken.value = ''
  }
  return { eventProvider, eventOrigin, scope, eventToken, username, filter, connectEvents }
}

export function useProfileForm(c: Console) {
  const { state } = c
  const basis = useProjectFormBasis(c)
  const profileName = ref(''),
    profileChecks = ref(''),
    profileCi = ref(''),
    profileMinutes = ref(30),
    profileRounds = ref(3),
    instructions = ref(''),
    workflowText = ref('')
  function prepareWorkflow() {
    basis.capture()
    workflowText.value = JSON.stringify(
      defaultWorkflow(
        ['baseline', 'ontology', 'analysis', 'decision', 'change'],
        commands(profileChecks.value)
      ),
      null,
      2
    )
  }
  async function saveProfile() {
    if (!state.value) return
    const reviewed = basis.capture()
    if (!reviewed || reviewed.id !== state.value.project.id) return
    let workflow: unknown
    try {
      workflow = workflowText.value.trim() ? JSON.parse(workflowText.value) : undefined
    } catch {
      c.error.value = t`워크플로우 형식을 확인해 주세요. 편집한 내용과 검토 개정은 유지됩니다.`
      return
    }
    const result = await c.action(
      'profiles',
      {
        revision: reviewed.revision,
        name: profileName.value,
        checks: withCurrentKinds(
          commands(profileChecks.value),
          state.value.profiles.find((profile) => profile.id === reviewed.profileId)?.checks
        ),
        requiredCi: checkNames(profileCi.value),
        limits: { activeMs: profileMinutes.value * 60000, rounds: profileRounds.value },
        stages: ['baseline', 'ontology', 'analysis', 'decision', 'change'],
        harnessInstructions: instructions.value,
        extensions: [],
        parentId: reviewed.profileId,
        ...(workflow === undefined ? {} : { workflow }),
      },
      t`프로파일 후보를 저장했습니다. 내용을 확인한 뒤 적용하세요.`
    )
    if (result) basis.clear()
  }
  return {
    profileName,
    profileChecks,
    profileCi,
    profileMinutes,
    profileRounds,
    instructions,
    saveProfile,
    profileBasis: basis,
    workflowText,
    prepareWorkflow,
  }
}

export function useReconnectForm(c: Console) {
  const replacementToken = ref('')
  const replacementRoleArn = ref(''),
    replacementExternalId = ref('')
  const replacementBranch = ref(c.state.value?.project.connection.branch ?? 'main')
  const basis = useProjectFormBasis(c)
  async function reconnect() {
    const reviewed = basis.capture()
    if (!reviewed || reviewed.id !== c.state.value?.project.id) return
    const result = await c.action(
      'reconnect',
      {
        revision: reviewed.revision,
        branch: replacementBranch.value,
        ...(replacementToken.value ? { token: replacementToken.value } : {}),
        ...(replacementRoleArn.value
          ? {
              roleArn: replacementRoleArn.value,
              ...(replacementExternalId.value ? { externalId: replacementExternalId.value } : {}),
            }
          : {}),
      },
      t`연결을 갱신했습니다. 기준선을 다시 검토해 주세요.`
    )
    if (result) {
      replacementToken.value = ''
      replacementRoleArn.value = ''
      replacementExternalId.value = ''
      basis.clear()
    }
  }
  return {
    replacementToken,
    replacementRoleArn,
    replacementExternalId,
    replacementBranch,
    reconnect,
    reconnectBasis: basis,
  }
}
