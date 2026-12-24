<script setup lang="ts">
import { onMounted, ref } from 'vue'
import type { User, UsersResponse } from '@milo/core'
import { useConsole } from '../console'
import { t } from '../language'

// The installation agent is a setting of the whole installation: only an installation operator sees it here
// and may stop it or let it act again. The server decides both, on every request.
const c = useConsole()
const agents = ref<User[]>([])
async function load() {
  try {
    agents.value = (await c.api<UsersResponse>('/users')).users.filter((user) => user.agent)
  } catch {
    agents.value = []
  }
}
async function toggle(agent: User) {
  await c.action(
    `/users/${agent.id}/enabled`,
    { enabled: !agent.enabled, revision: agent.revision },
    agent.enabled ? t`설치 에이전트를 중지했습니다.` : t`설치 에이전트가 다시 요청할 수 있습니다.`,
    'PUT'
  )
  await load()
}
onMounted(load)
</script>

<template>
  <section v-if="agents.length" class="installation-agent" :aria-label="t`설치 에이전트`">
    <h2>{{ t`설치 에이전트` }}</h2>
    <div v-for="agent in agents" :key="agent.id">
      <span>{{ agent.enabled ? t`요청을 받는 중` : t`중지됨` }}</span>
      <button class="text-button" :disabled="c.busy.value" @click="toggle(agent)">
        {{ agent.enabled ? t`설치 에이전트 중지` : t`설치 에이전트 다시 허용` }}
      </button>
    </div>
  </section>
</template>
