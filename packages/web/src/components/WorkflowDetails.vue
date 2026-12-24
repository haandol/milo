<script setup lang="ts">
import type { Profile } from '@milo/core'
import { say, t } from '../language'
defineProps<{ profile: Profile }>()
const guards: Record<string, string> = {
  current_authority: '현재 권한',
  fixed_basis: '고정 기준',
  current_merge_policy: '현재 병합 정책',
  cumulative_budget: '누적 예산',
  adopted_baseline: '채택 기준선',
  ontology_enabled: '온톨로지 사용',
  analyzed_request: '고정 분석',
  approval_on_new_contract: '새 계약의 정확한 승인',
  registered_development_checks: '등록 검사',
}
</script>
<template>
  <details>
    <summary>{{ t`워크플로우의 책임·입력·결과` }}</summary>
    <p class="small muted">
      {{
        t`에이전트가 맡는 작업과 인계 조건입니다. 단계의 조건은 현재 권한·예산·승인 검사와 함께 적용됩니다.`
      }}
    </p>
    <article v-for="step in profile.workflow?.steps ?? []" :key="step.id" class="record">
      <h4>{{ step.id }} · {{ say(step.purpose) }}</h4>
      <p>{{ say(step.responsibility) }}</p>
      <p class="small">
        {{ t`업무 경계: ${step.contextIds.join(', ') || t`요청에서 확인한 범위`}` }}<br />{{
          t`업무 규칙: ${step.ruleIds.join(', ') || t`요청의 실현 계약에서 확인`}`
        }}
      </p>
      <dl>
        <dt>{{ t`필수 입력` }}</dt>
        <dd>{{ step.inputs.join(', ') }}</dd>
        <dt>{{ t`필수 결과` }}</dt>
        <dd>{{ step.outputs.join(', ') }}</dd>
        <dt>{{ t`시작 조건` }}</dt>
        <dd>{{ step.preconditions.map((value) => say(guards[value] ?? value)).join(', ') }}</dd>
        <dt>{{ t`필수 검사` }}</dt>
        <dd>
          {{ step.requiredChecks.map((check) => check.name).join(', ') || t`이 단계의 등록 검사 없음` }}
        </dd>
      </dl>
      <p class="small">
        {{
          t`다음 인계: ${
            profile.workflow?.handoffs
              .filter((edge) => edge.from === step.id)
              .map((edge) => `${edge.to}: ${edge.artifacts.join(', ')}`)
              .join(' / ') || t`단계 결과 반환`
          }`
        }}
      </p>
      <details>
        <summary>{{ t`중단 조건과 근거 참조` }}</summary>
        <p class="small">
          {{ step.stopRules.join(', ') }}<br />{{ step.adrPaths.join(', ') }}<br />{{
            step.decisionIds.join(', ')
          }}
        </p>
      </details>
    </article>
    <p v-if="!profile.workflow" class="small">
      {{ t`이전 프로파일은 기본 실행 계약을 사용합니다. 새 개정에서 책임과 인계를 검토할 수 있습니다.` }}
    </p>
  </details>
</template>
