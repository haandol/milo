<script setup lang="ts">
import {
  CHECK_KIND_LABELS,
  checkKindOf,
  VERIFICATION_GAP_LABELS,
  type CheckKind,
  type DevelopmentCheck,
  type VerificationStrength,
} from '@milo/core'
import { computed } from 'vue'
import { strengthEffect } from '../check-kinds'
import { say, t } from '../language'
const props = defineProps<{
  strength: VerificationStrength
  /** The registered checks, each shown with its kind. */
  checks?: DevelopmentCheck[]
  /** Shown with a tier judgment, beside the verification perspective it may keep above low. */
  judged?: boolean
}>()
const kindText = (kind: CheckKind) => {
  const name = say(CHECK_KIND_LABELS[kind])
  return name === kind ? kind : `${name}(${kind})`
}
const declared = computed(() => props.strength.kinds.map(kindText).join(', ') || t`등록된 검사 없음`)
const missing = computed(() =>
  props.strength.missing.map((gap) => say(VERIFICATION_GAP_LABELS[gap])).join(', ')
)
const effect = computed(() => strengthEffect(props.strength, props.judged))
</script>
<template>
  <div class="small" role="group" :aria-label="t`검증 강도`">
    <p>{{ t`검증 강도 · 선언된 검사 종류: ${declared}` }}</p>
    <ul v-if="checks?.length" :aria-label="t`검사 종류`">
      <li v-for="(check, index) in checks" :key="index">
        {{ check.name }} · {{ kindText(checkKindOf(check)) }}
      </li>
    </ul>
    <p v-if="strength.missing.length" class="notice">
      {{ t`검증 강도 부족 · 빠진 종류: ${missing}. 종류를 선언하지 않은 검사는 기타(other)로 봅니다.` }}
      <template v-if="effect"> {{ effect }}</template>
    </p>
    <p v-else class="muted">{{ t`정적 검사와 테스트가 모두 있습니다.` }}</p>
  </div>
</template>
