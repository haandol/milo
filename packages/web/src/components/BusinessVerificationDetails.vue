<script setup lang="ts">
import type { BusinessVerification } from '@milo/core'
import { label, probeOutcome, scenarioBehavior, scenarioEvidence } from '../display'
import { say, t } from '../language'
defineProps<{ verification?: BusinessVerification }>()
const verdict = { passed: '확인됨', violated: '위반', unknown: '미확인' }
</script>
<template>
  <section :aria-label="t`업무 계약 검증`">
    <h3>{{ t`업무 경계·시나리오 검증` }}</h3>
    <p v-if="!verification" class="muted">{{ t`아직 업무 계약을 확인한 실행 근거가 없습니다.` }}</p>
    <template v-else>
      <p>
        <strong>{{ say(verdict[verification.verdict]) }}</strong>
        · {{ t`고정 기준 ${verification.sourceSha.slice(0, 12)}` }}
      </p>
      <p v-for="reason in verification.reasons" :key="reason" class="notice">{{ say(reason) }}</p>
      <details>
        <summary>{{ t`변경을 담당한 업무 경계` }}</summary>
        <article v-for="unit in verification.workUnits" :key="unit.id" class="record">
          <h4>{{ unit.contextId }} · {{ unit.id }}</h4>
          <p>{{ t`변경: ${unit.paths.join(', ') || t`변경 없음`}` }}</p>
          <p>
            {{
              t`업무 규칙: ${unit.ruleIds.join(', ')} · 인계: ${unit.handoffIds.join(', ') || t`해당 없음`}`
            }}
          </p>
        </article>
      </details>
      <article v-for="shared in verification.sharedScope" :key="shared.id" class="record">
        <h4>{{ t`공통 책임 · ${shared.contextIds.join(', ')}` }}</h4>
        <p>{{ say(shared.responsibility) }} · {{ shared.paths.join(', ') || t`변경 없음` }}</p>
      </article>
      <article v-for="scenario in verification.scenarios" :key="scenario.id" class="record">
        <h4>{{ scenario.id }} · {{ label(scenario.status) }}</h4>
        <p>
          {{ t`근거:` }} <strong>{{ scenarioEvidence(scenario) }}</strong>
          <template v-if="scenario.behavior"> · {{ scenarioBehavior(scenario.behavior) }}</template>
        </p>
        <template v-if="scenario.probe">
          <p class="small">
            {{
              t`평가 프로브: 변경 전 ${probeOutcome(scenario.probe.base)} · 변경 후 ${probeOutcome(scenario.probe.candidate)}`
            }}
          </p>
          <details v-if="scenario.probe.base.output || scenario.probe.candidate.output">
            <summary>{{ t`프로브 출력 발췌` }}</summary>
            <template v-for="side in ['base', 'candidate'] as const" :key="side">
              <template v-if="scenario.probe[side].output">
                <p>{{ side === 'base' ? t`변경 전` : t`변경 후` }}</p>
                <pre>{{ scenario.probe[side].output }}</pre>
              </template>
            </template>
          </details>
        </template>
        <p>{{ say(scenario.criterion) }}</p>
        <p>{{ t`입력: ${say(scenario.input)}` }}<br />{{ t`기대 결과: ${say(scenario.expectedOutcome)}` }}</p>
        <p>
          {{
            t`업무 규칙: ${scenario.ruleIds.join(', ')} · 인계: ${scenario.handoffIds.join(', ') || t`해당 없음`}`
          }}
        </p>
        <p>{{ t`등록 검사: ${scenario.checkRefs.join(', ') || t`미확인`}` }}</p>
        <p v-for="check in scenario.checks" :key="check.name" class="small">
          {{ t`${check.name} · ${label(check.status)} · 종료 ${check.exitCode ?? t`미확인`}` }}
        </p>
      </article>
    </template>
  </section>
</template>
