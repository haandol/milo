<script setup lang="ts">
import type { EvaluationPlan, Run } from '@milo/core'
import { label, probeOutcome, scenarioEvidence } from '../display'
import { say, t } from '../language'
const props = defineProps<{ run: Run }>()
const next = { rebuild: '다시 빌드', replan: '다시 계획', accept: '실행 근거 없이 받아들임' }
const followed = {
  pass: '통과',
  rebuild: '다시 빌드',
  replan: '다시 계획',
  accept: '실행 근거 없이 받아들임',
  stop: '멈춤',
}
const current = () => props.run.plans?.at(-1)
/**
 * The evaluation result that asked for a re-planned revision: the verification its round's attempt keeps,
 * which a later evaluation of the run does not replace.
 */
const askedBy = (plan: EvaluationPlan) =>
  plan.replanOf
    ? props.run.attempts.find((attempt) => attempt.round === plan.replanOf!.round)?.businessVerification
    : undefined
</script>
<template>
  <section :aria-label="t`계획과 평가`">
    <h3>{{ t`계획 → 빌드 → 평가` }}</h3>
    <p>
      <template v-if="run.status === 'running' || run.status === 'queued'">
        {{ t`현재 단계:` }} <strong>{{ label(run.phase ?? 'planning') }}</strong>
      </template>
      <template v-else
        >{{ t`상태:` }} <strong>{{ label(run.status) }}</strong></template
      >
      <template v-if="run.plans?.length">
        ·
        {{
          t`계획 개정 ${current()!.revision} · 계획 시도 ${run.planAttempts ?? run.plans.length}회`
        }}</template
      >
    </p>
    <p v-if="run.evaluation" class="small">
      {{
        t`최근 평가(${run.evaluation.round}회차 빌드, 계획 개정 ${run.evaluation.planRevision}): 평가자의 선택`
      }}
      <strong>{{ say(next[run.evaluation.verdict.next]) }}</strong> · {{ t`따른 단계` }}
      <strong>{{ say(followed[run.evaluation.followed]) }}</strong> ·
      {{ say(run.evaluation.verdict.feedback) }}
    </p>
    <p v-if="run.planRejection" class="notice small">
      {{ t`직전 계획을 채택하지 않은 이유: ${say(run.planRejection)}` }}
    </p>
    <template v-if="run.planReview">
      <p class="notice">{{ t`계획이 승인된 시나리오를 그대로 실행할 수 없다고 보고했습니다.` }}</p>
      <p v-for="problem in run.planReview.problems" :key="problem.scenarioId" class="small">
        {{ problem.scenarioId }} · {{ say(problem.reason) }}
      </p>
    </template>
    <details v-for="plan in [...(run.plans ?? [])].reverse()" :key="plan.revision">
      <summary>
        {{ t`계획 개정 ${plan.revision}`
        }}<template v-if="plan.replanOf"> · {{ t`${plan.replanOf.round}회차 평가 뒤 다시 계획` }}</template>
      </summary>
      <p v-if="plan.replanOf" class="small">{{ t`다시 계획한 이유: ${say(plan.replanOf.feedback)}` }}</p>
      <section
        v-if="plan.replanOf"
        :aria-label="t`계획 개정 ${plan.revision} · 다시 계획을 요구한 평가 결과`"
        class="record"
      >
        <h4>{{ t`이 개정을 요구한 평가 결과 · ${plan.replanOf.round}회차 빌드` }}</h4>
        <p v-if="!askedBy(plan)" class="muted small">{{ t`그 회차의 평가 기록이 없습니다.` }}</p>
        <template v-for="scenario in askedBy(plan)?.scenarios ?? []" :key="scenario.id">
          <p class="small">
            {{ t`${scenario.id} · ${label(scenario.status)} · 근거: ${scenarioEvidence(scenario)}` }}
            <template v-if="scenario.probe">
              ·
              {{
                t`평가 프로브: 변경 전 ${probeOutcome(scenario.probe.base)} · 변경 후 ${probeOutcome(scenario.probe.candidate)}`
              }}</template
            >
          </p>
          <pre v-if="scenario.probe?.candidate.output">{{ scenario.probe.candidate.output }}</pre>
        </template>
      </section>
      <p v-if="plan.notes" class="small">{{ plan.notes }}</p>
      <article v-for="scenario in plan.scenarios" :key="scenario.scenarioId" class="record">
        <h4>{{ scenario.scenarioId }}</h4>
        <p>{{ t`인터페이스: ${scenario.interface}` }}</p>
        <p>{{ t`테스트 방법: ${scenario.testMethod}` }}</p>
      </article>
    </details>
  </section>
</template>
