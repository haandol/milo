<script setup lang="ts">
import BusinessModelDetails from './BusinessModelDetails.vue'
import FactorySettingsDetails from './FactorySettingsDetails.vue'
import FactoryVerificationDetails from './FactoryVerificationDetails.vue'
import WorkflowDetails from './WorkflowDetails.vue'
import VerificationStrengthDetails from './VerificationStrengthDetails.vue'
import { verificationStrength } from '@milo/core'
import { computed, ref } from 'vue'
import { useConsole } from '../console'
import { formatTime, label, minutes } from '../display'
import { useRepositoryForm, useEventForm, useProfileForm, useReconnectForm } from '../project-forms'
import { say, t } from '../language'
const c = useConsole(),
  { state, busy, isAdmin, newProject, settings, settingsPending } = c
const {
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
} = useRepositoryForm(c)
const { eventProvider, eventOrigin, scope, eventToken, username, filter, connectEvents } = useEventForm(c)
const {
  profileName,
  profileChecks,
  profileCi,
  profileMinutes,
  profileRounds,
  instructions,
  saveProfile,
  profileBasis,
  workflowText,
  prepareWorkflow,
} = useProfileForm(c)
const {
  replacementToken,
  replacementRoleArn,
  replacementExternalId,
  replacementBranch,
  reconnect,
  reconnectBasis,
} = useReconnectForm(c)
const selectedProfile = computed(() =>
  state.value?.profiles.find((profile) => profile.id === state.value?.project.profileId)
)
const memberId = ref(''),
  memberRole = ref<'admin' | 'contributor' | 'viewer'>('viewer'),
  memberExpert = ref(false)
const reviewerUser = ref(''),
  reviewerIdentity = ref(''),
  reviewerEmails = ref('')
/** Each profile's verification strength, by profile id. */
const strengths = computed(
  () =>
    new Map(
      (state.value?.profiles ?? []).map((profile) => [profile.id, verificationStrength(profile.checks)])
    )
)
const activeReviewers = computed(() =>
  (state.value?.reviewers ?? []).filter((reviewer) => reviewer.status === 'active')
)
const memberName = (userId: string) =>
  state.value?.members.find((member) => member.userId === userId)?.name ?? userId
/** The project's solo operation choice; absent reads as off. */
const solo = computed(() => state.value?.project.soloOperation)
const soloAcknowledged = ref(false)
/** Why solo operation cannot apply to any count while the project has another reviewer; null when none is seen. */
const soloBlocked = computed(() =>
  solo.value?.enabled && activeReviewers.value.length > 1
    ? t`활성 리뷰어가 ${activeReviewers.value.length}명이라 지금은 어느 PR에도 적용되지 않습니다.`
    : null
)
async function saveSolo(enabled: boolean) {
  const project = state.value?.project
  if (!project) return
  const saved = await c.action(
    'solo-operation',
    { enabled, revision: project.revision },
    enabled ? t`1인 운영을 켰습니다.` : t`1인 운영을 껐습니다.`
  )
  if (saved) soloAcknowledged.value = false
}
</script>
<template>
  <section v-if="newProject || !c.projects.value.length" class="panel">
    <div class="section-heading">
      <div>
        <h2>{{ t`기존 저장소 연결` }}</h2>
        <p class="muted">
          {{ t`저장소의 현재 접근 능력을 확인하고 개발 검사와 외부 CI를 구분해 설정합니다.` }}
        </p>
      </div>
      <button v-if="state" @click="newProject = false">{{ t`닫기` }}</button>
    </div>
    <form class="form-grid" @submit.prevent="createProject">
      <label>{{ t`프로젝트 이름` }}<input v-model="name" required :placeholder="t`예: 주문 서비스`" /></label>
      <label
        >{{ t`소스코드 공급자`
        }}<select v-model="provider">
          <option value="github">GitHub</option>
          <option value="codecommit">AWS CodeCommit</option>
        </select></label
      >
      <label
        >{{ provider === 'codecommit' ? t`CodeCommit 리전 엔드포인트` : t`공급자 API 주소`
        }}<input v-model="origin" type="url" required
      /></label>
      <label
        >{{ provider === 'codecommit' ? t`저장소 이름` : t`저장소`
        }}<input
          v-model="repository"
          required
          :placeholder="provider === 'codecommit' ? 'repository' : 'organization/repository'"
      /></label>
      <label>{{ t`기준 브랜치` }}<input v-model="branch" required /></label>
      <template v-if="provider === 'codecommit'">
        <label
          >{{ t`위임할 IAM 역할 ARN`
          }}<input
            v-model="roleArn"
            required
            autocomplete="off"
            placeholder="arn:aws:iam::123456789012:role/milo-source"
        /></label>
        <label
          >{{ t`외부 ID` }} <span class="muted small">{{ t`선택` }}</span
          ><input v-model="externalId" type="password" autocomplete="off"
        /></label>
        <p class="full small muted">
          {{
            t`장기 접근 키는 받지 않습니다. Milo API·Worker가 이 역할을 단기 위임받아 저장소에 접근합니다. CodeCommit은 PR 라벨이 없어 리뷰 등급을 PR 코멘트로 표시합니다. 필수 외부 CI에는 이 저장소를 빌드하는 CodeBuild 프로젝트 이름을 입력하세요.`
          }}
        </p>
      </template>
      <label v-else
        >{{ t`저장소 접근 토큰` }}<input v-model="token" type="password" autocomplete="off" required
      /></label>
      <label
        >{{ t`개발 검사 명령` }} <span class="muted small">{{ t`한 줄에 하나씩` }}</span
        ><textarea v-model="checks" rows="3" placeholder="npm test" />
      </label>
      <label
        >{{ provider === 'codecommit' ? t`필수 외부 CI (CodeBuild 프로젝트)` : t`필수 외부 CI 검사 이름` }}
        <span class="muted small">{{ t`한 줄에 하나씩` }}</span
        ><textarea v-model="ci" rows="3" :placeholder="provider === 'codecommit' ? 'orders-ci' : 'test'" />
      </label>
      <label class="checkbox full"
        ><input v-model="ontology" type="checkbox" />{{ t`온톨로지 사용 (기본 켜짐)` }}</label
      >
      <div class="form-footer full">
        <p class="small muted">
          {{ t`자동화는 수동 검토로 시작합니다. 입력한 검사 명령은 연결 단계에서 실행하지 않습니다.` }}
        </p>
        <button class="primary" :disabled="busy">{{ t`저장소 연결` }}</button>
      </div>
    </form>
  </section>
  <template v-if="state && !newProject">
    <div class="stats-grid">
      <article class="stat">
        <span>{{ t`활성 기준선` }}</span
        ><strong>{{
          state.project.baselineId
            ? label(state.baselines.find((item) => item.id === state?.project.baselineId)?.status)
            : t`준비 필요`
        }}</strong
        ><small>{{ t`${state.project.connection.branch} 브랜치` }}</small>
      </article>
      <article class="stat">
        <span>{{ t`온톨로지` }}</span
        ><strong>{{ state.project.ontologyEnabled ? t`켜짐` : t`사용 안 함` }}</strong
        ><small>{{ t`중요도 근거를 별도로 확인합니다` }}</small>
      </article>
      <article class="stat">
        <span>{{ t`기본 실행 한도` }}</span
        ><strong
          >{{ minutes(selectedProfile?.limits.activeMs ?? 1800000) }}<small>{{ ' ' + t`분` }}</small></strong
        ><small>{{ t`최대 ${selectedProfile?.limits.rounds ?? 3}회 수정·검사` }}</small>
      </article>
      <article class="stat">
        <span>{{ t`자동 머지 연결 능력` }}</span
        ><strong>{{ state.project.connection.capabilities.merge ? t`확인됨` : t`추가 확인` }}</strong
        ><small>{{ t`PR별 CI·승인은 별도 검사` }}</small>
      </article>
    </div>
    <section class="panel" :aria-label="t`소스 연결 능력`">
      <h2>{{ t`현재 소스 연결 능력` }}</h2>
      <dl class="facts">
        <div
          v-for="(capabilityName, key) in {
            read: '코드 읽기',
            publish: 'PR 작성',
            checks: 'CI 조회',
            review: '리뷰어 요청과 승인 확인',
            merge: '조건부 병합',
          }"
          :key="key"
        >
          <dt>{{ say(capabilityName) }}</dt>
          <dd>
            {{
              state.project.connection.capabilities[key] === true
                ? t`확인됨`
                : state.project.connection.capabilities[key] === false
                  ? t`사용 불가`
                  : t`미확인`
            }}
          </dd>
        </div>
      </dl>
      <p v-for="reason in state.project.connection.capabilities.reasons" :key="reason" class="notice">
        {{ say(reason) }}
      </p>
    </section>
    <section class="panel">
      <div class="section-heading">
        <div>
          <h2>{{ t`기준선 준비` }}</h2>
          <p class="muted">{{ t`전체 파일의 분석 범위와 기존 결정·하네스의 차이를 검토합니다.` }}</p>
          <p class="small" :aria-label="t`팩토리 정의 초안`">
            {{ t`팩토리 정의 초안:` }}
            <template v-if="state.factoryDraft">
              {{
                t`있음 (개정 ${state.factoryDraft.revision} · ${state.factoryDraft.digest.slice(0, 7)} · ${formatTime(state.factoryDraft.updatedAt)}). 기준 브랜치에 MILO.md가 없으면 다음 기준선 준비가 이 초안을 격리 환경에서 확인합니다.`
              }}
            </template>
            <template v-else>{{ t`없음` }}</template>
          </p>
        </div>
        <button
          v-if="isAdmin"
          class="primary"
          :disabled="busy || state.project.status !== 'active'"
          @click="c.action('runs', { kind: 'baseline' }, t`기준선 준비를 대기열에 등록했습니다.`)"
        >
          {{ t`기준선 준비 시작` }}
        </button>
      </div>
      <div v-if="!state.baselines.length" class="empty compact">
        <span class="empty-symbol">◇</span>
        <h3>{{ t`검토할 기준선이 아직 없습니다.` }}</h3>
        <p>{{ t`도구 준비가 끝나면 현재 코드 버전의 후보를 만들 수 있습니다.` }}</p>
      </div>
      <article v-for="baseline in [...state.baselines].reverse()" :key="baseline.id" class="record">
        <div class="record-title">
          <strong>{{ baseline.sourceSha.slice(0, 12) }}</strong
          ><span class="badge" :data-status="baseline.status">{{ label(baseline.status) }}</span
          ><span class="muted small">{{ formatTime(baseline.createdAt) }}</span>
        </div>
        <p>{{ say(baseline.summary) }}</p>
        <p v-if="baseline.renewal?.changedPaths" class="small muted">
          {{
            t`브랜치의 다른 커밋이 바꾼 파일 ${baseline.renewal.changedPaths.length}개를 포함해 이전 기준선 ${
              state.baselines
                .find((item) => item.id === baseline.renewal?.previousBaselineId)
                ?.sourceSha.slice(0, 12) ?? t`미확인`
            }을 이어 자동 갱신했습니다. 하네스·결정 문서·팩토리 정의는 바뀌지 않았습니다.`
          }}
        </p>
        <p v-else-if="baseline.renewal" class="small muted">
          {{
            t`병합된 Milo PR ${baseline.renewal.pullIds.length}개로 이전 기준선 ${
              state.baselines
                .find((item) => item.id === baseline.renewal?.previousBaselineId)
                ?.sourceSha.slice(0, 12) ?? t`미확인`
            }을 이어 자동 갱신했습니다.`
          }}
        </p>
        <p class="small">
          {{
            t`전체 ${baseline.coverage.length}개 · 분석 ${baseline.coverage.filter((file) => file.status === 'analyzed').length} · 제외 ${baseline.coverage.filter((file) => file.status === 'excluded').length} · 미확인 ${baseline.coverage.filter((file) => file.status === 'unknown').length}`
          }}
        </p>
        <FactoryVerificationDetails
          v-if="baseline.factoryVerification"
          :verification="baseline.factoryVerification"
        />
        <details>
          <summary>{{ t`파일 범위와 변경 후보` }}</summary>
          <div class="scroll-region" tabindex="0" :aria-label="t`기준선 파일 범위`">
            <table>
              <thead>
                <tr>
                  <th>{{ t`파일` }}</th>
                  <th>{{ t`상태` }}</th>
                  <th>{{ t`근거` }}</th>
                </tr>
              </thead>
              <tbody>
                <tr v-for="file in baseline.coverage" :key="file.path">
                  <td>{{ file.path }}</td>
                  <td>{{ file.status }}</td>
                  <td>{{ say(file.reason) }}</td>
                </tr>
              </tbody>
            </table>
            <div v-for="change in baseline.changes" :key="change.path">
              <h4 class="record-title">
                <span>{{ change.path }}</span>
                <span v-if="change.artifact" class="badge" :data-status="change.artifact">
                  {{ label(change.artifact) }}
                </span>
              </h4>
              <pre>{{ change.content ?? t`삭제 후보` }}</pre>
            </div>
          </div>
        </details>
        <p v-for="conflict in baseline.conflicts" :key="conflict" class="error">{{ say(conflict) }}</p>
        <div v-if="isAdmin" class="actions">
          <button
            v-if="baseline.status === 'candidate' && baseline.changes.length"
            :disabled="busy"
            @click="
              c.action(
                `baselines/${baseline.id}/publish`,
                { revision: baseline.revision },
                t`검토한 초기화 후보를 PR로 전달했습니다.`
              )
            "
          >
            {{ t`검토한 후보 PR로 전달` }}</button
          ><button
            v-if="['candidate', 'awaiting_merge'].includes(baseline.status)"
            class="primary"
            :disabled="busy"
            @click="
              c.action(
                `baselines/${baseline.id}/adopt`,
                { revision: baseline.revision },
                t`검토한 실제 버전의 기준선을 채택했습니다.`
              )
            "
          >
            {{ t`이 개정 채택` }}
          </button>
        </div>
      </article>
    </section>
    <section class="panel">
      <div class="section-heading">
        <div>
          <h2>{{ t`온톨로지와 실행 설정` }}</h2>
          <p class="muted">{{ t`근거가 없는 중요도는 확인 불가로 유지합니다.` }}</p>
        </div>
        <div v-if="c.ownsBusinessModel.value" class="actions">
          <button
            v-if="isAdmin"
            :disabled="busy"
            @click="
              c.action(
                `/projects/${state.project.id}`,
                { revision: state.project.revision, ontologyEnabled: !state.project.ontologyEnabled },
                t`온톨로지 설정을 변경했습니다.`,
                'PATCH'
              )
            "
          >
            {{ state.project.ontologyEnabled ? t`온톨로지 끄기` : t`온톨로지 켜기` }}</button
          ><button
            v-if="c.ownsBusinessModel.value"
            :disabled="busy || !state.project.ontologyEnabled || !state.project.baselineId"
            @click="c.action('runs', { kind: 'ontology' }, t`온톨로지 후보 생성을 등록했습니다.`)"
          >
            {{ t`온톨로지 후보 생성` }}
          </button>
        </div>
      </div>
      <article v-for="model in state.ontologies" :id="`ontology-${model.id}`" :key="model.id" class="record">
        <div class="record-title">
          <strong>{{ t`개념 ${model.concepts.length}개 · 관계 ${model.relations.length}개` }}</strong
          ><span class="badge">{{ label(model.status) }}</span>
        </div>
        <BusinessModelDetails :model="model" />
        <details>
          <summary>{{ t`개념·중요도·근거` }}</summary>
          <div v-for="concept in model.concepts" :key="concept.id">
            <h4>{{ t`${concept.name} · 중요도 ${label(concept.importance)}` }}</h4>
            <p>{{ concept.meaning }}</p>
            <p class="small muted">
              {{
                t`출처 판정: ${
                  (
                    {
                      stated: t`자료에 명시`,
                      inferred: t`추론한 후보`,
                      conflicting: t`자료 간 충돌`,
                      unconfirmed: t`미확인`,
                    } as const
                  )[concept.sourceVerdict]
                }`
              }}
            </p>
            <p v-for="evidence in concept.evidence" :key="evidence.path" class="small muted">
              {{ evidence.path }} — {{ evidence.quote }}
            </p>
          </div>
          <h4 v-if="model.relations.length">{{ t`개념 사이의 관계` }}</h4>
          <ul>
            <li v-for="relation in model.relations" :key="relation.from + relation.kind + relation.to">
              {{ model.concepts.find((item) => item.id === relation.from)?.name ?? relation.from }} →
              {{ model.concepts.find((item) => item.id === relation.to)?.name ?? relation.to }}:
              {{ relation.meaning }}
            </li>
          </ul>
        </details>
        <details>
          <summary>{{ t`검증한 원본 모델` }}</summary>
          <pre>{{ model.turtle }}</pre>
        </details>
        <p v-for="item in model.uncertainties" :key="item" class="error">{{ say(item) }}</p>
        <button
          v-if="c.ownsBusinessModel.value && model.status === 'candidate'"
          :disabled="busy"
          @click="
            c.action(
              `ontologies/${model.id}/adopt`,
              { revision: model.revision },
              t`검토한 온톨로지를 채택했습니다.`
            )
          "
        >
          {{ t`이 온톨로지 채택` }}
        </button>
      </article>
      <template v-if="settings?.tools">
        <div class="tool-grid">
          <span
            >Codex <strong>{{ settings.tools.codex ? t`준비됨` : t`준비 필요` }}</strong></span
          ><span
            >{{ t`ADR 도구` }}
            <strong>{{ settings.tools.adrWriter ? t`준비됨` : t`준비 필요` }}</strong></span
          ><span
            >{{ t`온톨로지 도구` }}
            <strong>{{ settings.tools.ontologyWriter ? t`준비됨` : t`준비 필요` }}</strong></span
          ><span
            >{{ t`모델 인증` }}
            <strong>{{ settings.tools.modelConfigured ? t`설정됨` : t`설정 필요` }}</strong></span
          >
        </div>
        <p v-if="settings.toolsCheckedAt !== null" class="muted">
          {{ t`도구 상태 확인 시각` }}
          <time :datetime="new Date(settings.toolsCheckedAt).toISOString()">{{
            formatTime(settings.toolsCheckedAt)
          }}</time>
        </p>
      </template>
      <p v-else-if="settings" class="tool-grid" role="status">
        {{ t`도구 상태를 아직 확인하지 않았습니다. 첫 실행을 시작할 때 확인합니다.` }}
      </p>
      <p v-else-if="settingsPending" class="tool-grid" role="status">
        {{ t`도구 상태를 불러오고 있습니다.` }}
      </p>
      <div v-if="isAdmin" class="actions">
        <button
          :disabled="busy"
          @click="
            c.action(
              `/projects/${state.project.id}`,
              {
                revision: state.project.revision,
                status: state.project.status === 'active' ? 'paused' : 'active',
              },
              t`프로젝트 실행 상태를 변경했습니다.`,
              'PATCH'
            )
          "
        >
          {{ state.project.status === 'active' ? t`프로젝트 일시정지` : t`프로젝트 재개` }}
        </button>
      </div>
    </section>
    <section class="panel">
      <h2>{{ t`티켓·알림 연결` }}</h2>
      <p class="muted">{{ t`인증된 이벤트를 요청함에 전달하고 중복과 정상 복귀를 구분합니다.` }}</p>
      <article v-for="connection in state.eventConnections" :key="connection.id" class="record">
        <div class="record-title">
          <strong>{{ connection.provider }} · {{ connection.scope }}</strong
          ><span class="badge">{{
            connection.lastError ? t`조회 확인 필요` : connection.lastPolledAt ? t`조회됨` : t`첫 조회 대기`
          }}</span
          ><button
            v-if="isAdmin"
            :disabled="busy"
            @click="c.action(`event-connections/${connection.id}/poll`, {}, t`이벤트 조회를 완료했습니다.`)"
          >
            {{ t`지금 조회` }}
          </button>
        </div>
        <p v-if="connection.lastError" class="error">{{ label(connection.lastError) }}</p>
        <p v-if="connection.provider !== 'cloudwatch'" class="small">
          {{ t`티켓 상태 반영:` }}
          <strong>{{ connection.writeBack === false ? t`끔` : t`켬` }}</strong>
          ·
          {{
            connection.writeAccess?.state === 'confirmed'
              ? t`쓰기 권한 확인됨`
              : connection.writeAccess?.state === 'denied'
                ? t`쓰기 권한 없음`
                : t`쓰기 권한 미확인`
          }}<template v-if="connection.writeAccess?.reason">
            ({{ say(connection.writeAccess.reason) }})</template
          >
          <button
            v-if="isAdmin"
            class="text-button"
            :disabled="busy"
            @click="
              c.action(
                `event-connections/${connection.id}/write-back`,
                { enabled: connection.writeBack === false, revision: connection.revision },
                connection.writeBack === false ? t`티켓 상태 반영을 켰습니다.` : t`티켓 상태 반영을 껐습니다.`
              )
            "
          >
            {{ connection.writeBack === false ? t`켜기` : t`끄기` }}
          </button>
        </p>
        <p v-if="connection.writeError" class="error">
          {{
            t`최근 티켓 반영 실패: ${label(connection.writeError.code)} · ${formatTime(connection.writeError.at)}`
          }}
        </p>
      </article>
      <details v-if="isAdmin">
        <summary>{{ t`이벤트 연결 추가` }}</summary>
        <form class="form-grid" @submit.prevent="connectEvents">
          <label
            >{{ t`이벤트 공급자`
            }}<select v-model="eventProvider">
              <option value="github">GitHub Issue</option>
              <option value="jira">Jira</option>
              <option value="linear">Linear</option>
              <option value="cloudwatch">CloudWatch Alarm</option>
            </select></label
          ><label>{{ t`이벤트 API 주소` }}<input v-model="eventOrigin" type="url" required /></label
          ><label>{{ t`프로젝트·저장소·알람 범위` }}<input v-model="scope" required /></label
          ><label
            >{{ t`이벤트 접근 토큰`
            }}<input v-model="eventToken" type="password" autocomplete="off" required /></label
          ><label>{{ t`사용자 이름 (Jira 기본 인증)` }}<input v-model="username" /></label
          ><label>{{ t`제목·본문에 포함할 문자열` }}<input v-model="filter" /></label>
          <div class="full form-footer">
            <span class="small muted">{{
              t`등록한 공급자 주소는 운영 환경의 허용 목록에 있어야 합니다.`
            }}</span
            ><button class="primary" :disabled="busy">{{ t`이벤트 연결 저장` }}</button>
          </div>
        </form>
      </details>
    </section>
    <section v-if="isAdmin" class="panel">
      <h2>{{ t`프로젝트 프로파일` }}</h2>
      <p class="muted">{{ t`설정 변경은 새 개정으로 만들고 검토한 버전을 새 작업에 적용합니다.` }}</p>
      <div
        v-for="definition in state.factoryDefinitions.filter((item) => item.goal === 'product')"
        :key="definition.id"
        class="record"
      >
        <span>
          <strong
            >{{ t`저장소 팩토리 정의` }} <code>{{ definition.path }}</code></strong
          >
          ·
          {{
            definition.status === 'absent'
              ? t`기준 브랜치에 정의 파일이 없습니다.`
              : definition.status === 'invalid'
                ? t`정의를 검증하지 못해 후보를 만들지 않았습니다.`
                : definition.status === 'proposed'
                  ? t`새 프로파일 후보를 만들었습니다. 검토 후 적용하세요. 운영 설정은 곧바로 반영했습니다.`
                  : definition.status === 'applied'
                    ? t`운영 설정만 바뀌어 후보 없이 곧바로 반영했습니다.`
                    : definition.status === 'held'
                      ? t`개선 묶음이 바꾼 정의라 프로파일 후보를 만들지 않았습니다. 운영 설정은 곧바로 반영했습니다.`
                      : t`이 내용의 후보가 이미 있습니다.`
          }}
          <span class="small muted">
            · {{ t`커밋 ${definition.commit.slice(0, 7)}`
            }}<template v-if="definition.digest">
              · {{ t`내용 ${definition.digest.slice(0, 12)}` }}</template
            ></span
          >
          <ul v-if="definition.problems.length" class="small">
            <li v-for="problem in definition.problems" :key="problem">{{ say(problem) }}</li>
          </ul>
          <p v-if="definition.operations" class="small muted">
            {{
              t`운영 설정: 폴링 ${(definition.operations.pollIntervalMs ?? 60000) / 1000}초 · 동시 실행 ${definition.operations.maxConcurrent ?? t`설치 기본값`} · 정체 ${
                definition.operations.stallMs === 0
                  ? t`판정 끔`
                  : t`${Math.round((definition.operations.stallMs ?? 300000) / 60000)}분`
              }`
            }}
          </p>
          <p v-if="definition.ignored?.length" class="small muted">
            {{ t`Milo가 받지 않아 무시한 키:` }} <code>{{ definition.ignored.join(', ') }}</code>
          </p>
          <p v-if="definition.adjusted?.length" class="small muted">
            {{ t`범위 끝값으로 맞춘 값:` }}
            <code>{{ definition.adjusted.map((item) => `${item.key}=${item.value}`).join(', ') }}</code>
          </p>
        </span>
      </div>
      <article v-for="profile in state.profiles" :key="profile.id" class="record">
        <div class="record-title">
          <strong>{{ say(profile.name) }}</strong
          ><span class="badge">{{
            profile.id === state.project.profileId ? t`현재 사용` : t`적용 가능 후보`
          }}</span
          ><span class="small muted">{{
            t`${minutes(profile.limits.activeMs)}분 · ${profile.limits.rounds}회`
          }}</span
          ><span v-if="profile.source" class="badge" data-status="queued"
            >{{ profile.source.path }} · {{ profile.source.commit.slice(0, 7) }}</span
          ><button
            v-if="profile.id !== state.project.profileId"
            :disabled="busy"
            @click="
              c.action(
                `profiles/${profile.id}/activate`,
                { revision: state.project.revision },
                t`새 작업에 적용할 프로파일을 선택했습니다.`
              )
            "
          >
            {{ t`이 버전 적용` }}
          </button>
        </div>
        <details>
          <summary>{{ t`검사와 지침` }}</summary>
          <pre>{{
            profile.checks.map((check) => check.command.join(' ')).join('\n') || t`등록된 개발 검사 없음`
          }}</pre>
          <p>{{ t`외부 CI: ${profile.requiredCi.join(', ') || t`미설정`}` }}</p>
          <pre>{{ profile.harnessInstructions }}</pre>
        </details>
        <VerificationStrengthDetails :strength="strengths.get(profile.id)!" :checks="profile.checks" />
        <FactorySettingsDetails :profile="profile" :active="selectedProfile" />
        <WorkflowDetails :profile="profile" />
      </article>
      <details>
        <summary>{{ t`프로파일 새 개정` }}</summary>
        <form
          class="form-grid"
          @input="profileBasis.capture()"
          @change="profileBasis.capture()"
          @submit.prevent="saveProfile"
        >
          <div v-if="profileBasis.stale.value" class="full notice" role="status">
            {{ t`프로젝트 설정에 새 개정이 있습니다. 편집 중인 값과 검토한 개정은 유지됩니다.` }}
            <button type="button" @click="profileBasis.reviewCurrent()">
              {{ t`현재 프로젝트 개정 확인` }}
            </button>
          </div>
          <label>{{ t`프로파일 이름` }}<input v-model="profileName" required /></label
          ><label
            >{{ t`활성 실행 한도 (분)`
            }}<input v-model.number="profileMinutes" type="number" min="1" required /></label
          ><label
            >{{ t`수정·검사 최대 횟수`
            }}<input v-model.number="profileRounds" type="number" min="1" required /></label
          ><label>{{ t`개발 검사 명령` }}<textarea v-model="profileChecks" rows="3" /></label
          ><label>{{ t`필수 외부 CI 검사 이름` }}<textarea v-model="profileCi" rows="3" /></label
          ><label>{{ t`추가 실행 지침` }}<textarea v-model="instructions" rows="3" /></label>
          <p class="full small muted">
            {{
              t`새 개정은 현재 프로파일의 저장소 정의 설정(티켓 선정·쓰기 반영·훅·에이전트 한도)을 그대로 잇습니다. 여기에 쓴 지침은 평문으로 다루며, 현재 지침을 바꾸지 않고 그대로 두면 템플릿 여부도 이어집니다.`
            }}
          </p>
          <details class="full">
            <summary>{{ t`워크플로우 고급 편집` }}</summary>
            <p class="small muted">
              {{
                t`비워 두면 현재 입력한 단계와 등록 검사로 기본 워크플로우 후보를 만듭니다. 책임·인계·근거 참조를 바꾸려면 아래 정의를 편집하세요. 승인·검사·중단 조건을 생략한 후보는 저장되지 않습니다.`
              }}
            </p>
            <button type="button" @click="prepareWorkflow">
              {{ t`입력한 검사의 기본 워크플로우 만들기` }}
            </button>
            <label
              >{{ t`워크플로우 정의` }}<textarea v-model="workflowText" rows="12" spellcheck="false" />
            </label>
          </details>
          <div class="full form-footer">
            <span class="small muted">{{ t`하네스 의미가 바뀌면 기준선을 다시 검토해야 합니다.` }}</span
            ><button class="primary" :disabled="busy">{{ t`프로파일 후보 저장` }}</button>
          </div>
        </form>
      </details>
    </section>
    <section v-if="state && isAdmin && !newProject" class="panel">
      <h2>{{ t`접근 권한과 연결 관리` }}</h2>
      <div class="scroll-region">
        <table>
          <thead>
            <tr>
              <th>{{ t`사용자` }}</th>
              <th>{{ t`역할` }}</th>
              <th>{{ t`변경` }}</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="member in state.members" :key="member.id">
              <td>{{ member.name }}</td>
              <td>{{ label(member.role) }}{{ member.domainExpert ? t` · 업무 전문가` : '' }}</td>
              <td>
                <button
                  v-if="member.userId !== c.user.value?.id"
                  :disabled="busy"
                  @click="
                    c.action(
                      `members/${member.userId}`,
                      { role: null },
                      t`프로젝트 권한을 철회했습니다.`,
                      'PUT'
                    )
                  "
                >
                  {{ t`권한 철회` }}
                </button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <h3>{{ t`프로젝트 리뷰어` }}</h3>
      <p class="muted small">
        {{
          t`역할과 무관하게 구성원의 공급자 계정을 연결합니다. 연결한 계정의 승인만 리뷰 등급의 필요 승인 수에 포함되며, Milo 안의 권한은 바뀌지 않습니다.`
        }}
      </p>
      <div class="scroll-region" role="region" :aria-label="t`프로젝트 리뷰어 목록`">
        <table>
          <thead>
            <tr>
              <th>{{ t`구성원` }}</th>
              <th>{{ t`공급자 계정` }}</th>
              <th>{{ t`커밋 작성자 이메일` }}</th>
              <th>{{ t`변경` }}</th>
            </tr>
          </thead>
          <tbody>
            <tr v-if="!activeReviewers.length">
              <td colspan="4">{{ t`등록한 리뷰어가 없습니다.` }}</td>
            </tr>
            <tr v-for="reviewer in activeReviewers" :key="reviewer.id">
              <td>{{ memberName(reviewer.userId) }}</td>
              <td>{{ reviewer.displayName }}</td>
              <td>{{ reviewer.commitEmails?.join(', ') || t`없음` }}</td>
              <td>
                <button
                  :disabled="busy"
                  @click="
                    c.action(
                      `reviewers/${reviewer.userId}`,
                      { identity: null },
                      t`리뷰어 연결을 해제했습니다.`,
                      'PUT'
                    )
                  "
                >
                  {{ t`연결 해제` }}
                </button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <details>
        <summary>{{ t`리뷰어 등록` }}</summary>
        <form
          class="form-grid"
          @submit.prevent="
            c.action(
              `reviewers/${reviewerUser}`,
              {
                identity: reviewerIdentity,
                commitEmails: reviewerEmails
                  .split('\n')
                  .map((email) => email.trim())
                  .filter(Boolean),
              },
              t`리뷰어를 등록했습니다.`,
              'PUT'
            )
          "
        >
          <label
            >{{ t`구성원`
            }}<select v-model="reviewerUser" required>
              <option v-for="member in state.members" :key="member.userId" :value="member.userId">
                {{ member.name }} ({{ label(member.role) }})
              </option>
            </select></label
          ><label
            >{{
              state.project.connection.provider === 'codecommit'
                ? t`IAM 사용자 또는 Identity Center 세션 ARN`
                : t`GitHub 로그인`
            }}<input v-model="reviewerIdentity" required autocomplete="off"
          /></label>
          <label class="full"
            >{{ t`커밋 작성자 이메일` }} <span class="muted small">{{ t`선택, 한 줄에 하나씩` }}</span
            ><textarea v-model="reviewerEmails" rows="2" />
          </label>
          <p class="full small muted">
            {{
              t`공급자에서 한 사람이 저장소에 접근할 수 있는 계정인지 확인한 뒤 등록합니다. 공유 계정과 역할 자체는 등록할 수 없습니다.`
            }}
            <template v-if="state.project.connection.provider === 'codecommit'">
              {{
                t`CodeCommit은 저장소와 같은 AWS 계정의 IAM 사용자와 IAM Identity Center 세션만 등록합니다.`
              }}
            </template>
          </p>
          <div class="full actions">
            <button :disabled="busy">{{ t`리뷰어 등록` }}</button>
          </div>
        </form>
      </details>
      <h3>{{ t`1인 운영` }}</h3>
      <div class="facts" role="region" :aria-label="t`1인 운영 설정`">
        <div>
          <dt>{{ t`설정` }}</dt>
          <dd>{{ solo?.enabled ? t`켜짐` : t`꺼짐` }}</dd>
        </div>
        <div v-if="solo">
          <dt>{{ t`마지막 변경` }}</dt>
          <dd>{{ memberName(solo.changedBy) }} · {{ formatTime(solo.changedAt) }}</dd>
        </div>
      </div>
      <p class="muted small">
        {{
          t`켜면 요청자가 이 프로젝트의 유일한 관리자이자 유일한 활성 리뷰어인 동안, 요청자가 연결한 공급자 계정으로 현재 PR head에 남긴 승인을 1건까지 자격 승인으로 셉니다. medium PR은 그 승인으로 병합될 수 있고, 필요 승인이 2명 이상인 high PR은 계속 기다립니다. 요청자가 그 head에 커밋을 더했거나, 다른 리뷰어나 관리자가 생기면 세지 않으며, PR마다 적용 여부와 이유는 03 실행과 PR에 보입니다.`
        }}
      </p>
      <p v-if="soloBlocked" class="notice" role="status">{{ say(soloBlocked) }}</p>
      <form class="form-grid" @submit.prevent="saveSolo(!solo?.enabled)">
        <p class="full small">
          {{
            t`${state.project.name} 프로젝트 개정 ${state.project.revision}에서 1인 운영을 ${solo?.enabled ? t`끕니다. 요청자 자신의 승인은 다시 세지 않습니다.` : t`켭니다.`}`
          }}
        </p>
        <label v-if="!solo?.enabled" class="full"
          ><input v-model="soloAcknowledged" type="checkbox" required />{{
            t`자기 승인은 자기 검토일 뿐이며, 병합이 곧 배포인 저장소에서는 medium 병합마다 내 승인만이 사람 검토라는 것을 확인했습니다.`
          }}</label
        >
        <div class="full actions">
          <button :disabled="busy || (!solo?.enabled && !soloAcknowledged)">
            {{ solo?.enabled ? t`1인 운영 끄기` : t`1인 운영 켜기` }}
          </button>
        </div>
      </form>
      <details>
        <summary>{{ t`사용자 역할 설정` }}</summary>
        <form
          class="form-grid"
          @submit.prevent="
            c.action(
              `members/${memberId}`,
              { role: memberRole, domainExpert: memberRole !== 'viewer' && memberExpert },
              t`프로젝트 역할을 저장했습니다.`,
              'PUT'
            )
          "
        >
          <label>{{ t`운영자가 발급한 사용자 ID` }}<input v-model="memberId" required /></label
          ><label
            >{{ t`프로젝트 역할`
            }}<select v-model="memberRole">
              <option value="viewer">{{ t`조회자` }}</option>
              <option value="contributor">{{ t`작업 담당자` }}</option>
              <option value="admin">{{ t`관리자` }}</option>
            </select></label
          ><label
            ><input v-model="memberExpert" type="checkbox" :disabled="memberRole === 'viewer'" />{{
              t`업무 전문가 (업무 모델의 의미 확인·채택)`
            }}</label
          >
          <div class="full actions">
            <button :disabled="busy">{{ t`역할 저장` }}</button>
          </div>
        </form>
      </details>
      <details>
        <summary>{{ t`연결 갱신 또는 해제` }}</summary>
        <form
          class="form-grid"
          @input="reconnectBasis.capture()"
          @change="reconnectBasis.capture()"
          @submit.prevent="reconnect"
        >
          <div v-if="reconnectBasis.stale.value" class="full notice" role="status">
            {{ t`프로젝트 설정에 새 개정이 있습니다. 편집 중인 연결 값과 검토한 개정은 유지됩니다.` }}
            <button type="button" @click="reconnectBasis.reviewCurrent()">
              {{ t`현재 연결 개정 확인` }}
            </button>
          </div>
          <label>{{ t`새 기준 브랜치` }}<input v-model="replacementBranch" required /></label>
          <template v-if="state.project.connection.provider === 'codecommit'">
            <label
              >{{ t`교체할 IAM 역할 ARN (선택)` }}<input v-model="replacementRoleArn" autocomplete="off"
            /></label>
            <label
              >{{ t`교체할 외부 ID (선택)`
              }}<input v-model="replacementExternalId" type="password" autocomplete="off"
            /></label>
          </template>
          <label v-else
            >{{ t`교체할 접근 토큰 (선택)`
            }}<input v-model="replacementToken" type="password" autocomplete="off"
          /></label>
          <div class="full actions">
            <button :disabled="busy">{{ t`능력 확인 후 연결 갱신` }}</button
            ><button
              type="button"
              :disabled="busy"
              @click="
                c.action(
                  `/projects/${state.project.id}`,
                  { revision: state.project.revision, status: 'disconnected' },
                  t`연결을 해제하고 신규 외부 동작을 차단했습니다.`,
                  'PATCH'
                )
              "
            >
              {{ t`연결 해제` }}
            </button>
          </div>
        </form>
      </details>
    </section>
  </template>
</template>
