<script setup lang="ts">
import { useConsole } from '../console'
import { chooseLanguage, language, languages, t, type Language } from '../language'

/** Each language is offered under its own name, so a member who cannot read the current one still finds theirs. */
const c = useConsole()
async function choose(next: Language) {
  try {
    await chooseLanguage(next)
  } catch {
    c.error.value = t`언어를 바꾸지 못했습니다.`
  }
}
</script>
<template>
  <div class="language-control" role="group" aria-label="언어 · Language">
    <button
      v-for="item in languages"
      :key="item.id"
      type="button"
      class="text-button"
      :lang="item.id"
      :aria-pressed="language() === item.id"
      @click="choose(item.id)"
    >
      {{ item.name }}
    </button>
  </div>
</template>
