<script setup lang="ts">
import type { Decision } from '@milo/core'
import { say, t } from '../language'
defineProps<{ decision: Decision }>()
const modes = { reuse: '기존 계약 재사용', amend: '소유 ADR 개정', new: '새 결정', branch: '독립 분기' }
</script>
<template>
  <div v-if="decision.scope">
    <h3>{{ t`업무 계약과 소유 ADR` }}</h3>
    <p>{{ say(modes[decision.scope.owner.mode]) }} · {{ decision.scope.owner.path }}</p>
    <p>{{ decision.scope.owner.question }}<br />{{ t`경계: ${decision.scope.owner.boundary}` }}</p>
    <p v-if="decision.scope.owner.rationale">{{ decision.scope.owner.rationale }}</p>
    <p class="small">
      {{ t`업무 경계: ${decision.scope.contextIds.join(', ')}` }}<br />{{
        t`규칙: ${decision.scope.ruleIds.join(', ')}`
      }}<br />{{ t`인계: ${decision.scope.handoffIds.join(', ') || t`없음`}` }}
    </p>
    <details v-if="decision.originalRequest">
      <summary>{{ t`보존한 원래 요구` }}</summary>
      <h4>{{ decision.originalRequest.title }}</h4>
      <pre class="prose">{{ decision.originalRequest.body }}</pre>
    </details>
    <details open>
      <summary>{{ t`필수 업무 시나리오` }}</summary>
      <article v-for="scenario in decision.requiredScenarios ?? []" :key="scenario.id" class="record">
        <h4>{{ say(scenario.criterion) }}</h4>
        <p>{{ t`입력: ${say(scenario.input)}` }}<br />{{ t`기대 결과: ${say(scenario.expectedOutcome)}` }}</p>
        <p class="small">
          {{ t`규칙 ${scenario.ruleIds.join(', ')} · 검사 ${scenario.checkRefs.join(', ')}` }}
        </p>
      </article>
    </details>
    <div v-if="decision.adoptionPrerequisites?.length" class="notice">
      <p>{{ t`이 결정의 확인과 관련 모델·워크플로우 채택은 각각 필요합니다.` }}</p>
      <p
        v-for="dependency in decision.adoptionPrerequisites"
        :key="dependency.kind + dependency.id"
        class="small"
      >
        {{
          t`${dependency.kind === 'ontology' ? t`온톨로지` : t`프로파일`} ${dependency.id} · 개정 ${dependency.revision}`
        }}<br />{{ say(dependency.impact) }}
      </p>
    </div>
  </div>
  <p v-else class="notice">
    {{ t`이전 결정에는 업무 범위·필수 시나리오가 없습니다. 새 실행 전에 해당 범위를 확인해야 합니다.` }}
  </p>
</template>
