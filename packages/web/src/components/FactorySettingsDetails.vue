<script setup lang="ts">
import { computed } from 'vue'
import type { Profile } from '@milo/core'
import { t } from '../language'
const props = defineProps<{ profile: Profile; active?: Profile | undefined }>()
const factory = computed(() => props.profile.factory ?? {})
/** Whether a section differs from the active profile's, so a candidate's reviewer sees what activation changes. */
const differs = (key: 'tracker' | 'landing' | 'preview' | 'uiTest' | 'agent' | 'hooks' | 'tools') =>
  !!props.active &&
  props.active.id !== props.profile.id &&
  JSON.stringify(props.active.factory?.[key] ?? null) !== JSON.stringify(factory.value[key] ?? null)
/** The declared language tools, installed before the hooks of every round that uses them. */
const tools = computed(() =>
  Object.entries(factory.value.tools ?? {})
    .map(([name, version]) => `${name} ${version}`)
    .join(', ')
)
/**
 * The UI test lane's local seed accounts by name and username. A password shows only that it is set: a display
 * rule, not a confidentiality boundary, as the values are non-secret local fixtures the definition holds.
 */
const accounts = computed(() =>
  Object.entries(factory.value.uiTest?.accounts ?? {}).map(([name, account]) => ({
    name,
    username: account.username,
  }))
)
type Target = NonNullable<NonNullable<typeof factory.value.uiTest>['login']>['username']
const target = (value: Target) =>
  value.by === 'role'
    ? `${value.role} "${value.name}"`
    : value.by === 'name'
      ? t`이름 "${value.name}"`
      : `testId "${value.testId}"`
const hooks = computed(() =>
  (
    [
      ['afterCreate', t`작업 공간 생성 후`],
      ['beforeRun', t`실행 전`],
      ['afterRun', t`실행 후`],
      ['beforeRemove', t`작업 공간 삭제 전`],
    ] as const
  ).flatMap(([key, name]) => {
    const script = factory.value.hooks?.[key]
    return script ? [{ key, name, script }] : []
  })
)
</script>
<template>
  <details>
    <summary>{{ t`저장소 정의 설정 (선정·쓰기 반영·훅)` }}</summary>
    <p class="small muted">
      {{ t`관리자가 이 버전을 적용해야 새 작업에 쓰입니다. 비어 있는 항목은 설치 기본값을 씁니다.` }}
    </p>
    <dl>
      <dt>{{ t`작업 지침` }}</dt>
      <dd>
        {{
          profile.instructionsTemplate
            ? t`작업 프롬프트 템플릿 (issue·attempt 변수)`
            : t`평문 지침 (템플릿으로 해석하지 않음)`
        }}
      </dd>
      <dt>
        {{ t`티켓 선정` }} <span v-if="differs('tracker')" class="badge">{{ t`현재와 다름` }}</span>
      </dt>
      <dd>
        {{
          t`선정 상태: ${factory.tracker?.activeStates?.join(', ') || t`받은 모든 티켓`} · 종료 상태: ${factory.tracker?.terminalStates?.join(', ') || t`없음`} · 필수 라벨: ${
            factory.tracker?.requiredLabels?.length
              ? factory.tracker.requiredLabels
                  .map((label) => label || t`(빈 라벨: 맞는 티켓 없음)`)
                  .join(', ')
              : t`없음`
          }`
        }}
      </dd>
      <dt>{{ t`티켓 쓰기 반영` }}</dt>
      <dd>
        {{
          t`${factory.tracker?.writeBack === false ? t`꺼짐` : t`연결 설정을 따름`} · 상태 매핑: 시작 ${factory.tracker?.states?.started ?? t`공급자 분류`}, 리뷰 ${factory.tracker?.states?.review ?? t`공급자 분류`}, 완료 ${factory.tracker?.states?.done ?? t`공급자 분류`}`
        }}
      </dd>
      <dt>
        {{ t`PR 마무리` }} <span v-if="differs('landing')" class="badge">{{ t`현재와 다름` }}</span>
      </dt>
      <dd>
        {{
          t`${factory.landing?.enabled === false ? t`꺼짐` : t`켜짐`} · CI 재시도 ${factory.landing?.ciRetries ?? 1}회`
        }}
      </dd>
      <dt>
        {{ t`화면 미리보기` }} <span v-if="differs('preview')" class="badge">{{ t`현재와 다름` }}</span>
      </dt>
      <dd>
        <template v-if="factory.preview">{{
          t`${factory.preview.command?.join(' ')} · 포트 ${factory.preview.port} · ${factory.preview.routes?.join(', ')}`
        }}</template
        ><template v-else>{{ t`없음` }}</template>
      </dd>
      <dt>
        {{ t`UI 테스트` }} <span v-if="differs('uiTest')" class="badge">{{ t`현재와 다름` }}</span>
      </dt>
      <dd v-if="factory.uiTest">
        {{
          t`시험 계정 준비: ${factory.uiTest.seed?.join(' ') || t`없음`} · 제한 ${factory.uiTest.seedSeconds ?? 60}초`
        }}
        <template v-for="account in accounts" :key="account.name">
          <br />{{ t`계정 ${account.name}: 사용자 이름 ${account.username} · 암호 로컬 시험 값(설정됨)` }}
        </template>
        <br />{{ t`로그인:` }}
        <template v-if="factory.uiTest.login">{{
          t`${factory.uiTest.login.route} · 사용자 이름 ${target(factory.uiTest.login.username)} · 암호 ${target(factory.uiTest.login.password)} · 제출 ${target(factory.uiTest.login.submit)}`
        }}</template
        ><template v-else>{{ t`선언 없음` }}</template>
      </dd>
      <dd v-else>{{ t`없음` }}</dd>
      <dt>
        {{ t`에이전트 한도` }} <span v-if="differs('agent')" class="badge">{{ t`현재와 다름` }}</span>
      </dt>
      <dd>
        {{
          t`라운드당 턴 ${factory.agent?.maxTurns ?? 20}회 · 재시도 대기 상한 ${Math.round((factory.agent?.retryBackoffMaxMs ?? 300000) / 1000)}초`
        }}
      </dd>
      <dt>
        {{ t`언어 도구` }} <span v-if="differs('tools')" class="badge">{{ t`현재와 다름` }}</span>
      </dt>
      <dd>{{ tools || t`없음` }}</dd>
      <dt>
        {{ t`작업 공간 훅` }} <span v-if="differs('hooks')" class="badge">{{ t`현재와 다름` }}</span>
      </dt>
      <dd v-if="!hooks.length">{{ t`없음` }}</dd>
    </dl>
    <template v-for="hook in hooks" :key="hook.key">
      <p class="small">{{ t`${hook.name} 훅` }}</p>
      <pre>{{ hook.script }}</pre>
    </template>
    <p v-if="hooks.length" class="small muted">
      {{
        t`훅 제한 시간 ${Math.round((factory.hooks?.timeoutMs ?? 60000) / 1000)}초. 격리된 작업 세션에서 비밀 없이 실행합니다.`
      }}
    </p>
  </details>
</template>
