<script setup lang="ts">
import { computed, ref } from 'vue'
import {
  FIXED_PERSPECTIVE_CONDITIONS,
  type Policy,
  type Project,
  type ReviewTier,
  type TierRubric,
} from '@milo/core'
import { snapshot, useConsole } from '../console'
import { label } from '../display'
import { say, t } from '../language'
const c = useConsole(),
  { state, busy, canWrite, isAdmin } = c
const remoteId = ref(''),
  tier = ref<ReviewTier>('medium'),
  purpose = ref<'training' | 'validation'>('training'),
  explanation = ref(''),
  name = ref(''),
  training = ref<string[]>([]),
  validation = ref<string[]>([]),
  reviewed = ref<Policy | null>(null),
  edit = ref(false),
  rubricText = ref(''),
  rubricError = ref('')
const reviewMode = ref<'manual' | 'display' | 'apply'>(state.value?.project.reviewMode ?? 'manual')
const trainingExamples = computed(
  () => state.value?.examples.filter((example) => example.purpose === 'training' && example.tier) ?? []
)
const validationExamples = computed(
  () => state.value?.examples.filter((example) => example.purpose === 'validation' && example.tier) ?? []
)
const remoteOf = (id: string) => state.value?.examples.find((example) => example.id === id)?.remote.remoteId
const counterexampleKind = {
  objection: '등급 이의',
  revert: '병합 뒤 되돌림',
  defect: '병합 뒤 결함',
} as const
/** Validation outcomes in the one set of terms the rubric screen uses. */
const outcomeLabel = { match: '일치', over: '과대 등급', under: '과소 등급', unknown: '미확인' } as const
const overRate = computed(() => {
  const rows = reviewed.value?.validation ?? []
  const over = rows.filter((row) => row.outcome === 'over').length
  return rows.length ? `${over}/${rows.length}` : '0/0'
})
/** The reviewed revision as the API last showed it; absent once a newer revision replaced it. */
const shown = computed(() =>
  state.value?.policies.find(
    (item) => item.id === reviewed.value?.id && item.revision === reviewed.value?.revision
  )
)
/** Why the API refuses activating the reviewed revision now; the console only shows it. */
const activationProblems = computed(() => shown.value?.activationProblems ?? [])
const activationBlocked = computed(() => !shown.value || activationProblems.value.length > 0)
const numbers = (ids: readonly string[]) => ids.map((id) => '#' + remoteOf(id)).join(', ')
async function mark() {
  const result = await c.action(
    'examples',
    { remoteId: remoteId.value, tier: tier.value, purpose: purpose.value, explanation: explanation.value },
    t`실제 PR 차이와 사람이 판단한 등급을 고정해 기록했습니다.`
  )
  if (result) {
    remoteId.value = ''
    explanation.value = ''
  }
}
async function draft() {
  const result = await c.action<Policy>(
    'policies',
    { name: name.value, trainingIds: training.value },
    t`마킹 예시에서 등급 기준 초안을 만들었습니다. 별도 사례로 검증하세요.`
  )
  if (result) open(result)
}
function open(policy: Policy) {
  reviewed.value = snapshot(policy)
  validation.value = []
  edit.value = false
  rubricText.value = JSON.stringify(policy.rubric ?? null, null, 2)
  rubricError.value = ''
}
async function validate() {
  if (!reviewed.value) return
  const result = await c.action<Policy>(
    `policies/${reviewed.value.id}/validate`,
    { revision: reviewed.value.revision, exampleIds: validation.value },
    t`별도 사례의 판정·과소 등급·미확인을 기록했습니다.`
  )
  if (result) open(result)
}
async function activate() {
  if (!reviewed.value) return
  const result = await c.action<Policy>(
    `policies/${reviewed.value.id}/activate`,
    { revision: reviewed.value.revision },
    t`검증한 등급 기준 개정을 활성화했습니다.`
  )
  if (result) open(result)
}
async function archive() {
  if (!reviewed.value) return
  const result = await c.action<Policy>(
    `policies/${reviewed.value.id}/archive`,
    { revision: reviewed.value.revision },
    t`등급 기준 개정을 보관했습니다. 보관한 개정은 다시 활성화하지 않습니다.`
  )
  if (result) open(result)
}
async function saveRevision() {
  if (!reviewed.value) return
  let rubric: TierRubric
  try {
    rubric = JSON.parse(rubricText.value) as TierRubric
  } catch {
    rubricError.value = t`기준을 JSON으로 읽을 수 없습니다.`
    return
  }
  const result = await c.action<Policy>(
    'policies',
    {
      name: reviewed.value.name,
      trainingIds: reviewed.value.trainingIds,
      parentId: reviewed.value.id,
      rubric,
    },
    t`새 기준 개정을 만들었습니다. 다시 검증한 뒤 활성화하세요.`
  )
  if (result) open(result)
}
async function saveMode() {
  const project = state.value?.project
  if (!project) return
  await c.action<Project>(
    'review-mode',
    { revision: project.revision, mode: reviewMode.value },
    t`리뷰 등급 처리 모드를 저장했습니다.`
  )
}
</script>
<template>
  <section class="panel intro-panel">
    <div>
      <div class="eyebrow">EXAMPLES → RUBRIC → VALIDATION</div>
      <h2>{{ t`PR 리뷰 등급 기준을 예시로 정의합니다.` }}</h2>
      <p>
        {{
          t`low는 바로 병합, medium은 리뷰어 1명, high는 리뷰어 2명의 승인이 필요합니다. 도출에 쓰지 않은 사례를 판정 가능한 등급마다 하나 이상 확인하고, 과소 등급과 미확인이 없을 때만 활성화합니다.`
        }}
      </p>
    </div>
    <span class="badge">{{ t`처리 모드: ${label(state?.project.reviewMode ?? 'manual')}` }}</span>
  </section>
  <section v-if="isAdmin" class="panel">
    <h2>{{ t`처리 모드` }}</h2>
    <form class="activation" @submit.prevent="saveMode">
      <label
        >{{ t`리뷰 등급 처리`
        }}<select v-model="reviewMode">
          <option value="manual">{{ t`수동 검토 (Milo 화면에만 표시)` }}</option>
          <option value="display">{{ t`표시만 (PR에 등급 게시)` }}</option>
          <option value="apply">{{ t`적용 (리뷰어 요청·승인 확인·조건부 병합)` }}</option>
        </select></label
      >
      <p class="small muted">
        {{
          t`적용은 CI 조회·리뷰어 요청과 승인 확인·조건부 병합 능력이 모두 확인된 연결에서만 선택됩니다. CodeCommit 연결은 활성 프로젝트 리뷰어가 한 명 이상 있어야 하며, 적용 중 리뷰어가 모두 빠지면 Milo가 리뷰 요청과 병합을 멈춥니다.`
        }}
      </p>
      <button class="primary" :disabled="busy">{{ t`처리 모드 저장` }}</button>
    </form>
  </section>
  <div v-if="canWrite" class="split-layout">
    <section class="panel">
      <h2>{{ t`PR 등급 예시 마킹` }}</h2>
      <form @submit.prevent="mark">
        <label
          >{{ t`연결 저장소의 PR 번호`
          }}<input v-model="remoteId" inputmode="numeric" pattern="[0-9]+" required
        /></label>
        <div class="form-grid">
          <label
            >{{ t`사람이 판단한 등급`
            }}<select v-model="tier">
              <option value="low">{{ t`low (바로 병합)` }}</option>
              <option value="medium">{{ t`medium (리뷰어 1명)` }}</option>
              <option value="high">{{ t`high (리뷰어 2명)` }}</option>
            </select></label
          ><label
            >{{ t`사용 목적`
            }}<select v-model="purpose">
              <option value="training">{{ t`기준 도출` }}</option>
              <option value="validation">{{ t`별도 검증` }}</option>
            </select></label
          >
        </div>
        <label
          >{{ t`판단 근거`
          }}<textarea
            v-model="explanation"
            rows="3"
            required
            :placeholder="t`어떤 변경이며 왜 이 등급의 리뷰가 필요한지 적어 주세요.`"
          /></label
        ><button :disabled="busy">{{ t`실제 PR을 읽고 마킹` }}</button>
      </form>
    </section>
    <section class="panel">
      <h2>{{ t`기준 초안` }}</h2>
      <form @submit.prevent="draft">
        <label
          >{{ t`기준 이름` }}<input v-model="name" required :placeholder="t`예: 저장소 기본 등급 기준`"
        /></label>
        <fieldset>
          <legend>{{ t`기준 도출에 사용할 예시` }}</legend>
          <p v-if="!trainingExamples.length" class="muted small">
            {{ t`먼저 등급 예시를 하나 이상 마킹하세요.` }}
          </p>
          <label v-for="example in trainingExamples" :key="example.id" class="checkbox"
            ><input v-model="training" type="checkbox" :value="example.id" />{{ example.tier }} · #{{
              example.remote.remoteId
            }}
            {{ example.remote.title }}</label
          >
        </fieldset>
        <button class="primary" :disabled="busy || !training.length">{{ t`예시에서 초안 만들기` }}</button>
      </form>
    </section>
  </div>
  <section class="panel">
    <h2>{{ t`기준 목록` }}</h2>
    <div v-if="!state?.policies.length" class="empty compact">
      <span class="empty-symbol">◎</span>
      <h3>{{ t`활성 등급 기준이 없습니다.` }}</h3>
      <p>{{ t`기준이 없으면 모든 Milo PR은 high로 판정되어 리뷰어 2명의 승인이 필요합니다.` }}</p>
    </div>
    <button
      v-for="policy in [...(state?.policies ?? [])].reverse()"
      :key="policy.id"
      class="list-item"
      @click="open(policy)"
    >
      <span class="record-title"
        ><strong>{{ policy.name }}</strong
        ><span class="badge" :data-status="policy.status">{{ label(policy.status) }}</span></span
      ><small>{{
        t`${policy.rubric ? t`바로 머지 범주 ${policy.rubric.fastLanes.length}개` : t`등급 기준 없음`} · 개정 ${policy.revision}`
      }}</small>
    </button>
  </section>
  <section v-if="reviewed" class="panel">
    <div class="section-heading">
      <div>
        <h2>{{ reviewed.name }}</h2>
        <p class="muted">{{ t`검토 중인 개정 ${reviewed.revision} · ${label(reviewed.status)}` }}</p>
      </div>
      <button @click="reviewed = null">{{ t`검토 닫기` }}</button>
    </div>
    <p
      v-if="state?.policies.find((item) => item.id === reviewed?.id)?.revision !== reviewed.revision"
      class="notice error"
    >
      {{ t`더 최신인 개정이 있습니다. 목록에서 현재 기준을 다시 열어 주세요.` }}
    </p>
    <template v-if="!edit">
      <p>{{ say(reviewed.rationale) }}</p>
      <template v-if="reviewed.rubric">
        <dl class="facts">
          <div>
            <dt>{{ t`복잡도 low` }}</dt>
            <dd>
              {{
                t`${reviewed.rubric.complexity.low.maxLines}행 · ${reviewed.rubric.complexity.low.maxFiles}개 파일 · 업무 경계 ${reviewed.rubric.complexity.low.maxContexts}개 이하`
              }}
            </dd>
          </div>
          <div>
            <dt>{{ t`복잡도 medium` }}</dt>
            <dd>
              {{
                t`${reviewed.rubric.complexity.medium.maxLines}행 · ${reviewed.rubric.complexity.medium.maxFiles}개 파일 · 업무 경계 ${reviewed.rubric.complexity.medium.maxContexts}개 이하`
              }}
            </dd>
          </div>
          <div>
            <dt>{{ t`핵심 업무 경계·규칙` }}</dt>
            <dd>
              {{
                [...reviewed.rubric.business.coreContexts, ...reviewed.rubric.business.coreRules].join(
                  ', '
                ) || t`없음`
              }}
            </dd>
          </div>
          <div>
            <dt>{{ t`추가 상향 범주` }}</dt>
            <dd>{{ reviewed.rubric.extraHigh.map((item) => item.name).join(', ') || t`없음` }}</dd>
          </div>
        </dl>
        <h3>{{ t`관점별 low·medium 조건` }}</h3>
        <p class="small muted">
          {{
            t`기준은 복잡도 조건만 정합니다. 나머지 세 관점은 기준이 바꾸지 못하는 고정 규칙을 따르며, 고정 상향 범주와 미확인은 언제나 high입니다.`
          }}
        </p>
        <ul :aria-label="t`관점별 low·medium 조건`">
          <li>
            <strong>{{ say(FIXED_PERSPECTIVE_CONDITIONS.business.name) }}</strong> · low:
            {{ say(FIXED_PERSPECTIVE_CONDITIONS.business.low) }} · medium:
            {{ say(FIXED_PERSPECTIVE_CONDITIONS.business.medium) }}
            <span class="muted">{{ t`— 근거: 리뷰 등급 판정의 고정 규칙` }}</span>
          </li>
          <li>
            <strong>{{ t`복잡도` }}</strong>
            ·
            {{
              t`low: 최대 ${reviewed.rubric.complexity.low.maxLines}행 · ${reviewed.rubric.complexity.low.maxFiles}개 파일 · 업무 경계 ${reviewed.rubric.complexity.low.maxContexts}개, 상태·동시성·저장 구조 변경과 이름 변경·바이너리·생성물 없음 · medium: 최대 ${reviewed.rubric.complexity.medium.maxLines}행 · ${reviewed.rubric.complexity.medium.maxFiles}개 파일 · 업무 경계 ${reviewed.rubric.complexity.medium.maxContexts}개 (넘으면 high)`
            }}
            <span class="muted">{{ t`— 근거: 이 기준 개정 (도출 수치는 위 설명)` }}</span>
          </li>
          <li v-for="perspective in ['novelty', 'verification'] as const" :key="perspective">
            <strong>{{ say(FIXED_PERSPECTIVE_CONDITIONS[perspective].name) }}</strong> · low:
            {{ say(FIXED_PERSPECTIVE_CONDITIONS[perspective].low) }} · medium:
            {{ say(FIXED_PERSPECTIVE_CONDITIONS[perspective].medium) }}
            <span class="muted">{{ t`— 근거: 리뷰 등급 판정의 고정 규칙` }}</span>
          </li>
        </ul>
        <h3>{{ t`고정 상향 범주의 저장소 위치` }}</h3>
        <ul :aria-label="t`고정 상향 위치`">
          <li v-for="(paths, category) in reviewed.rubric.fixedPaths" :key="category">
            {{ say(category) }} · {{ paths.join(', ') || t`지정 위치 없음 (내장 위치만 적용)` }}
          </li>
        </ul>
        <h3>{{ t`바로 머지 범주` }}</h3>
        <p v-if="!reviewed.rubric.fastLanes.length" class="muted">
          {{ t`바로 머지 범주가 없어 low를 판정하지 않습니다.` }}
        </p>
        <div v-for="lane in reviewed.rubric.fastLanes" :key="lane.name" class="notice">
          <strong>{{ lane.name }}</strong>
          ·
          {{
            t`최대 ${lane.maxLines}행 · ${lane.maxFiles}개 파일 · 목적 ${lane.purpose} · 변경 유형 ${lane.changeType} · 허용 영향 ${lane.allowedEffects?.join(', ') || t`없음`} (상태·동시성·저장 구조 변경은 항상 제외)`
          }}
          <pre>{{
            t`허용: ${lane.allowedPaths.join('\n')} 제외: ${lane.excludedPaths.join('\n') || t`없음`}`
          }}</pre>
        </div>
      </template>
      <p v-else class="notice error">{{ t`이 개정에는 등급 기준이 없어 등급을 판정하지 않습니다.` }}</p>
      <button v-if="canWrite" :disabled="busy" @click="edit = true">{{ t`기준을 새 개정으로 수정` }}</button>
      <div v-if="reviewed.validation.length" class="validation-results">
        <h3>{{ t`별도 검증 결과` }}</h3>
        <p class="small muted">
          {{
            t`과대 등급 ${overRate} · 리뷰 작업 개정 ${
              reviewed.validatedReview
                ? `${reviewed.validatedReview.profileId}#${reviewed.validatedReview.profileRevision} · ${reviewed.validatedReview.model}`
                : t`없음`
            }`
          }}
        </p>
        <table>
          <thead>
            <tr>
              <th>{{ t`사례` }}</th>
              <th>{{ t`사람 등급` }}</th>
              <th>{{ t`판정 등급` }}</th>
              <th>{{ t`결과` }}</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="row in reviewed.validation" :key="row.exampleId">
              <td>#{{ remoteOf(row.exampleId) }}</td>
              <td>{{ row.expected }}</td>
              <td>{{ row.judged }}</td>
              <td>{{ say(outcomeLabel[row.outcome]) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <p v-if="reviewed.underTier" class="notice error" role="status">
        {{
          t`과소 등급이 기록된 개정은 사례를 바꿔 다시 검증해도 활성화하지 않습니다. 과소 등급 사례 ${numbers(reviewed.underCases ?? [])}는 이후 모든 개정의 검증에 포함됩니다. 기준을 새 개정으로 수정해 다시 검증하세요.`
        }}
      </p>
      <form v-else-if="canWrite && reviewed.status === 'draft'" @submit.prevent="validate">
        <p v-if="shown?.requiredCases.length" class="small muted" role="status">
          {{
            t`미확인이 남은 검증의 사례와 과소 등급이 기록된 사례는 검증에 모두 포함합니다: ${numbers(shown.requiredCases)}`
          }}
        </p>
        <fieldset>
          <legend>{{ t`도출과 분리된 검증 사례` }}</legend>
          <label v-for="example in validationExamples" :key="example.id" class="checkbox"
            ><input v-model="validation" type="checkbox" :value="example.id" />{{ example.tier }} · #{{
              example.remote.remoteId
            }}
            {{ example.remote.title
            }}<template v-if="example.counterexample">
              ·
              {{
                t`반례 후보 (${say(counterexampleKind[example.counterexample.kind])}, 판정 ${example.counterexample.judgment.tier})`
              }}</template
            ></label
          >
          <p v-if="!validationExamples.length" class="muted small">
            {{ t`등급을 별도 검증 용도로 마킹하세요.` }}
          </p>
        </fieldset>
        <button :disabled="busy || !validation.length">{{ t`별도 사례 검증` }}</button>
      </form>
      <form
        v-if="isAdmin && ['draft', 'paused'].includes(reviewed.status)"
        class="activation"
        @submit.prevent="activate"
      >
        <p class="small muted">
          {{
            t`판정 가능한 등급마다 사람이 확인한 검증 사례가 있고 과소 등급·미확인이 없어야 활성화됩니다. 활성 기준은 프로젝트에 하나이며 이전 기준은 일시정지됩니다.`
          }}
        </p>
        <ul v-if="activationProblems.length" class="notice error" :aria-label="t`활성화하지 못하는 이유`">
          <li v-for="problem in activationProblems" :key="problem">{{ say(problem) }}</li>
        </ul>
        <button class="primary" :disabled="busy || activationBlocked">{{ t`이 개정 활성화` }}</button>
      </form>
      <button
        v-if="isAdmin && reviewed.status === 'active'"
        :disabled="busy"
        @click="
          c.action(
            `policies/${reviewed.id}/pause`,
            { revision: reviewed.revision },
            t`등급 기준을 일시정지했습니다. 모든 PR이 high로 다시 판정됩니다.`
          )
        "
      >
        {{ t`기준 일시정지` }}
      </button>
      <button
        v-if="isAdmin && ['active', 'paused'].includes(reviewed.status)"
        :disabled="busy"
        @click="archive"
      >
        {{ t`기준 보관` }}
      </button>
    </template>
    <form v-else @submit.prevent="saveRevision">
      <label class="full"
        >{{ t`등급 기준 (JSON)` }}<textarea v-model="rubricText" rows="20" class="mono" required />
      </label>
      <p v-if="rubricError" class="notice error">{{ say(rubricError) }}</p>
      <div class="actions">
        <button class="primary" :disabled="busy">{{ t`새 개정 저장` }}</button
        ><button type="button" @click="edit = false">{{ t`편집 닫기` }}</button>
      </div>
    </form>
  </section>
</template>
