<script setup lang="ts">
import WorkScopeDetails from './WorkScopeDetails.vue'
import DecisionScopeDetails from './DecisionScopeDetails.vue'
import { computed, ref } from 'vue'
import type { Decision, WorkRequest } from '@milo/core'
import { snapshot, useConsole } from '../console'
import { formatTime, formatUsd, label, minutes, requestCost } from '../display'
import { languageTag, say, t } from '../language'
const c = useConsole(),
  { state, busy, canWrite } = c
const title = ref(''),
  body = ref(''),
  selected = ref(''),
  reviewed = ref<Decision | null>(null),
  reviewedGroup = ref<Decision[]>([]),
  editing = ref(false),
  editedBody = ref(''),
  verification = ref(''),
  opinion = ref(''),
  answer = ref(''),
  feedback = ref('')
const request = computed(() => state.value?.requests.find((item) => item.id === selected.value))
const decisions = computed(
  () => state.value?.decisions.filter((item) => item.requestId === selected.value) ?? []
)
// The request's estimated cost: the amounts its runs' ends froze, never a bill or a condition of the work.
const cost = computed(() => requestCost(state.value?.runs ?? [], selected.value))
// A replaced revision stays readable, but its newer revision is the one that is answered and executed. An edit
// recorded while Milo's ticket review label is on the ticket replaces nothing until the label is taken off.
const superseded = computed(
  () =>
    !!request.value &&
    !!state.value?.requests.some((item) => item.predecessorId === request.value!.id && !item.unapplied)
)
// A request a ticket connection took in is answered only by editing its ticket; alarms come in from CloudWatch.
const ticketRequest = computed(
  () =>
    !!request.value &&
    !request.value.origin &&
    !['direct', 'cloudwatch'].includes(request.value.source.provider)
)
const isReturned = (decision: Decision) => ['changes_requested', 'rejected'].includes(decision.status)
// The latest run that redrafts the decision from the opinion of its latest return.
function redraftOf(decision: Decision) {
  const returnedAt = (decision.opinion?.revision ?? 0) + 1
  return state.value?.runs
    .filter((run) => run.redraft?.decisionId === decision.id && run.redraft.revision === returnedAt)
    .sort((a, b) => b.createdAt - a.createdAt)[0]
}
// What becomes of a returned decision: Milo redrafts it once, and says why when it could not.
function redraftState(decision: Decision) {
  if (!isReturned(decision) || !decision.opinion) return null
  const run = redraftOf(decision),
    refused = request.value?.redraftRefused
  // Work held with its ticket is cancelled with this stage and goes on by itself when the ticket comes back.
  if (run?.status === 'cancelled' && run.stage === 'held')
    return { error: false, text: t`티켓이 작업 상태로 돌아오면 ADR을 이어서 다시 씁니다.` }
  if (run && ['failed', 'cancelled'].includes(run.status))
    return {
      error: true,
      text: t`남긴 의견으로 ADR을 다시 쓰지 못했습니다: ${label(run.reason ?? run.stage)}. ADR 후보 만들기로 다시 시도할 수 있습니다.`,
    }
  if (run && !['queued', 'running'].includes(run.status))
    return {
      error: true,
      text: t`ADR을 다시 쓰던 실행이 멈췄습니다: ${label(run.reason ?? run.status)}. 실행 화면에서 이어가거나 취소해 주세요.`,
    }
  if (run) return { error: false, text: t`남긴 의견으로 ADR을 다시 쓰고 있습니다: ${label(run.status)}` }
  if (refused?.decisionId === decision.id && refused.revision === decision.revision)
    return {
      error: true,
      text: t`이 요청의 누적 한도가 남지 않아 ADR을 다시 쓰지 않았습니다. 돌려보낸 후보와 의견은 그대로 있습니다.`,
    }
  return { error: false, text: t`남긴 의견으로 ADR을 한 번 다시 씁니다. 순서를 기다립니다.` }
}
async function submitAnswer() {
  if (!request.value) return
  const result = await c.action<WorkRequest>(
    `requests/${request.value.id}/answer`,
    { revision: request.value.revision, body: answer.value },
    t`답변을 새 요청 개정으로 기록했습니다. 같은 요청을 다시 분석합니다.`
  )
  if (result) {
    answer.value = ''
    selected.value = result.id
  }
}
async function submitFeedback() {
  if (!request.value) return
  const result = await c.action(
    'feedback',
    { targetType: 'request', targetId: request.value.id, body: feedback.value },
    t`업무 피드백을 다음 리뷰의 근거로 기록했습니다.`
  )
  if (result) feedback.value = ''
}
async function submit() {
  const result = await c.action<WorkRequest>(
    'requests',
    { title: title.value, body: body.value },
    t`요청을 접수했습니다. 준비된 기준선으로 분석합니다.`
  )
  if (result) {
    title.value = ''
    body.value = ''
    selected.value = result.id
  }
}
function openDecision(decision: Decision) {
  reviewedGroup.value = []
  reviewed.value = snapshot(decision)
  editing.value = false
  opinion.value = ''
  editedBody.value = decision.body
  verification.value = decision.verification.join('\n')
}
function openGroup() {
  const group = new Map<string, Decision>()
  const visit = (decision: Decision) => {
    if (group.has(decision.id)) return
    group.set(decision.id, snapshot(decision))
    for (const id of decision.prerequisites) {
      const dependency = state.value?.decisions.find((item) => item.id === id)
      if (dependency) visit(dependency)
    }
  }
  for (const decision of decisions.value) visit(decision)
  reviewed.value = null
  reviewedGroup.value = [...group.values()]
}
async function reviewGroup() {
  const result = await c.action<Decision[]>(
    'decisions/review',
    {
      decisions: reviewedGroup.value.map((decision) => ({ id: decision.id, revision: decision.revision })),
      action: 'approve',
    },
    t`검토한 결정과 선행 결정의 개정을 함께 승인했습니다.`
  )
  if (result) reviewedGroup.value = result
}
async function review(action: 'approve' | 'request_changes' | 'reject') {
  if (!reviewed.value) return
  const result = await c.action<Decision>(
    `decisions/${reviewed.value.id}/review`,
    {
      revision: reviewed.value.revision,
      action,
      ...(action === 'approve' ? {} : { opinion: opinion.value }),
    },
    action === 'approve'
      ? t`검토한 ADR 개정을 승인했습니다. 준비 조건이 맞으면 구현을 시작합니다.`
      : t`의견을 기록했습니다. 같은 요청에서 의견을 반영해 ADR을 다시 씁니다.`
  )
  if (result) openDecision(result)
}
async function save() {
  if (!reviewed.value) return
  const result = await c.action<Decision>(
    `decisions/${reviewed.value.id}`,
    {
      revision: reviewed.value.revision,
      body: editedBody.value,
      verification: verification.value.split('\n').filter(Boolean),
      prerequisites: reviewed.value.prerequisites,
    },
    t`새 제안 개정을 저장했습니다.`,
    'PUT'
  )
  if (result) openDecision(result)
}
function selectRequest(id: string) {
  selected.value = id
  reviewed.value = null
  reviewedGroup.value = []
}
</script>
<template>
  <section v-if="canWrite" class="panel">
    <h2>{{ t`새 요청` }}</h2>
    <p class="muted">{{ t`수정할 문제나 필요한 기능을 적어 주세요. 계약 변경은 ADR 확인을 거칩니다.` }}</p>
    <form @submit.prevent="submit">
      <label
        >{{ t`요청 제목`
        }}<input
          v-model="title"
          required
          maxlength="300"
          :placeholder="t`예: 주문 조회에 배송 상태 필터 추가`" /></label
      ><label
        >{{ t`요청 내용`
        }}<textarea
          v-model="body"
          required
          rows="4"
          :placeholder="t`현재 동작, 기대하는 결과와 확인할 조건을 적어 주세요.`"
        />
      </label>
      <div class="form-footer">
        <span class="small muted">{{ t`오류가 나도 입력한 내용은 유지됩니다.` }}</span
        ><button class="primary" :disabled="busy">{{ t`요청 접수` }}</button>
      </div>
    </form>
  </section>
  <div class="split-layout">
    <section class="panel">
      <h2>
        {{ t`요청함` }} <span class="count">{{ state?.requests.length ?? 0 }}</span>
      </h2>
      <p v-if="!state?.requests.length" class="empty compact">
        {{ t`새 요청과 연결한 티켓·알림이 여기에 나타납니다.` }}
      </p>
      <button
        v-for="item in [...(state?.requests ?? [])].reverse()"
        :key="item.id"
        class="list-item"
        :class="{ selected: selected === item.id }"
        @click="selectRequest(item.id)"
      >
        <span class="record-title"
          ><span class="badge" :data-status="item.state">{{ label(item.state) }}</span
          ><span class="small muted">{{ item.source.provider }}</span
          ><span v-if="item.origin" class="small muted">{{
            item.origin === 'subtask'
              ? t`하위 작업${item.dependsOn?.length ? t` · 선행 ${item.dependsOn.length}개` : ''}`
              : t`발견 작업`
          }}</span
          ><span v-if="item.canary" class="small muted">{{
            t`카나리 · ${label(item.canary.outcome)}`
          }}</span></span
        ><strong>{{ item.title }}</strong
        ><small>{{ formatTime(item.createdAt) }}</small>
      </button>
    </section>
    <section class="panel detail-panel">
      <template v-if="request"
        ><div class="section-heading">
          <h2>{{ request.title }}</h2>
          <span class="badge">{{ label(request.state) }}</span>
        </div>
        <p v-if="request.canary" class="notice">
          {{
            t`팩토리 카나리(${request.canary.day}) · ${label(request.canary.outcome)}. Milo가 매일 만드는 확인용 요청이며, 판정 뒤 PR을 병합하지 않고 닫습니다.`
          }}
        </p>
        <pre class="prose">{{ request.body }}</pre>
        <p v-if="superseded" class="notice">
          {{ t`이 개정 이후의 새 요청 개정이 있습니다. 새 개정에서 답변하고 실행합니다.` }}
        </p>
        <p v-if="request.unapplied" class="notice">
          {{
            t`리뷰를 통과한 티켓에 리뷰됨 라벨이 있는 동안 고친 내용이라 작업에 반영되지 않았습니다. 티켓에서 리뷰됨 라벨을 떼면 다시 리뷰합니다.`
          }}
        </p>
        <a v-if="request.source.url" :href="request.source.url" target="_blank" rel="noreferrer">{{
          t`원래 티켓·알림 열기 ↗`
        }}</a>
        <p v-if="cost.runs" class="small" :aria-label="t`실행 비용`">
          <strong>{{ t`추정 비용` }}</strong>
          {{
            t`${cost.usd === null ? t`단가 없음` : formatUsd(cost.usd) + t` (추정)`} · 토큰 입력 ${cost.inputTokens.toLocaleString(languageTag())}(캐시 ${cost.cachedInputTokens.toLocaleString(languageTag())}) · 출력 ${cost.outputTokens.toLocaleString(languageTag())} · 활성 ${minutes(cost.activeMs)}분`
          }}<template v-if="cost.unpriced"> · {{ t`단가 없음 실행 ${cost.unpriced}개` }}</template>
        </p>
        <p v-if="ticketRequest && request.state === 'needs_clarification' && !superseded" class="notice">
          {{
            t`티켓에서 온 요청은 티켓 본문을 고쳐서 답합니다. 티켓의 Milo 상태 코멘트에 있는 빠진 항목과 질문을 티켓 본문에 적으면 다음 주기에 다시 리뷰합니다.`
          }}
        </p>
        <div v-if="request.analysis" class="analysis">
          <h3>{{ label(request.analysis.kind) }}</h3>
          <p>{{ say(request.analysis.summary) }}</p>
          <p class="small">{{ t`업무 중요도: ${label(request.analysis.importance)}` }}</p>
          <WorkScopeDetails :analysis="request.analysis" />
          <p class="small">
            {{
              request.analysis.ontologyId
                ? t`온톨로지 기준: ` + request.analysis.ontologyId
                : t`온톨로지 미사용`
            }}
          </p>
          <details>
            <summary>{{ t`확인할 검사 후보` }}</summary>
            <ul v-if="request.analysis.checkCandidates?.length">
              <li v-for="check in request.analysis.checkCandidates" :key="check">{{ check }}</li>
            </ul>
            <p v-else class="muted">{{ t`검사 후보를 확인해야 합니다.` }}</p>
          </details>
          <p v-for="item in request.analysis.uncertainties" :key="item" class="error">{{ say(item) }}</p>
          <form
            v-if="canWrite && request.state === 'needs_clarification' && !superseded && !ticketRequest"
            @submit.prevent="submitAnswer"
          >
            <label
              >{{ t`위 확인 사항에 대한 업무 답변`
              }}<textarea v-model="answer" rows="4" required maxlength="20000" />
            </label>
            <p class="small muted">
              {{ t`답변은 요청의 새 개정이 되어 다시 분석됩니다. 승인이나 권한으로 쓰이지 않습니다.` }}
            </p>
            <button class="primary" :disabled="busy || !answer.trim()">{{ t`답변하고 다시 분석` }}</button>
          </form>
          <details>
            <summary>{{ t`영향 범위와 근거` }}</summary>
            <p v-for="path in request.analysis.affectedPaths" :key="path" class="mono small">{{ path }}</p>
            <blockquote v-for="item in request.analysis.evidence" :key="item.path + item.quote">
              <strong>{{ item.path }}</strong>
              <p>{{ item.quote }}</p>
            </blockquote>
          </details>
        </div>
        <div v-if="canWrite && !superseded && !request.unapplied" class="actions">
          <!-- A split request and one whose subtasks all ended do no work of their own. -->
          <button
            v-if="request.state !== 'split' && request.state !== 'done'"
            :disabled="busy"
            @click="
              c.action('runs', { kind: 'analysis', requestId: request.id }, t`요청 분석을 등록했습니다.`)
            "
          >
            {{ t`현재 기준으로 분석` }}</button
          ><button
            v-if="request.state === 'needs_decision'"
            :disabled="busy"
            @click="
              c.action('runs', { kind: 'decision', requestId: request.id }, t`ADR 후보 작성을 등록했습니다.`)
            "
          >
            {{ t`ADR 후보 만들기` }}</button
          ><button
            v-if="request.state === 'ready'"
            class="primary"
            :disabled="busy"
            @click="
              c.action(
                'runs',
                { kind: 'change', requestId: request.id },
                t`코드 수정·검사·PR 전달을 등록했습니다.`
              )
            "
          >
            {{ t`수정·검사·PR 만들기` }}
          </button>
        </div>
        <form v-if="canWrite" @submit.prevent="submitFeedback">
          <label
            >{{ t`업무 피드백 (결과가 업무와 다른 점, 바뀐 규칙)`
            }}<textarea v-model="feedback" rows="3" required />
          </label>
          <button :disabled="busy || !feedback.trim()">{{ t`피드백 남기기` }}</button>
        </form>
        <div v-if="decisions.length" class="decision-list">
          <h3>{{ t`확인할 ADR` }}</h3>
          <button
            v-if="decisions.length > 1 || decisions.some((decision) => decision.prerequisites.length)"
            @click="openGroup"
          >
            {{ t`요청과 선행 결정 함께 검토` }}
          </button>
          <button
            v-for="decision in decisions"
            :key="decision.id"
            class="list-item"
            @click="openDecision(decision)"
          >
            <strong>{{ decision.title }}</strong
            ><small>{{ t`${label(decision.status)} · 개정 ${decision.revision}` }}</small>
            <small v-if="redraftState(decision)" :class="{ error: redraftState(decision)!.error }">{{
              redraftState(decision)!.text
            }}</small>
          </button>
        </div></template
      >
      <div v-else class="empty">
        <span class="empty-symbol">↗</span>
        <h3>{{ t`요청을 선택하세요.` }}</h3>
        <p>{{ t`분류 결과와 변경 근거, 필요한 결정을 확인합니다.` }}</p>
      </div>
    </section>
  </div>
  <section v-if="reviewedGroup.length" class="panel">
    <div class="section-heading">
      <h2>{{ t`결정 묶음 검토` }}</h2>
      <button @click="reviewedGroup = []">{{ t`묶음 검토 닫기` }}</button>
    </div>
    <article v-for="decision in reviewedGroup" :key="decision.id">
      <h3>{{ t`${decision.title} · 개정 ${decision.revision}` }}</h3>
      <p class="small">{{ label(decision.status) }}</p>
      <p
        v-if="state?.decisions.find((item) => item.id === decision.id)?.revision !== decision.revision"
        class="notice error"
      >
        {{ t`새 개정이 있습니다. 이 묶음의 이전 승인은 새 개정에 적용되지 않습니다.` }}
      </p>
      <pre class="prose document">{{ decision.body }}</pre>
      <DecisionScopeDetails :decision="decision" />
      <ul>
        <li v-for="criterion in decision.verification" :key="criterion">{{ say(criterion) }}</li>
      </ul>
      <p v-if="decision.prerequisites.length" class="small">
        {{ t`선행 결정: ${decision.prerequisites.join(', ')}` }}
      </p>
    </article>
    <button
      v-if="canWrite"
      class="primary"
      :disabled="busy || reviewedGroup.every((decision) => decision.status === 'approved')"
      @click="reviewGroup"
    >
      {{ t`검토한 ${reviewedGroup.length}개 개정 함께 승인` }}
    </button>
  </section>
  <section v-if="reviewed" class="panel">
    <div class="section-heading">
      <div>
        <div class="eyebrow">DECISION REVIEW</div>
        <h2>{{ reviewed.title }}</h2>
        <p class="muted">{{ t`검토 중인 개정 ${reviewed.revision} · ${label(reviewed.status)}` }}</p>
      </div>
      <button @click="reviewed = null">{{ t`검토 닫기` }}</button>
    </div>
    <p
      v-if="state?.decisions.find((item) => item.id === reviewed?.id)?.revision !== reviewed.revision"
      class="notice error"
    >
      {{ t`새 개정이 있습니다. 이전 화면의 승인은 새 개정에 적용되지 않습니다.`
      }}<button @click="openDecision(state!.decisions.find((item) => item.id === reviewed?.id)!)">
        {{ t`최신 개정 열기` }}
      </button>
    </p>
    <template v-if="!editing">
      <div v-if="reviewed.opinion" class="notice">
        <strong>{{
          t`개정 ${reviewed.opinion.revision}에 남긴 의견 (${label(reviewed.opinion.action === 'reject' ? 'rejected' : 'changes_requested')})`
        }}</strong>
        <pre class="prose">{{ reviewed.opinion.body }}</pre>
        <p v-if="redraftState(reviewed)" :class="{ error: redraftState(reviewed)!.error }">
          {{ redraftState(reviewed)!.text }}
        </p>
        <p
          v-else-if="
            redraftOf(reviewed)?.status === 'completed' && reviewed.revision === reviewed.opinion.revision + 2
          "
        >
          {{ t`Milo가 이 의견을 반영해 다시 쓴 후보입니다. 의견은 승인이 아니므로 새 개정을 확인해 주세요.` }}
        </p>
      </div>
      <pre class="prose document">{{ reviewed.body }}</pre>
      <DecisionScopeDetails :decision="reviewed" />
      <h3>{{ t`완료 확인 기준` }}</h3>
      <ul>
        <li v-for="criterion in reviewed.verification" :key="criterion">{{ say(criterion) }}</li>
      </ul>
      <p v-if="reviewed.prerequisites.length" class="small">
        {{ t`선행 결정: ${reviewed.prerequisites.join(', ')}` }}
      </p>
      <label v-if="canWrite"
        >{{ t`수정 요청이나 거절에 남길 의견` }}
        <span class="muted small">{{
          ticketRequest
            ? t`이 의견으로 ADR을 한 번 다시 씁니다. 필수 시나리오와 완료 확인 기준은 티켓을 고쳐야 바뀝니다.`
            : t`이 의견으로 ADR을 한 번 다시 씁니다. 필수 시나리오와 완료 확인 기준은 새 요청으로만 바뀝니다.`
        }}</span
        ><textarea v-model="opinion" rows="3" maxlength="4000" />
      </label>
      <div v-if="canWrite" class="actions">
        <button class="primary" :disabled="busy || reviewed.status === 'approved'" @click="review('approve')">
          {{ t`이 개정 승인` }}</button
        ><button :disabled="busy || !opinion.trim()" @click="review('request_changes')">
          {{ t`수정 요청` }}</button
        ><button :disabled="busy || !opinion.trim()" @click="review('reject')">{{ t`거절` }}</button
        ><button :disabled="busy" @click="editing = true">{{ t`후보 수정` }}</button>
      </div></template
    >
    <form v-else @submit.prevent="save">
      <label>{{ t`ADR 본문` }}<textarea v-model="editedBody" rows="14" required /></label
      ><label
        >{{ t`완료 확인 기준` }} <span class="muted small">{{ t`한 줄에 하나씩` }}</span
        ><textarea v-model="verification" rows="4" required />
      </label>
      <div class="actions">
        <button class="primary" :disabled="busy">{{ t`새 제안 개정 저장` }}</button
        ><button type="button" @click="editing = false">{{ t`편집 닫기` }}</button>
      </div>
    </form>
  </section>
</template>
