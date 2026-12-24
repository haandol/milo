<script setup lang="ts">
import type { Ontology } from '@milo/core'
import { label } from '../display'
import { say, t } from '../language'
defineProps<{ model: Ontology }>()
const verdict = {
  stated: '자료에 명시',
  inferred: '추론한 후보',
  conflicting: '자료 간 충돌',
  unconfirmed: '미확인',
}
</script>

<template>
  <div v-if="model.businessModel" class="business-model">
    <p class="small muted">
      {{
        t`업무 경계 ${model.businessModel.contexts.length}개 · 규칙 ${model.businessModel.rules.length}개 · 단계 ${model.businessModel.steps.length}개 · 사건 인계 ${model.businessModel.handoffs.length}개`
      }}
    </p>
    <p v-if="model.previousId" class="small">
      <a :href="`#ontology-${model.previousId}`">{{ t`이전 모델 ${model.previousId.slice(0, 8)}` }}</a>
      ·
      {{ model.changeKind === 'relocation' ? t`동일한 의미의 근거 위치 갱신` : t`업무 의미·관계 변경 후보` }}
    </p>
    <details open>
      <summary>{{ t`업무 경계별 책임과 용어` }}</summary>
      <article v-for="context in model.businessModel.contexts" :key="context.id" class="record">
        <h4>{{ context.name }} · {{ context.id }}</h4>
        <p>{{ context.meaning }}</p>
        <p>{{ t`책임: ${context.responsibility}` }}</p>
        <p class="small muted">
          {{ t`${say(verdict[context.sourceVerdict])} · 검토 ${label(model.status)}` }}
        </p>
        <dl>
          <template
            v-for="concept in model.concepts.filter((item) => item.contextId === context.id)"
            :key="concept.contextId + ':' + concept.id"
          >
            <dt>{{ concept.name }} · {{ concept.id }}</dt>
            <dd>{{ t`${concept.meaning} · 중요도 ${label(concept.importance)}` }}</dd>
          </template>
        </dl>
        <details>
          <summary>{{ t`경계의 출처` }}</summary>
          <p v-for="e in context.evidence" :key="e.path + e.quote" class="small">
            {{ e.path }} · {{ e.digest }}<br />{{ e.quote }}
          </p>
        </details>
      </article>
    </details>
    <details>
      <summary>{{ t`업무 규칙과 실현 ADR` }}</summary>
      <article v-for="rule in model.businessModel.rules" :key="rule.id" class="record">
        <h4>{{ rule.name }} · {{ rule.contextId }}</h4>
        <p>{{ rule.meaning }}</p>
        <p class="small">
          {{ t`적용 단계: ${rule.stepIds.join(', ')} · ${say(verdict[rule.sourceVerdict])}` }}
        </p>
        <p v-if="say(rule.unresolvedReason)" class="error">
          {{ t`구현 계약 미확인: ${say(rule.unresolvedReason)}` }}
        </p>
        <p v-for="e in rule.realizations" :key="e.path + e.quote" class="small">
          {{ e.path }} · {{ e.digest }}<br />{{ e.quote }}
        </p>
      </article>
    </details>
    <details>
      <summary>{{ t`업무 단계의 입력·결과·선행 조건` }}</summary>
      <article v-for="step in model.businessModel.steps" :key="step.id" class="record">
        <h4>{{ step.name }} · {{ step.contextId }}</h4>
        <p>{{ step.meaning }}</p>
        <p class="small">
          {{ t`받는 입력: ${step.inputs.join(', ')}` }}<br />{{ t`내는 결과: ${step.outputs.join(', ')}`
          }}<br />{{ t`선행 단계: ${step.predecessors.join(', ') || t`시작 단계`}` }}<br />{{
            t`규칙: ${step.ruleIds.join(', ') || t`명시한 규칙 없음`}`
          }}
        </p>
        <p v-if="step.unresolvedReason" class="error">{{ say(step.unresolvedReason) }}</p>
        <p v-for="e in step.realizations" :key="e.path + e.quote" class="small">
          {{ e.path }} · {{ e.quote }}
        </p>
      </article>
    </details>
    <details>
      <summary>{{ t`사건 인계와 분석 범위` }}</summary>
      <article v-for="handoff in model.businessModel.handoffs" :key="handoff.id" class="record">
        <h4>{{ handoff.name }}</h4>
        <p>{{ handoff.meaning }}</p>
        <p class="small">
          {{ handoff.fromStepId }} → {{ handoff.eventId }} → {{ handoff.toStepId }}<br />{{
            t`조건: ${handoff.condition}`
          }}<br />{{ t`책임 경계: ${handoff.contextId}` }}
        </p>
        <p v-if="handoff.unresolvedReason" class="error">{{ say(handoff.unresolvedReason) }}</p>
        <p v-for="e in handoff.realizations" :key="e.path + e.quote" class="small">
          {{ e.path }} · {{ e.quote }}
        </p>
      </article>
      <p v-for="(coverage, area) in model.businessModel.coverage" :key="area" class="small">
        {{ { contexts: t`업무 경계`, rules: t`규칙`, flows: t`흐름`, handoffs: t`인계` }[area] }}:
        {{ { complete: t`범위 확인`, not_applicable: t`해당 없음`, unknown: t`미확인` }[coverage.status] }} ·
        {{ say(coverage.reason) }}
      </p>
    </details>
  </div>
  <p v-else class="error">
    {{ t`이전 모델에는 업무 경계·규칙·흐름의 검토 근거가 없습니다. 새 후보에서 확인해야 합니다.` }}
  </p>
</template>
