<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import {
  budgetTokens,
  budgetUsage,
  headRecord,
  personMerge,
  readingBack,
  requiredApprovals,
  runBudget,
  tokenLimit,
  type WorkspaceCacheUse,
} from '@milo/core'
import { failureMessage, useConsole, type BatchActions } from '../console'
import { enforcementLabels, enforcementOf, formatTime, label, minutes } from '../display'
import BusinessVerificationDetails from './BusinessVerificationDetails.vue'
import PlanDetails from './PlanDetails.vue'
import VerificationStrengthDetails from './VerificationStrengthDetails.vue'
import ReviewsArea from './ReviewsArea.vue'
import UiTestReport from './UiTestReport.vue'
import { languageTag, say, t } from '../language'

/** How the round got its workspace, in the words the console uses. */
function workspaceLabel(use: WorkspaceCacheUse): string {
  const reasons = {
    missing: t`저장소에서 사라짐`,
    mismatch: t`시작점과 다름`,
    base_changed: t`기준 커밋이 바뀜`,
    unavailable: t`세션 저장소 사용 불가`,
  } as const
  const reason = use.reason ? ` (${reasons[use.reason]})` : ''
  if (use.state === 'reused') return t`이전 회차의 작업 공간을 다시 씀`
  if (use.state === 'created') return t`요청의 작업 공간을 새로 만듦`
  if (use.state === 'rebuilt') return t`시작점에서 다시 만듦${reason}`
  return t`회차마다 새로 만듦${reason}`
}
const c = useConsole(),
  { state, busy, canWrite, isAdmin } = c
const selectedRun = ref(''),
  selectedPull = ref(''),
  feedback = ref('')
const run = computed(() => state.value?.runs.find((item) => item.id === selectedRun.value))
/** How many of the selected run's improvement points only guidance enforces. */
const guidancePoints = computed(
  () => run.value?.improvement?.points.filter((point) => enforcementOf(point) === 'guidance').length ?? 0
)
type ScreenView = Awaited<ReturnType<typeof c.screens>>['screens']
const screenImages = ref<ScreenView | null>(null)
watch(selectedRun, () => (screenImages.value = null))
const screenRoutes = computed(() => [...new Set((screenImages.value ?? []).map((screen) => screen.route))])
const screenOf = (route: string, side: 'base' | 'candidate') =>
  screenImages.value?.find((screen) => screen.route === route && screen.side === side)
async function loadScreens() {
  if (!run.value || !state.value) return
  try {
    screenImages.value = (await c.screens(state.value.project.id, run.value.id)).screens
  } catch (caught) {
    c.error.value = failureMessage(caught, t`화면 증거를 불러오지 못했습니다.`)
  }
}
const pull = computed(() => state.value?.pulls.find((item) => item.id === selectedPull.value))
/** The selected batch's pull request. */
const batchPull = computed(() => state.value?.pulls.find((item) => item.runId === run.value?.id))
/**
 * The controls the server accepts for the selected batch, read from the server whenever the batch, its pull
 * request, its bundle, its unsettled writes, the project or the observed definition changes: the console
 * never judges them itself, so a definition Milo observes late does not hide a comparison the server takes.
 */
const batchActions = ref<BatchActions | null>(null)
const batchKey = computed(() => {
  const current = run.value
  if (!current?.improvement || !isAdmin.value || !state.value) return ''
  const bundle = state.value.evolutions.find((item) => item.id === current.improvement?.evolutionId)
  const definition = state.value.factoryDefinitions.find(
    (item) => item.goal === 'product' && item.projectId === current.projectId
  )
  const writes = (state.value.unsettledWrites ?? []).filter((item) => item.targetId === current.id)
  return JSON.stringify([
    current.id,
    current.revision,
    batchPull.value?.revision ?? 0,
    bundle?.revision ?? 0,
    definition?.revision ?? 0,
    state.value.project.revision,
    writes.map((item) => item.revision),
  ])
})
watch(batchKey, async (key, previous) => {
  // Another batch never shows the controls of the one selected before.
  if (JSON.parse(key || '[]')[0] !== JSON.parse(previous || '[]')[0]) batchActions.value = null
  if (!key || !run.value || !state.value) return
  try {
    const actions = await c.batchActions(state.value.project.id, run.value.id)
    if (batchKey.value === key) batchActions.value = actions
  } catch {
    /* The controls keep what the server last said; it decides every request again anyway. */
  }
})
const leftOut = ref<string[]>([]),
  redoMinutes = ref(30),
  endReason = ref('')
watch(selectedRun, () => {
  leftOut.value = []
  endReason.value = ''
})
/** Ends the selected batch with the administrator's reason, so the project's next improvement can start. */
async function endBatch() {
  if (!run.value) return
  await c.action(
    `runs/${run.value.id}/improvement/end`,
    { revision: run.value.revision, reason: endReason.value.trim() },
    t`개선 요청을 끝냈습니다. 묶은 지적은 다음 패턴 리뷰에서 다시 셉니다.`
  )
  endReason.value = ''
}
/** Compares the batch again: on its merged definition, or worked again without the points left out. */
async function recompare(without: string[]) {
  if (!run.value) return
  await c.action(
    `runs/${run.value.id}/improvement/recompare`,
    without.length ? { without, activeMinutes: redoMinutes.value } : {},
    without.length ? t`고른 개선점을 뺀 묶음을 다시 만들고 비교합니다.` : t`병합한 정의로 다시 비교합니다.`
  )
  leftOut.value = []
}
/** Every external CI the active profile requires, with its observed result or 미확인 when none was reported. */
const requiredCi = computed(() => {
  const profile = state.value?.profiles.find((item) => item.id === state.value?.project.profileId)
  return (profile?.requiredCi ?? []).map((name) => ({
    name,
    check: pull.value?.remote.checks.find((check) => check.name === name),
  }))
})
/** Required CI that failed on the selected pull request's current head. */
const failingRequired = computed(() =>
  requiredCi.value
    .filter((item) => item.check?.status === 'failed' && item.check.headSha === pull.value?.remote.headSha)
    .map((item) => item.name)
)
/**
 * Why Milo holds the current head of a pull request, if it does: failing CI or its integration left to a
 * person, or a Milo commit on it whose result Milo is still reading back.
 */
function headCheck(item: NonNullable<typeof pull.value>): string | null {
  const who = (record: { state: string }) => (readingBack(record) ? t`결과 확인 필요` : t`사람 확인 필요`)
  const ciRepair = headRecord(item, 'ciRepair'),
    landing = headRecord(item, 'landing')
  if (ciRepair) return t`필수 CI 실패 · ${who(ciRepair)}`
  if (landing) return t`대상 브랜치 통합 · ${who(landing)}`
  return null
}
/** The required CI Milo recorded flaky on the pull request's current head. */
function flakyNow(item: NonNullable<typeof pull.value>): string[] {
  return [
    ...new Set(
      (item.ciFlaky ?? [])
        .filter((record) => record.headSha === item.remote.headSha)
        .map((record) => record.name)
    ),
  ]
}
/** Who merged a merged pull request and whether the tier's qualified approvals were met. */
function mergedBy(item: NonNullable<typeof pull.value>): string | null {
  if (!item.mergedBy) return null
  return item.mergedBy.by === 'milo' ? t`Milo 병합` : personMerge(item)
}
const optionalChecks = computed(
  () =>
    pull.value?.remote.checks.filter((check) => !requiredCi.value.some((item) => item.name === check.name)) ??
    []
)
const budgets = computed(
  () =>
    new Map(
      (state.value?.runs ?? []).map((item) => {
        try {
          return [
            item.id,
            {
              ...budgetUsage(state.value!.runs, item, Date.now()),
              tokens: budgetTokens(state.value!.runs, item),
              limits: runBudget(item).limits,
            },
          ]
        } catch {
          return [item.id, null]
        }
      })
    )
)
async function sendFeedback() {
  const targetId = pull.value?.id ?? run.value?.id
  if (!targetId) return
  const result = await c.action(
    'feedback',
    { targetType: pull.value ? 'pull' : 'run', targetId, body: feedback.value },
    t`피드백을 원래 결과에 연결했습니다. 정책은 자동 변경되지 않습니다.`
  )
  if (result) feedback.value = ''
}
const objectionKind = ref<'objection' | 'revert' | 'defect'>('objection'),
  objectionTier = ref<'low' | 'medium' | 'high'>('high'),
  objectionReason = ref('')
/** Keeps feedback that contradicts the PR's judged tier as a validation case linked to that judgment. */
async function recordCounterexample() {
  if (!pull.value) return
  const result = await c.action(
    `pulls/${pull.value.id}/counterexamples`,
    { kind: objectionKind.value, tier: objectionTier.value, explanation: objectionReason.value },
    t`판정에 연결한 반례 후보를 별도 검증 사례로 남겼습니다. 활성 기준과 처리 모드는 바뀌지 않습니다.`
  )
  if (result) objectionReason.value = ''
}
const settleReason = ref(''),
  writeReasons = ref<Record<string, string>>({})
watch(selectedRun, () => (settleReason.value = ''))
/**
 * An administrator settles work whose end Milo could not confirm as ended, with the reason they checked at
 * the provider; Milo reads once more and refuses while the work still runs.
 */
async function settleEnd() {
  if (!run.value) return
  const result = await c.action(
    `runs/${run.value.id}/settle`,
    { revision: run.value.revision, reason: settleReason.value },
    t`실행 종료를 확정했습니다. 실행 자리와 같은 논리 변경의 쓰기가 풀렸습니다.`
  )
  if (result) settleReason.value = ''
}
/** What an unclear write wrote, in the words the console uses. */
function writeLabel(kind: NonNullable<NonNullable<typeof state.value>['unsettledWrites']>[number]['kind']) {
  return kind === 'publish'
    ? t`PR 전달`
    : kind === 'integrate'
      ? t`대상 브랜치 통합`
      : kind === 'merge'
        ? t`PR 병합`
        : t`CI 수정 커밋`
}
/**
 * An administrator settles a write whose outcome reads could not establish, with the reason they checked at
 * the provider: as not applied, as applied with no commit of its own identified (its change is on the pull
 * request but Milo cannot tell which commit is its own), or — for a PR delivery whose pull request a person
 * rewrote — as applied and rewritten by a person. Milo reads once more and refuses when that read fails or
 * shows otherwise.
 */
async function settleWrite(
  write: { id: string; kind: string; revision: number },
  outcome: 'not_applied' | 'rewritten' | 'unidentified' = 'not_applied'
) {
  const result = await c.action(
    `operations/${write.id}/settle`,
    { revision: write.revision, reason: writeReasons.value[write.id] ?? '', outcome },
    outcome === 'rewritten'
      ? t`사람이 다시 쓴 PR로 확정했습니다. Milo의 검사 head 없이 이 논리 변경의 PR로 남습니다.`
      : outcome === 'unidentified'
        ? t`반영(커밋 특정 불가)으로 확정했습니다. Milo는 이 쓰기의 head를 기록하지 않으며, PR이 끝나면 다음 개정은 새 PR로 전달합니다.`
        : write.kind === 'merge'
          ? t`PR 병합을 미반영으로 확정했습니다. Milo가 병합 조건을 다시 확인한 뒤 병합합니다.`
          : t`외부 쓰기를 미반영으로 확정했습니다. 같은 논리 변경의 다음 쓰기를 다시 확인합니다.`
  )
  if (result) delete writeReasons.value[write.id]
}
function selectRun(id: string) {
  selectedRun.value = id
  selectedPull.value = ''
}
function selectPull(id: string) {
  selectedPull.value = id
  selectedRun.value = ''
}
</script>
<template>
  <div class="stats-grid">
    <article class="stat">
      <span>{{ t`현재 실행` }}</span
      ><strong>{{ state?.runs.filter((item) => item.status === 'running').length ?? 0 }}</strong
      ><small>{{ t`동일 저장소의 코드 작성은 1개` }}</small>
    </article>
    <article class="stat">
      <span>{{ t`확인 대기` }}</span
      ><strong>{{
        state?.runs.filter((item) => ['awaiting_user', 'awaiting_external', 'unknown'].includes(item.status))
          .length ?? 0
      }}</strong
      ><small>{{ t`전제와 실제 결과를 확인합니다` }}</small>
    </article>
    <article class="stat">
      <span>{{ t`열린 PR` }}</span
      ><strong>{{ state?.pulls.filter((item) => item.remote.state === 'open').length ?? 0 }}</strong
      ><small>{{ t`개발 검사와 외부 CI를 구분합니다` }}</small>
    </article>
    <article class="stat">
      <span>{{ t`병합 완료` }}</span
      ><strong>{{ state?.pulls.filter((item) => item.remote.state === 'merged').length ?? 0 }}</strong
      ><small>{{ t`확인된 실제 원격 결과` }}</small>
    </article>
  </div>
  <section class="panel">
    <h2>{{ t`실행 목록` }}</h2>
    <p v-if="!state?.runs.length" class="empty compact">
      {{ t`기준선 준비와 요청 처리를 시작하면 실행 이력이 나타납니다.` }}
    </p>
    <div v-else class="scroll-region" tabindex="0" :aria-label="t`실행 목록`">
      <table class="runs-table">
        <thead>
          <tr>
            <th>{{ t`작업` }}</th>
            <th>{{ t`상태` }}</th>
            <th>{{ t`현재 단계` }}</th>
            <th>{{ t`누적 활성 시간` }}</th>
            <th>{{ t`누적 라운드` }}</th>
            <th>{{ t`시작` }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="item in [...state.runs].reverse()" :key="item.id">
            <td>
              <button class="text-button" @click="selectRun(item.id)">
                {{ label(item.kind) }} · {{ item.id.slice(0, 8) }}
              </button>
            </td>
            <td>
              <span class="badge" :data-status="item.status">{{ label(item.status) }}</span>
            </td>
            <td>{{ label(item.stage) }}</td>
            <td>
              <template v-if="budgets.get(item.id)">
                {{
                  t`${minutes(budgets.get(item.id)!.activeMs)} / ${minutes(budgets.get(item.id)!.limits.activeMs)}분`
                }}
              </template>
              <template v-else>{{ t`미확인` }}</template>
            </td>
            <td>
              {{
                budgets.get(item.id)
                  ? `${budgets.get(item.id)!.rounds} / ${budgets.get(item.id)!.limits.rounds}`
                  : t`미확인`
              }}
              <small v-if="budgets.get(item.id)" class="muted"
                >·
                {{
                  t`토큰 ${
                    budgets.get(item.id)!.tokens === null
                      ? t`미확인`
                      : `${budgets.get(item.id)!.tokens!.toLocaleString(languageTag())} / ${tokenLimit(budgets.get(item.id)!.limits).toLocaleString(languageTag())}`
                  }`
                }}</small
              >
            </td>
            <td>{{ formatTime(item.createdAt) }}</td>
          </tr>
        </tbody>
      </table>
    </div>
  </section>
  <section v-if="run" class="panel">
    <div class="section-heading">
      <div>
        <h2>{{ t`${label(run.kind)} 실행` }}</h2>
        <p class="mono small muted">{{ run.id }}</p>
      </div>
      <span class="badge" :data-status="run.status">{{ label(run.status) }}</span>
    </div>
    <p v-if="run.reason" class="notice">{{ label(run.reason) }}</p>
    <p v-if="run.settlement" class="small muted">
      {{ t`관리자가 종료로 확정함 · ${formatTime(run.settlement.at)} · ${say(run.settlement.reason)}` }}
    </p>
    <dl class="facts">
      <div>
        <dt>{{ t`고정 기준` }}</dt>
        <dd class="mono">{{ run.sourceSha.slice(0, 12) }}</dd>
      </div>
      <div>
        <dt>{{ t`프로파일` }}</dt>
        <dd>{{ say(run.profile.name) }}</dd>
      </div>
      <div>
        <dt>{{ t`모델·도구` }}</dt>
        <dd>{{ run.model ?? t`미확인` }} · {{ run.toolVersion ?? t`미확인` }}</dd>
      </div>
      <div>
        <dt>{{ t`이전 실행` }}</dt>
        <dd>{{ run.predecessorId?.slice(0, 8) ?? t`최초 실행` }}</dd>
      </div>
    </dl>
    <div v-if="canWrite" class="actions">
      <button
        v-if="!['completed', 'failed', 'cancelled'].includes(run.status)"
        :disabled="busy"
        @click="
          c.action(
            `runs/${run.id}/cancel`,
            { revision: run.revision },
            t`중단을 요청했습니다. 이미 시작한 외부 동작의 실제 결과는 계속 확인합니다.`
          )
        "
      >
        {{ t`실행 중단` }}</button
      ><button
        v-if="['failed', 'cancelled', 'awaiting_user'].includes(run.status)"
        :disabled="busy"
        @click="
          c.action(
            `runs/${run.id}/resume`,
            { revision: run.revision },
            t`기존 사용량과 현재 권한으로 재개를 요청했습니다.`
          )
        "
      >
        {{ t`남은 한도로 재개` }}</button
      ><button
        v-if="run.kind === 'change' && run.changes.length && !run.cancelRequested"
        :disabled="busy"
        @click="c.action(`runs/${run.id}/publish`, {}, t`PR 전달 결과를 확인했습니다.`)"
      >
        {{ t`PR 전달·결과 확인` }}
      </button>
    </div>
    <form
      v-if="isAdmin && run.status === 'unknown' && run.stage === 'termination_unknown'"
      :aria-label="t`실행 종료 확정`"
      @submit.prevent="settleEnd"
    >
      <h3>{{ t`실행 종료 확정` }}</h3>
      <p class="small muted">
        {{
          t`Milo가 다시 조회해도 이 실행의 종료를 확인하지 못했습니다. 공급자에서 실행이 끝났음을 직접 확인했다면 근거를 남기고 종료로 확정합니다. 확정 직전에 한 번 더 조회해 실행이 계속되면 거절합니다.`
        }}
      </p>
      <label
        >{{ t`확인한 근거` }}<textarea v-model="settleReason" rows="3" maxlength="2000" required />
      </label>
      <div class="actions">
        <button :disabled="busy || !settleReason.trim()">{{ t`종료로 확정` }}</button>
      </div>
    </form>
    <PlanDetails v-if="run.kind === 'change' && !run.pullTask" :run="run" />
    <BusinessVerificationDetails v-if="run.kind === 'change'" :verification="run.businessVerification" />
    <section v-if="run.screens?.length" class="screens" :aria-label="t`화면 증거`">
      <h3>{{ t`화면 증거` }}</h3>
      <p class="small muted">
        {{ t`미리보기를 변경 전·후로 캡처했습니다. 사람 리뷰를 돕는 근거이며 리뷰 등급을 낮추지 않습니다.` }}
      </p>
      <button v-if="!screenImages" :disabled="busy" @click="loadScreens">{{ t`화면 증거 보기` }}</button>
      <div v-for="route in screenRoutes" v-else :key="route" class="screen-pair">
        <h4>
          <code>{{ route }}</code>
        </h4>
        <figure v-for="side in ['base', 'candidate'] as const" :key="side">
          <figcaption>{{ side === 'base' ? t`변경 전` : t`변경 후` }}</figcaption>
          <img
            v-if="screenOf(route, side)?.png"
            :src="'data:image/png;base64,' + screenOf(route, side)!.png"
            :alt="t`${route} ${side === 'base' ? t`변경 전` : t`변경 후`} 화면`"
          />
          <p v-else class="small muted">{{ say(screenOf(route, side)?.reason ?? t`캡처 없음`) }}</p>
        </figure>
      </div>
    </section>
    <section v-if="run.uiTestReport && state" class="screens" :aria-label="t`UI 테스트 리포트`">
      <!-- A new run or a new evaluation's report starts unloaded, with no earlier report's steps or images. -->
      <UiTestReport :key="run.id + run.uiTestReport.reportId" :project-id="state.project.id" :run="run" />
    </section>
    <h3>{{ t`등록 개발 검사` }}</h3>
    <p v-if="!run.checks.length" class="muted">{{ t`아직 확인된 개발 검사 결과가 없습니다.` }}</p>
    <details v-if="run.workflowObservations?.length">
      <summary>{{ t`실제로 확인한 워크플로우 인계` }}</summary>
      <article v-for="step in run.workflowObservations" :key="step.stepId" class="record">
        <h4>{{ step.stepId }}</h4>
        <p class="small">
          {{ t`받은 자료: ${step.inputs.join(', ')}` }}<br />{{
            t`반환한 결과: ${step.outputs.join(', ') || t`결과 미확인`}`
          }}
        </p>
        <p v-for="check in step.checks" :key="check.name + check.command.join(' ')" class="small">
          {{ t`${check.name} · ${label(check.status)} · 종료 ${check.exitCode ?? t`미확인`}` }}
        </p>
      </article>
    </details>
    <details v-for="(attempt, index) in run.attempts" :key="index">
      <summary>
        {{
          t`${attempt.round}회차 · ${
            attempt.checks.every((check) => check.status === 'passed') && attempt.checks.length
              ? t`통과`
              : t`검토 필요`
          }`
        }}
      </summary>
      <p v-if="attempt.start" class="small">
        {{
          t`시작점: ${attempt.start.round === null ? t`기준 커밋` : t`${attempt.start.round}회차에서 수락한 결과`} · 이 회차가 바꾼 파일: ${attempt.roundPaths?.join(', ') || t`없음`}`
        }}
        <template v-if="attempt.workspace">
          · {{ t`작업 공간: ${workspaceLabel(attempt.workspace)}` }}
        </template>
      </p>
      <div v-for="check in attempt.checks" :key="check.name" class="record">
        <strong>{{
          t`${check.name} · ${label(check.status)} · 종료 코드 ${check.exitCode ?? t`미확인`}`
        }}</strong>
        <pre
          >{{ check.command.join(' ') }}
{{ say(check.summary) }}</pre>
      </div>
    </details>
    <section v-if="run.improvement" :aria-label="t`팩토리 개선 요청`" class="record">
      <h3>{{ t`팩토리 개선 요청` }}</h3>
      <ul>
        <li v-for="point in run.improvement.points" :key="point.id">
          {{
            t`${point.id} · ${label(point.cause)} · 근거 요청 ${point.requestIds.length}건 · 강제 방식: ${say(enforcementLabels[enforcementOf(point)])}`
          }}
        </li>
      </ul>
      <p class="small">
        {{ t`지침 문장만으로 고친 개선점 ${guidancePoints}개` }}
      </p>
      <ol v-if="run.improvement.evaluations?.length" class="small" :aria-label="t`비교 판정`">
        <li v-for="item in run.improvement.evaluations" :key="item.round">
          {{
            t`${item.round}회차 빌드 · ${item.failures.length ? item.failures.map(say).join(' ') : t`회귀·약화 없음`}`
          }}
        </li>
      </ol>
      <p v-if="run.improvement.caseIds" class="small">
        {{ t`비교할 평가 사례 ${run.improvement.caseIds.length}건을 묶음 시작 때 고정했습니다.` }}
        <template v-if="run.improvement.casesLeftOut?.length">
          {{ t`비교 사례 상한을 넘은 ${run.improvement.casesLeftOut.length}건은 뺐습니다.` }}</template
        >
      </p>
      <p v-if="run.improvement.weakening?.length" class="notice error">
        {{ t`약화 변경: ${run.improvement.weakening.map(say).join(' · ')}` }}
      </p>
      <p v-if="run.improvement.unconfirmed?.length" class="notice">
        {{ t`약화 여부를 사람이 확인해야 하는 변경: ${run.improvement.unconfirmed.map(say).join(' · ')}` }}
      </p>
      <p v-if="run.improvement.ended" class="notice">
        {{
          t`개선 요청 종료(${run.improvement.ended.actorId ? t`관리자` : 'Milo'}): ${say(run.improvement.ended.reason)}`
        }}
      </p>
      <div v-if="isAdmin && batchActions?.end" class="actions" :aria-label="t`개선 요청 끝내기`">
        <label>{{ t`끝내는 이유` }}<input v-model="endReason" type="text" maxlength="4000" /></label>
        <button :disabled="busy || !endReason.trim()" @click="endBatch">{{ t`개선 요청 끝내기` }}</button>
      </div>
      <p v-if="run.improvement.benchmarkId" class="small">
        {{
          t`정의 비교: ${
            run.improvement.draftReason === null
              ? t`회귀와 약화가 없습니다. Draft를 풀고 검토해 병합할 수 있습니다.`
              : say(run.improvement.draftReason)
          }`
        }}
      </p>
      <div
        v-if="isAdmin && (batchActions?.leaveOut.length || batchActions?.recompare)"
        class="actions"
        :aria-label="t`다시 비교`"
      >
        <template v-if="batchActions.leaveOut.length">
          <label v-for="point in batchActions.leaveOut" :key="point" class="checkbox"
            ><input v-model="leftOut" type="checkbox" :value="point" />{{ t`${point} 빼기` }}</label
          >
          <label
            >{{ t`다시 실행할 한도(분)` }}<input v-model.number="redoMinutes" type="number" min="1" max="480"
          /></label>
          <button
            :disabled="busy || !leftOut.length || leftOut.length === batchActions.leaveOut.length"
            @click="recompare(leftOut)"
          >
            {{ t`고른 개선점을 빼고 다시 비교` }}
          </button>
        </template>
        <button v-else-if="batchActions.recompare" :disabled="busy" @click="recompare([])">
          {{ t`병합한 정의로 다시 비교` }}
        </button>
      </div>
    </section>
    <details v-if="run.changes.length">
      <summary>{{ t`후보 변경 ${run.changes.length}개` }}</summary>
      <div class="scroll-region" tabindex="0" :aria-label="t`후보 변경`">
        <div v-for="change in run.changes" :key="change.path">
          <h4>{{ change.path }}</h4>
          <pre>{{ change.content ?? t`삭제` }}</pre>
        </div>
      </div>
    </details>
  </section>
  <section class="panel">
    <h2>Pull Requests</h2>
    <p class="muted">{{ t`현재 차이와 개발 검사, 외부 CI, 정책 분류를 함께 확인합니다.` }}</p>
    <p v-if="!state?.pulls.length" class="empty compact">
      {{ t`코드 변경이 전달되면 실제 원격 PR이 여기에 나타납니다.` }}
    </p>
    <button
      v-for="item in [...(state?.pulls ?? [])].reverse()"
      :key="item.id"
      class="list-item"
      :class="{ selected: selectedPull === item.id }"
      @click="selectPull(item.id)"
    >
      <span class="record-title"
        ><strong>{{ item.remote.title }}</strong
        ><span class="badge">{{ item.remote.draft ? 'Draft' : label(item.remote.state) }}</span></span
      ><span class="small"
        >{{
          t`개발 검사 ${item.developmentPassed ? t`통과` : t`미확인·미통과`} · 리뷰 등급 ${item.tierJudgment ? item.tierJudgment.tier : t`미판정`} · ${label(item.mergeState)}`
        }}<template v-if="headCheck(item)"> · {{ headCheck(item) }}</template
        ><template v-if="flakyNow(item).length">
          · {{ t`흔들리는 CI ${flakyNow(item).join(', ')}` }}</template
        ></span
      >
    </button>
  </section>
  <section v-if="pull" class="panel">
    <div class="section-heading">
      <h2>{{ pull.remote.title }}</h2>
      <a :href="pull.remote.url" target="_blank" rel="noreferrer">{{ t`원격 PR 열기 ↗` }}</a>
    </div>
    <p class="mono small muted">
      {{ pull.remote.headSha.slice(0, 12) }} → {{ pull.remote.baseBranch }} /
      {{ pull.remote.baseSha.slice(0, 12) }}
    </p>
    <div class="facts">
      <div>
        <dt>{{ t`개발 검사` }}</dt>
        <dd>{{ pull.developmentPassed ? t`현재 변경 통과` : t`미통과 또는 미확인` }}</dd>
      </div>
      <div>
        <dt>{{ t`리뷰 등급` }}</dt>
        <dd>
          {{
            pull.tierJudgment
              ? t`${pull.tierJudgment.tier} · 필요 사람 승인 ${requiredApprovals(pull.tierJudgment, pull.remote)}명`
              : t`미판정`
          }}
        </dd>
      </div>
      <div>
        <dt>{{ t`처리 모드` }}</dt>
        <dd>{{ label(state?.project.reviewMode ?? 'manual') }}</dd>
      </div>
      <div v-if="pull.approvals">
        <dt>{{ t`자격 승인` }}</dt>
        <dd>{{ pull.approvals.approvers.length }} / {{ pull.approvals.required }}</dd>
      </div>
      <div v-if="pull.approvals?.soloOperation">
        <dt>{{ t`1인 운영` }}</dt>
        <dd>
          {{ pull.approvals.soloOperation.applies ? t`적용 · 요청자 승인 1건까지` : t`켜짐 · 적용 안 됨` }}
        </dd>
      </div>
      <div>
        <dt>{{ t`병합 상태` }}</dt>
        <dd>{{ label(pull.mergeState) }}</dd>
      </div>
      <div v-if="mergedBy(pull)">
        <dt>{{ t`병합 주체` }}</dt>
        <dd>{{ say(mergedBy(pull)) }}</dd>
      </div>
    </div>
    <p v-for="reason in pull.mergeReasons" :key="reason" class="notice">{{ say(reason) }}</p>
    <p v-if="pull.approvals?.soloOperation" class="small muted" role="status">
      {{ say(pull.approvals.soloOperation.reason) }}
    </p>
    <p
      v-if="pull.ciRepair && pull.ciRepair.headSha === pull.remote.headSha"
      class="notice"
      :class="{ error: !readingBack(pull.ciRepair) }"
      role="status"
    >
      {{ say(headCheck(pull)) }}: {{ say(pull.ciRepair.reason) }}
      <template v-if="failingRequired.length">
        {{ t`(실패한 필수 CI: ${failingRequired.join(', ')})` }}</template
      >
    </p>
    <p
      v-else-if="pull.landing && pull.landing.headSha === pull.remote.headSha"
      class="notice"
      :class="{ error: !readingBack(pull.landing) }"
      role="status"
    >
      {{ say(headCheck(pull)) }}: {{ say(pull.landing.reason) }}
    </p>
    <template v-if="pull.ciFlaky?.length">
      <h3>{{ t`흔들리는 필수 CI` }}</h3>
      <p class="small muted">
        {{
          t`같은 head 커밋에서 결과가 엇갈린 검사입니다. Milo는 그 head에서 이 검사로 CI 수정 라운드를 열지 않으며, 다시 실행하거나 고치는 일은 사람이 합니다.`
        }}
      </p>
      <ul :aria-label="t`흔들리는 필수 CI`">
        <li v-for="record in pull.ciFlaky" :key="`${record.headSha}:${record.name}`">
          {{ record.name }} · {{ label(record.first) }} → {{ label(record.rerun) }} ·
          <span class="mono small">{{ record.headSha.slice(0, 12) }}</span>
          <span v-if="record.headSha === pull.remote.headSha" class="badge">{{ t`현재 head` }}</span>
          <span class="muted small"> · {{ formatTime(record.at) }}</span>
        </li>
      </ul>
    </template>
    <template v-if="pull.tierJudgment">
      <h3>{{ t`관점별 판정` }}</h3>
      <p class="small muted">{{ t`등급은 필요한 사람 리뷰의 양이며 병합 허가가 아닙니다.` }}</p>
      <ul :aria-label="t`관점별 판정`">
        <li v-for="(result, perspective) in pull.tierJudgment.perspectives" :key="perspective">
          {{ label(perspective) }} · {{ result.tier }}
          <span v-if="result.reasons.length" class="muted"> — {{ result.reasons.map(say).join(' ') }}</span>
          <VerificationStrengthDetails
            v-if="perspective === 'verification' && pull.tierJudgment.verificationStrength"
            :strength="pull.tierJudgment.verificationStrength"
            judged
          />
        </li>
      </ul>
      <template v-if="pull.tierJudgment.defects.length">
        <h3>{{ t`결함 의심` }}</h3>
        <ul :aria-label="t`결함 의심`">
          <li v-for="(defect, index) in pull.tierJudgment.defects" :key="index">
            {{ say(defect.summary) }}<span v-if="defect.path" class="mono small"> · {{ defect.path }}</span>
            <span v-if="defect.preExisting" class="muted small">
              · {{ t`기존 결함 표시를 기준 커밋에서 확인하지 못했습니다` }}</span
            >
          </li>
        </ul>
      </template>
      <template v-if="pull.tierJudgment.preExistingDefects?.length">
        <h3>{{ t`기존 결함` }}</h3>
        <p class="small muted">
          {{ t`이 변경 전부터 기준 커밋에 있던 결함입니다. 등급을 바꾸지 않습니다.` }}
        </p>
        <ul :aria-label="t`기존 결함`">
          <li v-for="(defect, index) in pull.tierJudgment.preExistingDefects" :key="index">
            {{ say(defect.summary) }}<span v-if="defect.path" class="mono small"> · {{ defect.path }}</span>
          </li>
        </ul>
      </template>
      <p v-if="pull.tierJudgment.weakening.weakens" class="notice error">
        {{ t`약화 변경입니다. Milo는 병합하지 않으며 사람이 직접 병합해야 합니다.` }}
      </p>
      <p v-if="pull.tierFloor" class="small">
        {{ t`사람이 ${pull.tierFloor.tier}로 올린 하한이 유지됩니다.` }}
        <button
          v-if="canWrite && pull.remote.state === 'open'"
          :disabled="busy"
          @click="c.action(`pulls/${pull.id}/tier-floor`, undefined, t`등급 상향을 철회했습니다.`, 'DELETE')"
        >
          {{ t`상향 철회` }}
        </button>
      </p>
      <div v-if="canWrite && pull.tierJudgment.tier !== 'high'" class="actions">
        <button
          v-for="tier in pull.tierJudgment.tier === 'low' ? ['medium', 'high'] : ['high']"
          :key="tier"
          :disabled="busy"
          @click="c.action(`pulls/${pull.id}/tier-floor`, { tier }, t`등급을 ${tier}로 올렸습니다.`)"
        >
          {{ t`${tier}로 올리기` }}
        </button>
      </div>
      <form v-if="canWrite" @submit.prevent="recordCounterexample">
        <h3>{{ t`등급 이의·반례 후보` }}</h3>
        <p class="small muted">
          {{
            t`판정과 다른 등급을 확인했거나 병합 뒤 되돌림·결함이 있으면 이 판정에 연결한 별도 검증 사례로 남깁니다. 새 기준 개정의 검증에 쓰며, 활성 기준과 처리 모드는 바뀌지 않습니다.`
          }}
        </p>
        <div class="form-grid">
          <label
            >{{ t`피드백 종류`
            }}<select v-model="objectionKind">
              <option value="objection">{{ t`등급 이의` }}</option>
              <option value="revert" :disabled="pull.remote.state !== 'merged'">
                {{ t`병합 뒤 되돌림` }}
              </option>
              <option value="defect" :disabled="pull.remote.state !== 'merged'">{{ t`병합 뒤 결함` }}</option>
            </select></label
          ><label
            >{{ t`사람이 확인한 등급`
            }}<select v-model="objectionTier">
              <option value="low">{{ t`low (바로 병합)` }}</option>
              <option value="medium">{{ t`medium (리뷰어 1명)` }}</option>
              <option value="high">{{ t`high (리뷰어 2명)` }}</option>
            </select></label
          >
        </div>
        <label>{{ t`확인한 근거` }}<textarea v-model="objectionReason" rows="3" required /></label>
        <button :disabled="busy">{{ t`반례 후보 기록` }}</button>
      </form>
    </template>
    <h3>{{ t`외부 CI` }}</h3>
    <p class="muted">{{ t`필수 외부 CI만 인수 판정에 쓰며, 개발 검사 통과는 외부 CI 통과가 아닙니다.` }}</p>
    <p v-if="!requiredCi.length" class="muted">{{ t`현재 프로파일에 필수 외부 CI가 없습니다.` }}</p>
    <ul v-else :aria-label="t`필수 외부 CI`">
      <li v-for="item in requiredCi" :key="item.name">
        {{
          t`${item.name} · 필수 · ${
            item.check
              ? label(item.check.status) + ' · ' + (item.check.trusted ? t`출처 확인` : t`출처 미확인`)
              : t`미확인 (아직 보고되지 않음)`
          }`
        }}
      </li>
    </ul>
    <h4>{{ t`선택 검사` }}</h4>
    <p v-if="!optionalChecks.length" class="muted">{{ t`필수가 아닌 검사 결과가 없습니다.` }}</p>
    <ul v-else :aria-label="t`선택 검사`">
      <li v-for="check in optionalChecks" :key="check.name">
        {{
          t`${check.name} · 선택 · ${label(check.status)} · ${check.trusted ? t`출처 확인` : t`출처 미확인`}`
        }}
      </li>
    </ul>
    <details>
      <summary>{{ t`현재 차이 ${pull.remote.files.length}개` }}</summary>
      <div class="scroll-region" tabindex="0" :aria-label="t`PR 차이`">
        <div v-for="file in pull.remote.files" :key="file.path">
          <h4>
            {{ file.path }}
            <span class="muted">+{{ file.additions }} / −{{ file.deletions }} · {{ file.kind }}</span>
          </h4>
          <pre>{{ file.patch ?? t`텍스트 차이를 확인할 수 없습니다.` }}</pre>
        </div>
      </div>
    </details>
    <div class="actions">
      <button
        :disabled="busy"
        @click="c.action(`pulls/${pull.id}/refresh`, {}, t`현재 원격 상태를 확인했습니다.`)"
      >
        {{ t`원격 상태 갱신` }}</button
      ><button
        v-if="canWrite"
        :disabled="busy"
        @click="c.action(`pulls/${pull.id}/classify`, {}, t`현재 차이의 리뷰 등급을 확인했습니다.`)"
      >
        {{ t`리뷰 등급 확인` }}</button
      ><button
        v-if="isAdmin"
        class="primary"
        :disabled="busy"
        @click="c.action(`pulls/${pull.id}/merge`, {}, t`현재 CI·권한·보호 조건과 병합 결과를 확인했습니다.`)"
      >
        {{ t`병합 조건 확인·실행` }}
      </button>
    </div>
  </section>
  <section
    v-if="isAdmin && state?.unsettledWrites?.length"
    class="panel"
    :aria-label="t`결과 확인이 필요한 외부 쓰기`"
  >
    <h2>{{ t`결과 확인이 필요한 외부 쓰기` }}</h2>
    <p class="small muted">
      {{
        t`Milo가 다시 조회해도 결과를 확인하지 못한 쓰기는 같은 논리 변경의 다음 쓰기를 막습니다. 공급자에서 반영되지 않았음을 직접 확인했다면 근거를 남기고 미반영으로 확정합니다. PR 전달이 만든 PR을 사람이 rebase나 강제 push로 다시 썼다면 사람이 다시 쓴 PR로 확정합니다. 쓰기의 변경은 PR에 보이지만 Milo의 커밋을 하나로 특정할 수 없거나, 공급자가 나열하는 상한 때문에 PR의 커밋을 끝까지 읽지 못한다면 반영(커밋 특정 불가)으로 확정합니다. Milo는 그 쓰기의 head를 기록하지 않고, PR이 끝나면 다음 개정을 새 PR로 전달합니다. PR 병합은 공급자에서 PR이 병합되지도 병합 대기열에 있지도 않음을 확인했을 때만 미반영으로 확정하며, Milo는 그 head의 병합 조건을 다시 확인해 병합합니다. 응답을 받지 못한 요청은 늦게 반영될 수 있으므로, 표시된 시각에서 16분이 지나야 미반영으로 확정할 수 있습니다. 확정 직전에 한 번 더 조회해 확정과 다른 결과가 보이거나 조회에 실패하면 거절합니다.`
      }}
    </p>
    <form
      v-for="write in state.unsettledWrites"
      :key="write.id"
      :aria-label="t`${writeLabel(write.kind)} ${write.targetId.slice(0, 8)} 결과 확정`"
      @submit.prevent="settleWrite(write)"
    >
      <p>
        {{ writeLabel(write.kind) }} · <span class="mono">{{ write.targetId.slice(0, 8) }}</span> ·
        {{ write.state === 'unknown' ? t`결과 미확인` : t`전송 결과 대기` }} ·
        {{ formatTime(write.updatedAt) }}
      </p>
      <label
        >{{ t`확인한 근거` }}<textarea v-model="writeReasons[write.id]" rows="2" maxlength="2000" required />
      </label>
      <div class="actions">
        <button :disabled="busy || !writeReasons[write.id]?.trim()">{{ t`미반영으로 확정` }}</button>
        <button
          v-if="write.kind === 'publish'"
          type="button"
          :disabled="busy || !writeReasons[write.id]?.trim()"
          @click="settleWrite(write, 'rewritten')"
        >
          {{ t`사람이 다시 쓴 PR로 확정` }}
        </button>
        <button
          v-if="write.kind !== 'merge'"
          type="button"
          :disabled="busy || !writeReasons[write.id]?.trim()"
          @click="settleWrite(write, 'unidentified')"
        >
          {{ t`반영(커밋 특정 불가)으로 확정` }}
        </button>
      </div>
    </form>
  </section>
  <section v-if="(run || pull) && canWrite" class="panel">
    <h2>{{ t`실패·분류 피드백` }}</h2>
    <form @submit.prevent="sendFeedback">
      <label>{{ t`확인한 문제와 근거` }}<textarea v-model="feedback" rows="3" required /></label>
      <div class="actions">
        <button :disabled="busy">{{ t`피드백 기록` }}</button>
      </div>
    </form>
  </section>
  <ReviewsArea @inspect-run="selectRun" />
</template>
