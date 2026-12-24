<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import type {
  Evolution,
  EvolutionTarget,
  Review,
  Ontology,
  Profile,
  Decision,
  PatternPeriod,
  PeriodMeasure,
} from '@milo/core'
import { snapshot as copy, useConsole } from '../console'
import {
  awaitingAdministrator,
  enforcementLabels,
  formatTime,
  label,
  minutes,
  proposedEnforcement,
  tensionText,
} from '../display'
import WorkflowDetails from './WorkflowDetails.vue'
import BusinessModelDetails from './BusinessModelDetails.vue'
import WorkScopeDetails from './WorkScopeDetails.vue'
import { languageTag, say, t } from '../language'
const emit = defineEmits<{ inspectRun: [id: string] }>()
const c = useConsole(),
  { state, busy, isAdmin } = c
const reviewed = ref<Review | null>(null),
  bundle = ref<Evolution | null>(null)
const ontologyId = ref(''),
  baselineId = ref(''),
  profileId = ref(''),
  decisionIds = ref<string[]>([])
const projectRevision = ref(0),
  reworkRun = ref(''),
  reworkNote = ref('')
const bundleModels = ref<Ontology[]>([]),
  bundleProfiles = ref<Profile[]>([]),
  bundleDecisions = ref<Decision[]>([])
const latestReview = computed(() => state.value?.reviews.find((item) => item.id === reviewed.value?.id))
const latestBundle = computed(() => state.value?.evolutions.find((item) => item.id === bundle.value?.id))
const owned = (requestId: string | null) => {
  if (isAdmin.value) return true
  const request = state.value?.requests.find((item) => item.id === requestId)
  return (
    state.value?.role === 'contributor' &&
    !!request &&
    [request.initiatorId, request.assigneeId].includes(c.user.value?.id ?? '')
  )
}
const confirmationIds = computed(
  () =>
    bundle.value?.targets
      .filter((target) =>
        target.kind === 'decision'
          ? owned(bundleDecisions.value.find((decision) => decision.id === target.id)?.requestId ?? null)
          : isAdmin.value
      )
      .map((target) => target.id) ?? []
)
function selectReview(review: Review) {
  reviewed.value = copy(review)
  bundle.value = null
  ontologyId.value = ''
  baselineId.value = ''
  profileId.value = ''
  decisionIds.value = []
}
function selectBundle(value: Evolution) {
  bundle.value = copy(value)
  projectRevision.value = state.value?.project.revision ?? 0
  /** The bundle's targets of one kind: at their bundled revisions, or as they are once it was adopted. */
  const targeted = <T extends { id: string; revision: number }>(
    kind: 'ontology' | 'profile' | 'decision',
    items: T[] | undefined
  ) =>
    copy(
      items?.filter((item) =>
        value.targets.some(
          (t) =>
            t.kind === kind &&
            t.id === item.id &&
            (value.status === 'adopted' || t.revision === item.revision)
        )
      ) ?? []
    )
  bundleModels.value = targeted('ontology', state.value?.ontologies)
  bundleProfiles.value = targeted('profile', state.value?.profiles)
  bundleDecisions.value = targeted('decision', state.value?.decisions)
}
watch(
  () => state.value?.project.id,
  () => {
    reviewed.value = null
    bundle.value = null
    reworkRun.value = ''
    reworkNote.value = ''
  }
)
watch(latestReview, (value) => {
  if (
    value &&
    reviewed.value &&
    !reviewed.value.assessment &&
    value.evidenceDigest === reviewed.value.evidenceDigest
  )
    reviewed.value = copy(value)
})
async function runReview() {
  if (!reviewed.value) return
  await c.action(
    `reviews/${reviewed.value.id}/run`,
    { revision: reviewed.value.revision },
    t`남은 누적 한도로 리뷰를 요청했습니다.`
  )
}
async function prepare() {
  if (!reviewed.value || !state.value) return
  const targets: { kind: EvolutionTarget['kind']; id: string; revision: number }[] = []
  for (const [kind, id, values] of [
    ['ontology', ontologyId.value, state.value.ontologies],
    ['profile', profileId.value, state.value.profiles],
    ['baseline', baselineId.value, state.value.baselines],
  ] as const) {
    const target = values.find((item) => item.id === id)
    if (target) targets.push({ kind, id, revision: target.revision })
  }
  for (const id of decisionIds.value) {
    const target = state.value.decisions.find((item) => item.id === id)
    if (target) targets.push({ kind: 'decision', id, revision: target.revision })
  }
  const result = await c.action<Evolution>(
    `reviews/${reviewed.value.id}/evolutions`,
    {
      revision: reviewed.value.revision,
      targets,
      proposalIds: reviewed.value.assessment?.proposals.map((p) => p.id) ?? [],
    },
    t`관련 변경을 하나의 검토 묶음으로 저장했습니다.`
  )
  if (result && result.projectId === state.value?.project.id) selectBundle(result)
}
async function confirm() {
  if (!bundle.value) return
  const result = await c.action<Evolution>(
    `evolutions/${bundle.value.id}/confirm`,
    { revision: bundle.value.revision, targetIds: confirmationIds.value },
    t`표시된 대상 개정을 현재 권한으로 확인했습니다.`
  )
  if (result && result.projectId === state.value?.project.id) selectBundle(result)
}
const acknowledgeUnconfirmed = ref(false),
  patterns = ref<{ cause: string; requests: number; ready: boolean }[]>([])
/** The comparison the selected bundle's improvement batch started, the only one its activation reads. */
const bundleBenchmark = computed(() => {
  const batch = state.value?.runs.find((item) => item.improvement?.evolutionId === bundle.value?.id)
  return state.value?.benchmarks.find(
    (item) => item.id === batch?.improvement?.benchmarkId && item.evolutionId === bundle.value?.id
  )
})
const patternBundle = computed(
  () => state.value?.reviews.find((item) => item.id === bundle.value?.reviewId)?.kind === 'pattern'
)
/** The proposals of the project's completed pattern reviews that wait for the administrator outside a batch. */
const administratorQueue = computed(() =>
  (state.value?.reviews ?? [])
    .filter((item) => item.kind === 'pattern' && item.status === 'completed')
    .flatMap((item) => awaitingAdministrator(item).map((proposal) => ({ review: item, proposal })))
)
/** The selected pattern review's proposals waiting for the administrator, by id. */
const reviewedAwaiting = computed(() =>
  reviewed.value?.kind === 'pattern' ? awaitingAdministrator(reviewed.value).map((item) => item.id) : []
)
/** How many of the selected pattern review's batch proposals plan guidance only. */
const reviewedGuidance = computed(
  () =>
    reviewed.value?.assessment?.proposals.filter(
      (item) =>
        item.target === 'profile' &&
        !reviewedAwaiting.value.includes(item.id) &&
        proposedEnforcement(item) === 'guidance'
    ).length ?? 0
)
const weekdays = ['일', '월', '화', '수', '목', '금', '토']
const periods = ref<PatternPeriod[]>([])
const periodsLoaded = ref(false)
/** The project's factory goal: what `.milo/factory/MILO.md` last yielded and the definitions it proposed. */
const improvementRecord = computed(() =>
  state.value?.factoryDefinitions.find(
    (item) => item.goal === 'factory' && item.projectId === state.value?.project.id
  )
)
const activeImprovement = computed(() =>
  state.value?.factoryLoopDefinitions.find((item) => item.id === state.value?.project.factoryLoopDefinitionId)
)
const scheduleText = computed(() => {
  const current = activeImprovement.value?.schedule
  if (!current) return t`꺼짐`
  const when =
    current.unit === 'day'
      ? t`매일`
      : current.unit === 'week'
        ? t`매주 ${say(weekdays[current.weekday ?? 0])}요일`
        : t`매월 ${current.monthDay}일`
  return t`${when} ${current.time} (${current.timezone}) · 한도 ${Math.round(activeImprovement.value!.limits.activeMs / 60000)}분`
})
const outcomeText: Record<string, string> = {
  evaluating: '끝난 요청 평가 중',
  nothing: '평가할 작업 없음',
  collected: '반복 조건 미충족, 다음 주기로 넘김',
  started: '패턴 리뷰 시작',
  waiting: '이전 개선을 기다림',
}
/** How many findings of a period the pattern left out, by reason. */
function excludedReasons(period: PatternPeriod): Record<string, number> {
  const counts: Record<string, number> = {}
  for (const item of period.excluded ?? []) counts[item.reason] = (counts[item.reason] ?? 0) + 1
  return counts
}
function measureText(value: PeriodMeasure): string {
  const rounds = value.roundsPerMerged === null ? t`미확인` : value.roundsPerMerged.toFixed(1)
  const ci = value.ciFirstPass === null ? t`미확인` : `${Math.round(value.ciFirstPass * 100)}%`
  const unknown = value.ciUnknown ? t` (판정 불가 ${value.ciUnknown}건 제외)` : ''
  const pair = tensionText(value.tension)
  return t`${pair.goal} ↔ ${pair.tension} · 병합 요청 ${value.mergedRequests}건 · 요청당 라운드 ${rounds} · CI 첫 통과율 ${ci}${unknown}`
}
async function rollBack(profileId: string) {
  await c.action(
    `profiles/${profileId}/activate`,
    { revision: state.value?.project.revision ?? 0 },
    t`이전 프로파일로 되돌렸습니다.`
  )
}
async function activateFactoryLoop(id: string) {
  await c.action(
    `factory-loop-definitions/${id}/activate`,
    { revision: state.value?.project.revision ?? 0 },
    t`개선 정의를 적용했습니다. 다음 패턴 리뷰와 개선 요청부터 씁니다.`
  )
}
async function loadPeriods() {
  const id = state.value?.project.id
  if (!id) return
  periods.value = (
    await c.api<{
      periods: PatternPeriod[]
    }>(`/projects/${id}/pattern-periods`)
  ).periods
  periodsLoaded.value = true
}
async function loadPatterns() {
  const id = state.value?.project.id
  if (!id) return
  const result = await c.api<{ patterns: { cause: string; requests: number; ready: boolean }[] }>(
    `/projects/${id}/patterns`
  )
  patterns.value = result.patterns
}
/** Opens a period now: the requests ended since the last one are evaluated and recurring causes reviewed. */
async function startPattern() {
  await c.action('patterns', {}, t`끝난 요청을 평가하고 반복된 원인이 있으면 패턴 리뷰를 시작합니다.`)
  await loadPatterns()
}
async function activate() {
  if (!bundle.value) return
  const result = await c.action<Evolution>(
    `evolutions/${bundle.value.id}/activate`,
    {
      revision: bundle.value.revision,
      projectRevision: projectRevision.value,
      ...(acknowledgeUnconfirmed.value ? { acknowledgeUnconfirmed: true } : {}),
    },
    t`호환 개정을 함께 채택했습니다. 다음 실행에서 코드 반영을 확인합니다.`
  )
  if (result && result.projectId === state.value?.project.id) selectBundle(result)
}
async function rework() {
  if (!bundle.value) return
  const result = await c.action<Evolution>(
    `evolutions/${bundle.value.id}/rework`,
    { revision: bundle.value.revision, runId: reworkRun.value, description: reworkNote.value },
    t`사람 재작업을 원래 실행 근거와 함께 기록했습니다.`
  )
  if (result && result.projectId === state.value?.project.id) {
    selectBundle(result)
    reworkNote.value = ''
  }
}
</script>
<template>
  <section v-if="isAdmin" class="panel" :aria-label="t`패턴 리뷰`">
    <h2>{{ t`반복된 실행 방식의 원인` }}</h2>
    <p class="muted">
      {{
        t`같은 실행 방식 원인이 서로 다른 요청 2건 이상에서 나오면, 반복된 원인을 모두 하나의 패턴 리뷰로 묶어 개선 묶음 하나로 고칩니다. 지금 시작하면 직전 주기 이후 끝난 요청을 먼저 평가합니다.`
      }}
    </p>
    <div class="actions">
      <button :disabled="busy" @click="loadPatterns">{{ t`원인 집계 보기` }}</button>
      <button :disabled="busy" @click="startPattern">{{ t`패턴 리뷰 시작` }}</button>
    </div>
    <ul :aria-label="t`반복된 원인`">
      <li v-for="item in patterns" :key="item.cause">
        {{ t`${label(item.cause)} · 서로 다른 요청 ${item.requests}건` }}
        <span class="muted">{{ item.ready ? t`반복 조건 충족` : t`반복 조건 미충족` }}</span>
      </li>
    </ul>
    <template v-if="administratorQueue.length">
      <h3>{{ t`관리자 확인 대기` }}</h3>
      <p class="muted">
        {{
          t`지침 문장으로 고친 뒤 다시 나온 원인인데 기계적으로 확인할 수 없다는 개선점은 개선 묶음에 넣지 않습니다.`
        }}
      </p>
      <ul :aria-label="t`관리자 확인 대기`">
        <li v-for="item in administratorQueue" :key="item.review.id + item.proposal.id">
          {{
            t`${item.proposal.id} · 패턴 리뷰 ${item.review.id.slice(0, 8)} · ${say(item.proposal.after)} · 이유: ${say(item.proposal.noCheckReason ?? t`이유 미확인`)}`
          }}
        </li>
      </ul>
    </template>
    <h3>{{ t`개선 정의` }}</h3>
    <p class="muted">
      {{ t`저장소의` }} <code>.milo/factory/MILO.md</code
      >{{
        t`가 주기·한도·추가 검사·개선 지침을 정하고, 적용한 정의로 패턴 리뷰와 개선 요청이 실행됩니다. 주기: ${scheduleText}`
      }}
    </p>
    <p v-if="improvementRecord" class="small muted">
      {{
        t`커밋 ${improvementRecord.commit.slice(0, 7)} · ${
          improvementRecord.status === 'absent'
            ? t`기준 브랜치에 개선 정의가 없습니다. 기본 지침과 한도를 쓰고 주기는 꺼짐입니다.`
            : improvementRecord.status === 'invalid'
              ? t`개선 정의를 검증하지 못해 후보를 만들지 않았습니다.`
              : improvementRecord.status === 'proposed'
                ? t`새 개선 정의 후보를 만들었습니다. 검토 후 적용하세요.`
                : improvementRecord.status === 'applied'
                  ? t`Codex 시간 제한만 바뀌어 곧바로 반영했습니다.`
                  : t`이 내용의 정의가 이미 있습니다.`
        }`
      }}
      <template v-if="improvementRecord.ignored?.length">
        · {{ t`무시한 키` }} <code>{{ improvementRecord.ignored.join(', ') }}</code></template
      ><template v-if="improvementRecord.adjusted?.length">
        · {{ t`범위 끝값으로 맞춘 값` }}
        <code>{{
          improvementRecord.adjusted.map((item) => `${item.key}=${item.value}`).join(', ')
        }}</code></template
      >
    </p>
    <ul v-if="improvementRecord?.problems.length" class="small">
      <li v-for="problem in improvementRecord.problems" :key="problem">{{ say(problem) }}</li>
    </ul>
    <ul :aria-label="t`개선 정의`">
      <li v-for="definition in state?.factoryLoopDefinitions ?? []" :key="definition.id">
        {{
          t`${definition.name} · ${definition.source.commit.slice(0, 7)} · ${Math.round(definition.limits.activeMs / 60000)}분 · ${definition.limits.rounds}회`
        }}
        <span v-if="definition.id === state?.project.factoryLoopDefinitionId" class="badge">{{
          t`현재 사용`
        }}</span>
        <button v-else :disabled="busy" @click="activateFactoryLoop(definition.id)">{{ t`적용` }}</button>
      </li>
    </ul>
    <div class="actions">
      <button :disabled="busy" @click="loadPeriods">{{ t`주기 기록 보기` }}</button>
    </div>
    <p v-if="periodsLoaded && !periods.length" class="muted">{{ t`기록된 주기가 없습니다.` }}</p>
    <ul :aria-label="t`주기 기록`">
      <li v-for="period in periods" :key="period.id">
        {{
          t`${formatTime(period.to)} · ${period.trigger === 'administrator' ? t`관리자 시작` : t`주기`} · ${say(outcomeText[period.outcome] ?? period.outcome)} · 끝난 요청 ${period.requestIds.length}건`
        }}
        <template v-if="period.unevaluated?.length">
          · {{ t`한도나 권한으로 평가하지 못한 리뷰 ${period.unevaluated.length}건` }}</template
        >
        <ul
          v-if="period.unevaluated?.length && period.unevaluatedReasons"
          :aria-label="t`평가하지 못한 이유`"
        >
          <li v-for="id in period.unevaluated" :key="id">
            {{ id.slice(0, 8) }} · {{ say(period.unevaluatedReasons[id] ?? t`이유 미확인`) }}
          </li>
        </ul>
        <ul v-if="period.excluded?.length" :aria-label="t`반복 수에서 뺀 지적`">
          <li v-for="(count, reason) in excludedReasons(period)" :key="reason">
            {{ t`${say(reason)} · ${count}건` }}
          </li>
        </ul>
        <ul v-if="period.evaluationReviews?.length" :aria-label="t`평가 사례 검토 대기`">
          <li v-for="item in period.evaluationReviews" :key="item.reviewId + item.findingId">
            {{ t`평가 부정확 · ${item.summary} · 연결된 평가 사례 ${item.caseIds.length}건` }}
            <template v-for="kept in state?.evaluationCases ?? []" :key="kept.id">
              <button
                v-if="item.caseIds.includes(kept.id) && kept.status === 'active'"
                :disabled="busy"
                @click="
                  c.action(
                    `evaluation-cases/${kept.id}/archive`,
                    { revision: kept.revision, reason: `평가 부정확 지적: ${item.summary}`.slice(0, 4000) },
                    t`평가 사례를 보관했습니다.`
                  )
                "
              >
                {{ t`${kept.scenario.id} 보관` }}
              </button>
            </template>
          </li>
        </ul>
        <ul v-if="period.recurrences?.length" :aria-label="t`활성화한 개선 묶음`">
          <li v-for="item in period.recurrences" :key="item.evolutionId">
            {{ t`개선 묶음 ${item.evolutionId.slice(0, 8)}` }}
            <template v-if="item.state === 'rolled_back' && item.deactivatedAt !== null">
              · {{ t`되돌린 묶음(${formatTime(item.deactivatedAt)}에 이전 프로파일을 활성화함)` }}
            </template>
            <template v-else-if="item.state === 'superseded' && item.deactivatedAt !== null">
              · {{ t`다른 프로파일로 바뀐 묶음(${formatTime(item.deactivatedAt)})` }}
            </template>
            <ul :aria-label="t`개선점별 재발`">
              <li v-for="point in item.points" :key="point.pointId">
                {{
                  t`${point.pointId} · ${label(point.cause)} · 활성화 뒤 같은 원인이 다시 나온 요청 ${point.requestIds.length}건`
                }}
              </li>
            </ul>
            {{ t`활성화 전: ${measureText(item.before)}` }}<br />
            {{
              t`활성화 뒤${item.deactivatedAt !== null ? t`(묶음의 정의를 쓰던 동안)` : ''}: ${measureText(item.after)}`
            }}
            <template v-if="item.rollbackProfileId">
              <br />{{
                t`같은 원인이 서로 다른 요청 2건 이상에서 다시 나온 개선점이 있어 되돌리기를 제안합니다.`
              }}
              <button :disabled="busy" @click="rollBack(item.rollbackProfileId)">
                {{ t`이전 프로파일로 되돌리기` }}
              </button>
            </template>
          </li>
        </ul>
      </li>
    </ul>
  </section>
  <section v-if="state?.evaluationCases.length" class="panel" :aria-label="t`평가 사례`">
    <h2>{{ t`평가 사례` }}</h2>
    <p class="muted">
      {{ t`병합된 변경의 실행 근거 시나리오입니다. 실행 방식 비교에만 쓰며 제품 변경의 조건이 아닙니다.` }}
    </p>
    <article v-for="item in state.evaluationCases" :key="item.id" class="record">
      <h3>{{ item.scenario.id }} · {{ label(item.status) }}</h3>
      <p>{{ say(item.scenario.criterion) }}</p>
      <p v-if="item.archived" class="small">{{ t`보관 이유: ${say(item.archived.reason)}` }}</p>
      <button
        v-if="isAdmin && item.status === 'active'"
        :disabled="busy"
        @click="
          c.action(
            `evaluation-cases/${item.id}/archive`,
            { revision: item.revision, reason: '평가 부정확으로 보관합니다.' },
            t`평가 사례를 보관했습니다.`
          )
        "
      >
        {{ t`평가 부정확으로 보관` }}
      </button>
    </article>
  </section>
  <section class="panel" :aria-label="t`세션과 워크플로우 리뷰`">
    <h2>{{ t`세션·워크플로우 리뷰` }}</h2>
    <p class="muted">
      {{ t`종료된 작업의 책임·인계·검사를 검토하고, 채택한 개정의 다음 코드 결과를 확인합니다.` }}
    </p>
    <p v-if="!state?.reviews.length" class="empty compact">
      {{ t`작업이 종료되면 리뷰 대상과 남은 미확인 이유가 나타납니다.` }}
    </p>
    <button
      v-for="item in [...(state?.reviews ?? [])].reverse()"
      :key="item.id"
      class="list-item"
      @click="selectReview(item)"
    >
      <span class="record-title"
        ><strong>{{ label(item.kind) }} · {{ item.id.slice(0, 8) }}</strong
        ><span class="badge">{{ label(item.status) }}</span></span
      >
      <span class="small">{{
        t`${item.evidence.sessions.length}개 작업 · ${item.generation}차 리뷰 · ${say(item.assessment?.summary ?? item.reason ?? t`검토 대기`)}`
      }}</span>
    </button>
  </section>
  <section v-if="reviewed" class="panel" :aria-label="t`리뷰 상세`">
    <h2>{{ t`${label(reviewed.kind)} 상세` }}</h2>
    <p>
      {{
        t`리뷰 개정 ${reviewed.revision} · ${label(reviewed.status)} · 원래 반복 ${reviewed.iterationId.slice(0, 12)}`
      }}
    </p>
    <p v-if="reviewed.reason" class="notice">{{ say(reviewed.reason) }}</p>
    <div class="actions">
      <button
        v-if="owned(reviewed.requestId)"
        :disabled="busy || reviewed.status === 'queued'"
        @click="runReview"
      >
        {{ reviewed.assessment ? t`같은 근거 재리뷰` : t`리뷰 실행` }}
      </button>
      <button
        v-if="latestReview && latestReview.revision !== reviewed.revision"
        @click="selectReview(latestReview)"
      >
        {{ t`최신 리뷰 개정 보기` }}
      </button>
    </div>
    <details>
      <summary>{{ t`고정 입력과 실제 실행 근거` }}</summary>
      <article v-for="session in reviewed.evidence.sessions" :key="session.runId" class="record">
        <h3>{{ label(session.kind) }} · {{ session.runId.slice(0, 8) }}</h3>
        <button @click="emit('inspectRun', session.runId)">{{ t`원래 실행 열기` }}</button>
        <p>
          {{
            t`${label(session.status)} · ${session.request?.title ?? t`프로젝트 이해`} · 기준 ${session.sourceSha.slice(0, 12)}`
          }}
        </p>
        <p>
          {{
            t`모델 ${session.ontologyId?.slice(0, 8) ?? t`사용 안 함·미확인`} · 프로파일 ${say(session.profile.name)} / ${session.profile.revision}`
          }}
        </p>
        <p>
          {{
            t`담당 경계: ${session.analysis?.workScope?.contexts.map((c) => c.name).join(', ') || t`근거 확인 필요`}`
          }}
        </p>
        <p v-for="check in session.checks" :key="check.name">
          {{ t`${check.name} · ${label(check.status)} · 종료 ${check.exitCode ?? t`미확인`}` }}
        </p>
        <details v-if="session.attempts?.length">
          <summary>{{ t`라운드별 검사와 실패 이력` }}</summary>
          <article v-for="attempt in session.attempts" :key="attempt.round">
            <h4>{{ t`${attempt.round}회차` }}</h4>
            <p>{{ say(attempt.summary) }}</p>
            <p v-for="check in attempt.checks" :key="check.name">
              {{ check.name }} · {{ label(check.status) }}
            </p>
          </article>
        </details>
        <details v-if="session.changes.length">
          <summary>{{ t`실제 변경 ${session.changes.length}개` }}</summary>
          <div v-for="change in session.changes" :key="change.path">
            <h4>{{ change.path }}</h4>
            <pre>{{ change.content ?? t`삭제` }}</pre>
          </div>
        </details>
      </article>
      <p v-for="reason in reviewed.evidence.missing" :key="reason" class="notice">{{ say(reason) }}</p>
    </details>
    <template v-if="reviewed.assessment">
      <p>{{ reviewed.assessment.summary }}</p>
      <dl class="facts">
        <div>
          <dt>{{ t`업무 모델 영향` }}</dt>
          <dd>
            {{ label(reviewed.assessment.impacts.ontology.status) }} ·
            {{ say(reviewed.assessment.impacts.ontology.reason) }}
          </dd>
        </div>
        <div>
          <dt>{{ t`워크플로우 영향` }}</dt>
          <dd>
            {{ label(reviewed.assessment.impacts.workflow.status) }} ·
            {{ say(reviewed.assessment.impacts.workflow.reason) }}
          </dd>
        </div>
      </dl>
      <article v-for="finding in reviewed.assessment.findings" :key="finding.id" class="record">
        <h3>{{ label(finding.verdict) }} · {{ finding.summary }}</h3>
        <p class="small">
          {{ t`실패 원인: ${label(finding.cause ?? 'incidental')}` }}
          <template v-if="finding.causeReason"> · {{ t`이유: ${say(finding.causeReason)}` }}</template>
        </p>
        <p>
          {{
            t`업무 경계 ${finding.contextIds.join(', ') || t`전체 실행`} · 규칙 ${finding.ruleIds.join(', ') || t`해당 근거 없음`}`
          }}
        </p>
        <p>
          {{
            t`인계 ${finding.handoffIds.join(', ') || t`해당 없음`} · 시나리오 ${finding.scenarioIds.join(', ') || t`미확인`}`
          }}
        </p>
        <details>
          <summary>{{ t`지적 사항의 관찰 근거` }}</summary>
          <article
            v-for="observation in reviewed.evidence.observations.filter((o) =>
              finding.evidenceIds.includes(o.id)
            )"
            :key="observation.id"
          >
            <p>
              {{ observation.runId.slice(0, 8) }} ·
              {{ observation.kind === 'feedback' ? t`사용자 피드백` : observation.kind }}
            </p>
            <pre>{{ observation.value }}</pre>
          </article>
        </details>
      </article>
      <p v-if="reviewed.kind === 'pattern'" class="small">
        {{ t`지침 문장만으로 고칠 개선점 ${reviewedGuidance}개`
        }}<template v-if="reviewedAwaiting.length">
          · {{ t`관리자 확인 대기 ${reviewedAwaiting.length}개` }}</template
        >
      </p>
      <article v-for="proposal in reviewed.assessment.proposals" :key="proposal.id" class="record">
        <h3>{{ t`${label(proposal.target)} 변경 후보 · ${proposal.id}` }}</h3>
        <p>{{ say(proposal.reason) }}</p>
        <dl>
          <dt>{{ t`현재 의미` }}</dt>
          <dd>{{ proposal.before }}</dd>
          <dt>{{ t`제안 의미` }}</dt>
          <dd>{{ proposal.after }}</dd>
          <template v-if="proposal.registeredCheck">
            <dt>{{ t`추가할 등록 검사` }}</dt>
            <dd>{{ proposal.registeredCheck }}</dd>
          </template>
          <template v-if="proposal.noCheckReason">
            <dt>{{ t`기계적 검사를 택하지 않은 이유` }}</dt>
            <dd>{{ proposal.noCheckReason }}</dd>
          </template>
          <template v-if="reviewed.kind === 'pattern' && proposal.target === 'profile'">
            <dt>{{ t`강제 방식` }}</dt>
            <dd>
              {{
                reviewedAwaiting.includes(proposal.id)
                  ? t`관리자 확인 대기 · 지침 문장으로 고친 뒤 다시 나온 원인이라 개선 묶음에 넣지 않습니다`
                  : say(enforcementLabels[proposedEnforcement(proposal)])
              }}
            </dd>
          </template>
          <dt>{{ t`같은 검증 기준` }}</dt>
          <dd>{{ proposal.scenarioIds.join(', ') || proposal.verification?.join('; ') }}</dd>
        </dl>
        <p>{{ t`관련 계약: ${proposal.adrPaths.join(', ')}` }}</p>
        <button
          v-if="
            proposal.target === 'ontology'
              ? c.ownsBusinessModel.value
              : isAdmin && proposal.target === 'baseline'
          "
          :disabled="busy"
          @click="
            c.action(
              `reviews/${reviewed.id}/candidates`,
              { revision: reviewed.revision, kind: proposal.target },
              t`이 리뷰를 고정 입력으로 후보 생성을 요청했습니다.`
            )
          "
        >
          {{ t`${label(proposal.target)} 후보 생성` }}
        </button>
      </article>
      <p v-if="reviewed.kind === 'pattern' && reviewed.assessment.proposals.length" class="notice">
        {{
          t`패턴 리뷰의 실행 방식 개선은 개선 실행 하나가 한 작업 공간에서 고친 PR로 진행합니다. 결과와 정의 비교는 실행 목록의 팩토리 개선 묶음에서 확인하세요.`
        }}
      </p>
      <form
        v-else-if="reviewed.assessment.proposals.length && owned(reviewed.requestId)"
        @submit.prevent="prepare"
      >
        <h3>{{ t`관련 개정을 검토 묶음으로 준비` }}</h3>
        <label v-if="reviewed.assessment.proposals.some((p) => p.target === 'ontology')"
          >{{ t`검토할 모델 후보`
          }}<select v-model="ontologyId" required>
            <option value="">{{ t`선택` }}</option>
            <option
              v-for="candidate in state?.ontologies.filter((o) => o.status === 'candidate')"
              :key="candidate.id"
              :value="candidate.id"
            >
              {{ t`${candidate.id.slice(0, 8)} · 개정 ${candidate.revision}` }}
            </option>
          </select></label
        >
        <label v-if="reviewed.assessment.proposals.some((p) => p.target === 'baseline')"
          >{{ t`채택한 기준선`
          }}<select v-model="baselineId" required>
            <option value="">{{ t`실제 병합·채택 후 선택` }}</option>
            <option
              v-for="candidate in state?.baselines.filter((b) => b.status === 'adopted')"
              :key="candidate.id"
              :value="candidate.id"
            >
              {{ t`${candidate.id.slice(0, 8)} · 개정 ${candidate.revision}` }}
            </option>
          </select></label
        >
        <label v-if="reviewed.assessment.proposals.some((p) => p.target === 'profile')"
          >{{ t`검토할 프로파일`
          }}<select v-model="profileId">
            <option value="">{{ t`리뷰가 제안한 워크플로우로 후보 준비` }}</option>
            <option v-for="candidate in state?.profiles" :key="candidate.id" :value="candidate.id">
              {{ t`${candidate.name} · 개정 ${candidate.revision}` }}
            </option>
          </select></label
        >
        <fieldset v-if="reviewed.assessment.proposals.some((p) => p.target === 'decision')">
          <legend>{{ t`함께 확인할 요구 ADR` }}</legend>
          <label v-for="decision in state?.decisions" :key="decision.id"
            ><input v-model="decisionIds" type="checkbox" :value="decision.id" />{{
              t`${decision.title} · 개정 ${decision.revision}`
            }}</label
          >
        </fieldset>
        <button :disabled="busy">{{ t`검토 묶음 저장` }}</button>
      </form>
    </template>
  </section>
  <section v-if="state?.evolutions.length" class="panel" :aria-label="t`리뷰 반영 이력`">
    <h2>{{ t`채택과 코드 반영` }}</h2>
    <button
      v-for="item in [...state.evolutions].reverse()"
      :key="item.id"
      class="list-item"
      @click="selectBundle(item)"
    >
      <strong>{{ item.id.slice(0, 8) }} · {{ label(item.status) }}</strong
      ><span>{{ t`${item.targets.length}개 대상 · 후속 코드 검증 ${item.reflections.length}개` }}</span>
    </button>
  </section>
  <section v-if="bundle" class="panel" :aria-label="t`변경 묶음 상세`">
    <h2>{{ t`변경 묶음 개정 ${bundle.revision}` }}</h2>
    <p>
      {{ t`${label(bundle.status)} · 원래 리뷰 ${bundle.reviewId.slice(0, 8)} / ${bundle.reviewRevision}` }}
    </p>
    <p class="notice">
      {{
        t`모델·워크플로우 채택과 실제 코드 반영은 각각 확인합니다. 각 대상의 현재 소유자 확인이 모두 필요합니다.`
      }}
    </p>
    <button
      v-if="
        latestBundle &&
        (latestBundle.revision !== bundle.revision || state?.project.revision !== projectRevision)
      "
      @click="selectBundle(latestBundle)"
    >
      {{ t`최신 묶음 개정 보기` }}
    </button>
    <details v-if="bundle.analysisPreview">
      <summary>{{ t`함께 검토할 다음 작업 범위` }}</summary>
      <p>{{ t`선택한 후보를 채택할 때 검증할 범위입니다.` }}</p>
      <WorkScopeDetails :analysis="bundle.analysisPreview" :pending="bundle.status !== 'adopted'" />
    </details>
    <article v-for="target in bundle.targets" :key="target.id" class="record">
      <h3>{{ label(target.kind) }} · {{ target.id.slice(0, 8) }} / {{ target.revision }}</h3>
      <p>
        {{
          bundle.approvals.some((a) => a.targetId === target.id) ? t`해당 개정 확인됨` : t`소유자 확인 대기`
        }}
      </p>
      <template v-if="target.kind === 'ontology'"
        ><BusinessModelDetails
          v-for="model in bundleModels.filter((o) => o.id === target.id)"
          :key="model.id"
          :model="model"
      /></template>
      <template v-if="target.kind === 'profile'"
        ><WorkflowDetails
          v-for="profile in bundleProfiles.filter((p) => p.id === target.id)"
          :key="profile.id"
          :profile="profile"
      /></template>
      <template v-if="target.kind === 'decision'">
        <pre v-for="decision in bundleDecisions.filter((d) => d.id === target.id)" :key="decision.id">{{
          decision.body
        }}</pre>
      </template>
    </article>
    <section v-if="patternBundle" :aria-label="t`벤치마크 비교`">
      <h3>{{ t`벤치마크 비교` }}</h3>
      <p class="small muted">
        {{
          t`개선 묶음 PR head의 정의와 현재 프로파일로 같은 사례를 같은 조건에서 실행합니다. 묶음 PR이 병합되고 기준 브랜치의 정의가 비교한 정의와 같으며 회귀가 없어야 채택할 수 있습니다.`
        }}
      </p>
      <template v-if="bundleBenchmark">
        <p>
          {{
            t`${label(bundleBenchmark.status)} · 회귀 ${bundleBenchmark.regressions.length}건 · 효과 ${
              bundleBenchmark.effect === 'confirmed'
                ? t`확인`
                : bundleBenchmark.effect === 'unconfirmed'
                  ? t`미확인`
                  : t`판정 전`
            }`
          }}
        </p>
        <p v-if="bundleBenchmark.reason" class="notice">{{ say(bundleBenchmark.reason) }}</p>
        <p v-if="bundleBenchmark.weakening.length" class="notice error">
          {{ bundleBenchmark.weakening.map(say).join(' ') }}
        </p>
        <table :aria-label="t`사례별 비교`">
          <thead>
            <tr>
              <th>{{ t`사례` }}</th>
              <th>{{ t`현재 결과` }}</th>
              <th>{{ t`현재 라운드` }}</th>
              <th>{{ t`현재 활성 시간` }}</th>
              <th>{{ t`현재 토큰` }}</th>
              <th>{{ t`후보 결과` }}</th>
              <th>{{ t`후보 라운드` }}</th>
              <th>{{ t`후보 활성 시간` }}</th>
              <th>{{ t`후보 토큰` }}</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="row in bundleBenchmark.results" :key="row.key">
              <td>{{ row.key.slice(0, 8) }}</td>
              <template v-for="(arm, side) in [row.current, row.candidate]" :key="side">
                <template v-if="arm">
                  <td>{{ label(arm.status) }}</td>
                  <td>{{ t`${arm.rounds}회` }}</td>
                  <td>{{ t`${minutes(arm.activeMs)}분` }}</td>
                  <td>{{ arm.tokens === null ? t`미확인` : arm.tokens.toLocaleString(languageTag()) }}</td>
                </template>
                <!-- A comparison that ended without this replay, for example when its allowance ran out, leaves it unknown. -->
                <td v-else colspan="4">{{ bundleBenchmark.status === 'running' ? t`대기` : t`미확인` }}</td>
              </template>
            </tr>
          </tbody>
        </table>
      </template>
      <label v-if="bundleBenchmark?.effect === 'unconfirmed'" class="checkbox"
        ><input v-model="acknowledgeUnconfirmed" type="checkbox" />{{
          t`효과 미확인 표시를 확인했습니다`
        }}</label
      >
    </section>
    <div v-if="bundle.status === 'proposed'" class="actions">
      <button v-if="confirmationIds.length" :disabled="busy" @click="confirm">
        {{ t`내 권한의 대상 개정 확인` }}
      </button>
      <button
        v-if="
          isAdmin ||
          (c.ownsBusinessModel.value &&
            bundle?.targets.every((target) => ['ontology', 'decision'].includes(target.kind)))
        "
        :disabled="busy"
        @click="activate"
      >
        {{ t`호환 개정 함께 채택` }}
      </button>
      <button
        v-if="owned(bundle.requestId)"
        :disabled="busy"
        @click="
          c.action(
            `evolutions/${bundle.id}/reject`,
            { revision: bundle.revision },
            t`변경 묶음을 거절하고 이전 채택본을 유지했습니다.`
          )
        "
      >
        {{ t`묶음 거절` }}
      </button>
    </div>
    <template v-if="bundle.status === 'adopted'">
      <p v-if="!bundle.reflections.length" class="notice">{{ t`개정 채택됨 · 후속 코드 반영 미확인` }}</p>
      <p v-if="bundle.activation?.comparison" class="small">
        {{
          t`비교 ${bundle.activation.comparison.benchmarkId.slice(0, 8)} · 효과 ${bundle.activation.comparison.effect === 'confirmed' ? t`확인` : t`미확인`}`
        }}
        <template v-if="bundle.activation.comparison.acknowledgedAt">
          ·
          {{
            t`효과 미확인 표시를 확인하고 ${formatTime(bundle.activation.comparison.acknowledgedAt)}에 활성화함`
          }}</template
        >
      </p>
      <button
        v-if="bundle.requestId && owned(bundle.requestId)"
        :disabled="busy"
        @click="
          c.action(
            'runs',
            { kind: 'analysis', requestId: bundle.requestId },
            t`채택한 조합과 남은 한도로 다음 분석을 요청했습니다.`
          )
        "
      >
        {{ t`채택 개정으로 다음 분석` }}
      </button>
      <article v-for="reflection in bundle.reflections" :key="reflection.runId" class="record">
        <h3>{{ label(reflection.verdict) }} · {{ reflection.runId.slice(0, 8) }}</h3>
        <p>{{ say(reflection.reason) }}</p>
        <p>{{ t`실제 변경: ${reflection.paths.join(', ') || t`없음`}` }}</p>
        <p v-for="scenario in reflection.scenarios" :key="scenario.id">
          {{ scenario.id }} · {{ label(scenario.before) }} → {{ label(scenario.after) }}
        </p>
      </article>
      <p>
        {{
          t`사람 재작업: ${bundle.humanRework.length ? t`${bundle.humanRework.length}건 보고됨` : t`보고 여부 미확인`}`
        }}
      </p>
      <p v-for="(note, index) in bundle.humanRework" :key="index">
        {{ note.runId.slice(0, 8) }} · {{ note.description }}
      </p>
      <form v-if="owned(bundle.requestId)" @submit.prevent="rework">
        <label
          >{{ t`재작업한 실행`
          }}<select v-model="reworkRun" required>
            <option value="">{{ t`선택` }}</option>
            <option
              v-for="run in state?.runs.filter((r) => r.evolutionId === bundle?.id)"
              :key="run.id"
              :value="run.id"
            >
              {{ label(run.kind) }} · {{ run.id.slice(0, 8) }}
            </option>
          </select></label
        ><label>{{ t`사람이 다시 수정한 내용` }}<textarea v-model="reworkNote" required /></label
        ><button :disabled="busy">{{ t`사람 재작업 기록` }}</button>
      </form>
    </template>
  </section>
</template>
