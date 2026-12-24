<script setup lang="ts">
import { computed, ref } from 'vue'
import type {
  Run,
  UiAssert,
  UiRefusal,
  UiSideRun,
  UiSkipReason,
  UiStep,
  UiStepRun,
  UiTarget,
  UiTest,
  UiTestReport,
  UiTestRun,
  UiValue,
} from '@milo/core'
import { failureMessage, useConsole } from '../console'
import { say, t } from '../language'

/**
 * The UI test report of a run's latest evaluation: review evidence the trusted runner produced by driving the
 * evaluator's declared steps on the base and the change. Every text in it (steps, page texts, logs) is untrusted
 * and shown as text; account values never reach it, only the account's name.
 */
const props = defineProps<{ projectId: string; run: Run }>()
const c = useConsole()
const summary = computed(() => props.run.uiTestReport!)
const report = ref<UiTestReport | null>(null)
const missing = ref(false)
const loading = ref(false)
/** The capture images loaded so far, by screen id; null when the server returned none. */
const images = ref<Record<string, string | null>>({})

const sides = [
  ['base', '변경 전'],
  ['candidate', '변경 후'],
] as const
const skipTexts: Record<UiSkipReason, string> = {
  no_tests: '화면 단계 없음',
  scenario_failed: '시나리오 실패',
  unproven: '실행 근거 없는 시나리오',
  not_run: '평가 미완료',
  time_exhausted: '시간 부족',
}
const statusTexts: Record<UiTestRun['status'] | UiStepRun['status'], string> = {
  passed: '통과',
  failed: '실패',
  not_run: '미실행',
  skipped: '건너뜀',
}
const hookTexts: Record<NonNullable<UiSideRun['preparation']>['status'], string> = {
  passed: '통과',
  failed: '실패',
  timed_out: '시간 초과',
}
const testReasons: Record<NonNullable<UiTestRun['reason']>, string> = {
  side_not_run: '이 쪽의 시험을 시작하지 못했습니다',
  time_exhausted: '시간이 부족해 끝내지 못했습니다',
  login_failed: '선언된 로그인이 실패했습니다',
}
const sideReasons: Record<NonNullable<UiSideRun['reason']>, string> = {
  preparation_failed: '작업 공간 준비 실패',
  not_ready: '앱이 포트에서 준비되지 않음',
  seed_failed: '시험 계정 준비 명령 실패',
  seed_timed_out: '시험 계정 준비 시간 초과',
  browser_failed: '브라우저 실행 실패',
  timed_out: '시간 초과',
  time_exhausted: '시간 부족',
}
const failureTexts: Record<NonNullable<UiStepRun['failure']>, string> = {
  not_found: '대상을 찾지 못함',
  ambiguous: '대상이 둘 이상',
  timeout: '시간 초과',
  mismatch: '기대와 다름',
  navigation: '페이지 이동 실패',
  unavailable: '브라우저 응답 없음',
}
const refusalTexts: Record<UiRefusal['reason'], string> = {
  unsafe_path: '안전하지 않은 경로',
  over_limit: '한도 초과',
  malformed: '형식 오류',
  unknown_scenario: '계획에 없는 시나리오',
  duplicate: '같은 시나리오의 중복 시험',
  unknown_account: '선언되지 않은 계정',
  no_login: '로그인 선언 없음',
  too_many_screenshots: '스크린샷 한도 초과',
  probe_file: '프로브 파일',
}
/** The declared login's steps, in the order the runner performs them. */
const loginSteps = ['로그인 화면 열기', '사용자 이름 입력', '암호 입력', '로그인 제출', '로그인 확인']

function target(value: UiTarget): string {
  if (value.by === 'role') return `${value.role} "${value.name}"`
  if (value.by === 'name') return t`이름 "${value.name}"`
  return `testId "${value.testId}"`
}
function filled(value: UiValue): string {
  return value.from === 'text' ? `"${value.text}"` : `account:${value.account}.${value.field}`
}
function asserted(value: UiAssert): string {
  if ('target' in value) return `${target(value.target)} ${value.kind === 'visible' ? t`보임` : t`숨김`}`
  if (value.kind === 'text') return t`글자 "${value.text}"`
  return t`경로 ${value.route}`
}
/** A declared step as text: its action and what it names, an account only by its name. */
function described(step: UiStep): string {
  switch (step.action) {
    case 'goto':
      return `goto ${step.route}`
    case 'click':
      return `click ${target(step.target)}`
    case 'fill':
      return `fill ${target(step.target)} ← ${filled(step.value)}`
    case 'press':
      return `press ${step.key}`
    case 'waitFor':
      return `waitFor ${target(step.target)} ${step.state === 'visible' ? t`보임` : t`숨김`}`
    case 'expect':
      return `expect ${asserted(step.assert)}`
    case 'screenshot':
      return `screenshot "${step.label}"`
  }
}
/** Each step result of one test on one side with what it ran: a login step or the evaluator's step it is. */
function steps(test: UiTest | undefined, run: UiTestRun) {
  let logins = 0,
    tests = 0
  return run.steps.map((step, index) => {
    const declared = step.phase === 'login' ? undefined : test?.steps[tests++]
    const action =
      step.phase === 'login' ? say(loginSteps[logins++] ?? t`로그인`) : declared ? described(declared) : ''
    return { number: index + 1, step, action }
  })
}
const tests = computed(() => new Map((report.value?.tests ?? []).map((test) => [test.scenarioId, test])))

async function load() {
  loading.value = true
  try {
    const answer = await c.uiTests(props.projectId, props.run.id)
    report.value = answer.report
    missing.value = !answer.report
  } catch (caught) {
    c.error.value = failureMessage(caught, t`UI 테스트 리포트를 불러오지 못했습니다.`)
  } finally {
    loading.value = false
  }
}
async function show(screenId: string) {
  try {
    const answer = await c.uiTestScreen(props.projectId, props.run.id, screenId)
    images.value = { ...images.value, [screenId]: answer.png }
  } catch (caught) {
    c.error.value = failureMessage(caught, t`스크린샷을 불러오지 못했습니다.`)
  }
}
</script>
<template>
  <h3>{{ t`UI 테스트 리포트` }}</h3>
  <p class="small muted">
    {{
      t`평가자가 계획으로 쓴 화면 단계를 변경 전·후 앱에서 실행한 결과입니다. 리뷰 근거이며 시나리오 판정·일반 PR 자격·리뷰 등급에 쓰이지 않습니다.`
    }}
  </p>
  <p>
    {{ t`라운드 ${summary.round} · 계획 개정 ${summary.planRevision} ·` }}
    <template v-if="summary.status === 'ran'">{{ t`시나리오 ${summary.scenarios.length}개 실행` }}</template>
    <template v-else>
      {{ t`실행하지 않음(${summary.skipReason ? say(skipTexts[summary.skipReason]) : t`사유 미확인`})` }}
    </template>
    <template v-if="summary.refused"> · {{ t`거절한 시험 파일 ${summary.refused}개` }}</template>
  </p>
  <button v-if="!report" :disabled="loading" @click="load">{{ t`리포트 보기` }}</button>
  <p v-if="missing" class="small muted" role="status">
    {{ t`이 실행의 최신 평가 리포트를 찾지 못했습니다.` }}
  </p>
  <template v-if="report">
    <template v-if="report.sides">
      <p v-for="[side, caption] in sides" :key="side" class="small">
        {{
          t`${say(caption)} 앱: ${
            report.sides[side].ran
              ? t`시작함`
              : t`시작하지 못함(${report.sides[side].reason ? say(sideReasons[report.sides[side].reason!]) : t`사유 미확인`})`
          }`
        }}
        <template v-if="report.sides[side].preparation">
          · {{ t`작업 공간 생성 후 훅 ${say(hookTexts[report.sides[side].preparation!.status])}` }}
        </template>
        <template v-if="report.sides[side].browser"> · {{ report.sides[side].browser }}</template>
      </p>
      <details v-for="[side, caption] in sides.filter(([key]) => report!.sides![key].log)" :key="side">
        <summary>{{ t`${say(caption)} 앱 준비 로그` }}</summary>
        <pre>{{ report.sides[side].log }}</pre>
      </details>
    </template>
    <ul v-if="report.refused.length" :aria-label="t`거절한 시험 파일`" class="small">
      <li v-for="refusal in report.refused" :key="refusal.file + refusal.reason">
        <code>{{ refusal.file }}</code>
        <template v-if="refusal.scenarioId"> ({{ refusal.scenarioId }})</template> ·
        {{ say(refusalTexts[refusal.reason]) }}
      </li>
    </ul>
    <p v-if="!report.results.length" class="small muted">{{ t`실행한 시험이 없습니다.` }}</p>
    <div v-for="result in report.results" :key="result.scenarioId" class="screen-pair ui-test-pair">
      <h4>
        <code>{{ result.scenarioId }}</code>
        <template v-if="tests.get(result.scenarioId)?.account">
          · {{ t`계정 ${tests.get(result.scenarioId)!.account}로 로그인` }}</template
        >
      </h4>
      <figure v-for="[side, caption] in sides" :key="side">
        <figcaption>
          {{ say(caption) }} · {{ say(statusTexts[result[side].status]) }}
          <template v-if="result[side].reason"> · {{ say(testReasons[result[side].reason!]) }}</template>
        </figcaption>
        <ol :aria-label="t`${result.scenarioId} ${say(caption)} 단계`" class="ui-steps">
          <li
            v-for="item in steps(tests.get(result.scenarioId), result[side])"
            :key="item.number"
            :data-status="item.step.status"
          >
            <span class="badge">{{ item.step.phase === 'login' ? t`로그인` : t`시험` }}</span>
            {{ item.action }} · {{ say(statusTexts[item.step.status]) }}
            <template v-if="item.step.failure"> · {{ say(failureTexts[item.step.failure]) }}</template>
            <p v-if="item.step.observed !== null" class="small">{{ t`관찰: ${item.step.observed}` }}</p>
            <template v-if="item.step.screen">
              <p v-if="item.step.screen.path" class="small muted">{{ t`경로 ${item.step.screen.path}` }}</p>
              <template v-if="item.step.screen.screenId">
                <img
                  v-if="images[item.step.screen.screenId]"
                  :src="'data:image/png;base64,' + images[item.step.screen.screenId]"
                  :alt="t`${result.scenarioId} ${say(caption)} 단계 ${item.number}`"
                />
                <p v-else-if="item.step.screen.screenId in images" class="small muted">
                  {{ t`스크린샷을 볼 수 없습니다.` }}
                </p>
                <button
                  v-else
                  type="button"
                  :aria-label="t`${result.scenarioId} ${say(caption)} 단계 ${item.number} 스크린샷 보기`"
                  @click="show(item.step.screen.screenId)"
                >
                  {{ t`스크린샷 보기` }}
                </button>
              </template>
              <p v-else class="small muted">
                {{ item.step.screen.status === 'omitted' ? t`스크린샷 한도로 싣지 않음` : t`스크린샷 실패` }}
              </p>
            </template>
          </li>
        </ol>
      </figure>
    </div>
  </template>
</template>
