<script setup lang="ts">
import { computed } from 'vue'
import { FACTORY_CHECK_EXCLUSION_LABELS, type BaselineFactoryVerification } from '@milo/core'
import { say, t } from '../language'
const props = defineProps<{ verification: BaselineFactoryVerification }>()
const steps: Record<string, string> = { installTools: '언어 도구 설치', afterCreate: '의존성 설치 훅' }
const passed = computed(() => props.verification.checks.filter((check) => check.status === 'passed').length)
</script>
<template>
  <section class="verification" :aria-label="t`팩토리 정의 검증`">
    <h4 class="record-title">
      <span>{{ t`팩토리 정의 검증` }}</span>
      <span class="badge">{{ verification.source === 'draft' ? t`초안` : t`저장소 MILO.md` }}</span>
    </h4>
    <p v-if="verification.status === 'invalid'" class="error">
      {{ t`정의 오류로 검사를 실행하지 않았습니다. ${verification.problems.map(say).join(' ')}` }}
    </p>
    <p v-else-if="verification.status === 'missing'" class="error">{{ t`검증 결과가 없습니다.` }}</p>
    <template v-else>
      <p v-if="verification.noChecks" class="notice">
        <strong>{{ t`검사 없음` }}</strong>
        {{
          t`— 기준선 커밋에서 통과한 검사가 없어 ${
            verification.source === 'draft'
              ? t`이 정의 후보는 검사를 등록하지 않습니다.`
              : t`등록 검사가 모두 실패합니다.`
          } 채택 여부는 관리자가 정합니다.`
        }}
      </p>
      <p class="small">
        {{
          t`검사 ${verification.checks.length}개 · 통과 ${passed} · 제외 ${verification.checks.length - passed}`
        }}
        <template v-if="verification.source === 'draft'">
          ·
          {{
            verification.candidate
              ? t`통과한 검사만 담은 MILO.md를 변경 후보에 넣었습니다.`
              : t`MILO.md 후보 없음`
          }}
        </template>
        <template v-else> · {{ t`MILO.md는 바꾸지 않습니다.` }}</template>
      </p>
      <table v-if="verification.checks.length">
        <thead>
          <tr>
            <th>{{ t`검사` }}</th>
            <th>{{ t`명령` }}</th>
            <th>{{ t`결과` }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="check in verification.checks" :key="check.name + check.command.join(' ')">
            <td>{{ check.name }}</td>
            <td>
              <code>{{ check.command.join(' ') }}</code>
            </td>
            <td>
              <template v-if="check.status === 'passed'">{{ t`통과` }}</template>
              <template v-else>
                {{ t`제외: ${check.reason ? say(FACTORY_CHECK_EXCLUSION_LABELS[check.reason]) : t`실패`}` }}
                <span v-if="check.step !== 'check'" class="muted small">
                  {{ t`(${say(steps[check.step])} 단계에서 멈춰 실행하지 않음)` }}
                </span>
              </template>
            </td>
          </tr>
        </tbody>
      </table>
      <details v-if="verification.preparation.length">
        <summary>{{ t`준비 단계` }}</summary>
        <div v-for="step in verification.preparation" :key="step.hook">
          <p class="small">
            {{ say(steps[step.hook] ?? step.hook) }} · {{ step.status }} · {{ step.durationMs }}ms
          </p>
          <pre v-if="step.output">{{ step.output }}</pre>
        </div>
      </details>
    </template>
  </section>
</template>
