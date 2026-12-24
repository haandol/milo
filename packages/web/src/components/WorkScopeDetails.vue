<script setup lang="ts">
import { computed } from 'vue'
import { SCENARIO_VERIFICATION_LABELS, type Analysis, type Evidence } from '@milo/core'
import { say, t } from '../language'
const props = defineProps<{ analysis: Analysis; pending?: boolean }>()
const verdict: Record<string, string> = {
  conflicting: '코드·승인 문서 충돌',
  unconfirmed: '의미 미확인',
}
interface MeaningCheck {
  key: string
  title: string
  text: string
  sourceVerdict: string
  evidence: Evidence[]
}
/** Scope elements whose meaning the fixed source did not settle; a conflict waits for a decision. */
const meaningChecks = computed<MeaningCheck[]>(() => {
  const scope = props.analysis.workScope
  if (!scope) return []
  const named = (
    area: string,
    items: { id: string; name: string; meaning: string; sourceVerdict: string; evidence: Evidence[] }[]
  ) =>
    items.map((item) => ({
      key: `${area}:${item.id}`,
      title: `${area} · ${item.name} (${item.id})`,
      text: item.meaning,
      sourceVerdict: item.sourceVerdict,
      evidence: item.evidence,
    }))
  const owned = (
    area: string,
    items: { id: string; responsibility: string; sourceVerdict: string; evidence: Evidence[] }[]
  ) =>
    items.map((item) => ({
      key: `${area}:${item.id}`,
      title: `${area} · ${item.id}`,
      text: item.responsibility,
      sourceVerdict: item.sourceVerdict,
      evidence: item.evidence,
    }))
  return [
    ...named(t`업무 경계`, scope.contexts),
    ...named(t`용어`, scope.concepts),
    ...named(t`규칙`, scope.rules),
    ...named(t`단계`, scope.steps),
    ...named(t`인계`, scope.handoffs),
    ...owned(t`작업`, scope.workUnits),
    ...owned(t`공통 범위`, scope.sharedScope),
  ].filter((item) => ['conflicting', 'unconfirmed'].includes(item.sourceVerdict))
})
</script>
<template>
  <div v-if="analysis.workScope">
    <h4>{{ t`업무 경계별 작업 범위` }}</h4>
    <p class="small muted">
      {{
        t`${
          pending
            ? t`검토 중인 후보`
            : analysis.workScope.basis === 'ontology'
              ? t`채택한 업무 모델`
              : t`고정 ADR·코드·문서`
        }에서 확인한 책임과 허용 범위입니다.`
      }}
    </p>
    <details v-if="meaningChecks.length" open>
      <summary>{{ t`코드와 승인 문서의 의미 확인` }}</summary>
      <p class="small">
        {{ t`충돌한 업무 의미는 어느 의미를 따를지 결정으로 확인하기 전까지 코드 작업에 쓰지 않습니다.` }}
      </p>
      <article v-for="item in meaningChecks" :key="item.key" class="record">
        <h4>{{ say(verdict[item.sourceVerdict]) }} · {{ item.title }}</h4>
        <p>{{ item.text }}</p>
        <p v-for="e in item.evidence" :key="e.path + e.quote" class="small">{{ e.path }} · {{ e.quote }}</p>
      </article>
    </details>
    <article v-for="unit in analysis.workScope.workUnits" :key="unit.id" class="record">
      <h4>
        {{
          analysis.workScope.contexts.find((context) => context.id === unit.contextId)?.name ?? unit.contextId
        }}
        · {{ unit.id }}
      </h4>
      <p>{{ unit.responsibility }}</p>
      <p class="small">
        {{ t`허용 경로: ${unit.allowedPaths.join(', ')}` }}<br />{{ t`규칙: ${unit.ruleIds.join(', ')}`
        }}<br />{{ t`인계: ${unit.handoffIds.join(', ') || t`없음`}` }}
      </p>
      <p v-for="condition in unit.preconditions" :key="condition.stepId + condition.condition" class="small">
        {{ t`선행 조건: ${condition.stepId} · ${condition.condition}` }}
      </p>
      <details>
        <summary>{{ t`실현 계약과 영향 근거` }}</summary>
        <p v-for="e in unit.realizations" :key="e.path + e.quote" class="small">
          {{ e.path }} · {{ e.quote }}
        </p>
        <p v-for="e in unit.evidence" :key="e.path + e.quote" class="small">{{ e.path }} · {{ e.quote }}</p>
      </details>
    </article>
    <details v-if="analysis.workScope.sharedScope.length">
      <summary>{{ t`공통 작업의 책임` }}</summary>
      <p v-for="scope in analysis.workScope.sharedScope" :key="scope.id">
        {{ scope.responsibility }} · {{ scope.contextIds.join(', ') }} · {{ scope.allowedPaths.join(', ') }}
      </p>
    </details>
    <details open>
      <summary>{{ t`업무 규칙과 인계의 검증 시나리오` }}</summary>
      <article v-for="scenario in analysis.workScope.scenarios" :key="scenario.id" class="record">
        <h4>{{ scenario.id }} · {{ say(scenario.criterion) }}</h4>
        <p>
          {{ t`입력: ${say(scenario.input)}` }}<br />{{ t`기대 결과: ${say(scenario.expectedOutcome)}`
          }}<br />{{
            t`동작 구분: ${
              scenario.behavior === 'changed'
                ? t`바뀌는 동작`
                : scenario.behavior === 'preserved'
                  ? t`유지되는 동작`
                  : t`미지정 (실행 근거를 가질 수 없음)`
            }`
          }}<br />{{
            t`출처: ${scenario.source === 'supplemented' ? t`요청의 의도·목표에서 보완` : t`요청에 명시`}`
          }}<br />{{
            t`병합 전 검사 (${scenario.verification.source === 'supplemented' ? t`보완` : t`요청에 명시`}): ${say(SCENARIO_VERIFICATION_LABELS[scenario.verification.kind])} · ${say(scenario.verification.detail)}`
          }}
        </p>
        <p v-for="e in scenario.verification.evidence" :key="e.path + e.quote" class="small">
          {{ e.path }} · {{ e.quote }}
        </p>
        <p class="small">
          {{ t`규칙: ${scenario.ruleIds.join(', ')} · 인계: ${scenario.handoffIds.join(', ') || t`없음`}`
          }}<br />{{ t`등록 검사: ${scenario.checkRefs.join(', ')}` }}
        </p>
      </article>
    </details>
    <details v-if="analysis.discrepancies?.length">
      <summary>{{ t`기존 계약과 관찰 결과의 차이` }}</summary>
      <article v-for="difference in analysis.discrepancies" :key="difference.scenarioId" class="record">
        <p>{{ t`기대: ${difference.expected}` }}<br />{{ t`관찰: ${difference.actual}` }}</p>
        <p v-for="e in difference.evidence" :key="e.path + e.quote" class="small">
          {{ e.path }} · {{ e.quote }}
        </p>
      </article>
    </details>
  </div>
  <p v-else class="small muted">
    {{ t`이전 분석에는 업무 경계별 작업·검증 범위가 없습니다. 다음 실행 전에 다시 분석해야 합니다.` }}
  </p>
</template>
