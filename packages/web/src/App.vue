<script setup lang="ts">
import { onMounted, onUnmounted, provide, ref } from 'vue'
import { consoleKey, createConsole } from './console'
import { label } from './display'
import { pollWhileVisible } from './visible-polling'
import ProjectsArea from './components/ProjectsArea.vue'
import RequestsArea from './components/RequestsArea.vue'
import RunsArea from './components/RunsArea.vue'
import PoliciesArea from './components/PoliciesArea.vue'
import DashboardArea from './components/DashboardArea.vue'
import InstallationAgentControl from './components/InstallationAgentControl.vue'
import LanguageControl from './components/LanguageControl.vue'
import { say, t } from './language'

const consoleState = createConsole()
provide(consoleKey, consoleState)
const { user, projects, selected, state, error, notice, busy, loading, area, newProject, authentication } =
  consoleState
const token = ref('')
/** How often a console in view reads its projects and project state again; a hidden one reads nothing. */
const REFRESH_MS = 3_000
let stopPolling = () => {}
onMounted(async () => {
  await consoleState.initialize()
  stopPolling = pollWhileVisible([{ run: () => void consoleState.refresh(), everyMs: REFRESH_MS }])
})
onUnmounted(() => stopPolling())
async function login() {
  await consoleState.login(token.value)
  if (user.value) token.value = ''
}
const areas = [
  { id: 'projects', title: '프로젝트와 기준선', short: '01' },
  { id: 'requests', title: '요청과 ADR 결정', short: '02' },
  { id: 'runs', title: '실행과 PR', short: '03' },
  { id: 'policies', title: '자동화 정책', short: '04' },
  { id: 'dashboard', title: '팩토리 대시보드', short: '05' },
] as const
function showNewProject() {
  newProject.value = true
  area.value = 'projects'
}
</script>

<template>
  <div v-if="loading" class="loading" role="status">{{ t`프로젝트 콘솔을 준비하고 있습니다.` }}</div>
  <main v-else-if="!user" class="login-layout">
    <section class="login-intro">
      <div class="brand"><span class="brand-mark">m</span>Milo</div>
      <div class="eyebrow">YOUR SOFTWARE FACTORY</div>
      <h1>{{ t`요청에서 변경까지,` }}<br />{{ t`근거를 따라갑니다.` }}</h1>
      <p>{{ t`프로젝트의 기준선과 결정, 코드 변경과 검사를 한곳에서 확인하세요.` }}</p>
      <div class="login-flow">
        <span>{{ t`프로젝트 연결` }}</span
        ><span>{{ t`결정 확인` }}</span
        ><span>{{ t`변경과 검토` }}</span>
      </div>
    </section>
    <section class="login-panel">
      <div class="eyebrow">WORKSPACE ACCESS</div>
      <h2>{{ t`콘솔에 로그인` }}</h2>
      <p v-if="authentication === 'local'" class="muted">{{ t`운영자가 발급한 접근 토큰을 사용하세요.` }}</p>
      <a v-else class="primary wide" href="/api/auth/login">{{ t`계정으로 로그인` }}</a>
      <form v-if="authentication === 'local'" @submit.prevent="login">
        <label for="login-token">{{ t`접근 토큰` }}</label>
        <input id="login-token" v-model="token" type="password" autocomplete="current-password" required />
        <p v-if="error" role="alert" class="error">{{ say(error) }}</p>
        <button class="primary wide" :disabled="busy">{{ busy ? t`확인 중…` : t`로그인` }}</button>
      </form>
      <p class="small muted">
        {{ t`프로젝트 자료와 실행 권한은 로그인한 사용자의 역할에 따라 구분됩니다.` }}
      </p>
      <LanguageControl />
    </section>
  </main>
  <div v-else class="app-shell">
    <aside class="sidebar">
      <div class="brand">
        <span class="brand-mark">m</span>Milo <span class="brand-caption">CONSOLE</span>
      </div>
      <div class="workspace-picker">
        <label for="project-picker">{{ t`작업 프로젝트` }}</label>
        <select
          id="project-picker"
          :value="selected"
          @change="consoleState.select(($event.target as HTMLSelectElement).value)"
        >
          <option v-if="!projects.length" value="">{{ t`연결된 프로젝트 없음` }}</option>
          <option v-for="project in projects" :key="project.id" :value="project.id">
            {{ project.name }}
          </option>
        </select>
        <button v-if="user.operator" class="text-button" @click="showNewProject">
          {{ t`+ 프로젝트 연결` }}
        </button>
      </div>
      <nav :aria-label="t`업무 영역`">
        <button
          v-for="item in areas"
          :key="item.id"
          :class="{ active: area === item.id }"
          :aria-current="area === item.id ? 'page' : undefined"
          @click="area = item.id"
        >
          <span class="nav-number">{{ item.short }}</span
          >{{ say(item.title) }}
        </button>
      </nav>
      <div class="sidebar-note">
        <span class="status-dot"></span>{{ t`판단의 기준을 함께 보관합니다.` }}
        <p>{{ t`리뷰 등급은 필요한 사람 리뷰의 양입니다. 병합에는 자격 승인과 별도 조건이 필요합니다.` }}</p>
      </div>
      <InstallationAgentControl v-if="user.operator" />
      <LanguageControl />
      <div class="user-box">
        <div>
          <strong>{{ user.name }}</strong
          ><span>{{ state ? label(state.role) : user.operator ? t`운영자` : t`사용자` }}</span>
        </div>
        <button class="text-button" @click="consoleState.logout">{{ t`로그아웃` }}</button>
      </div>
    </aside>
    <main class="workspace">
      <header class="topbar">
        <span
          >{{ t`워크스페이스` }} <span class="separator">/</span>
          {{ state?.project.name ?? t`시작하기` }}</span
        ><span v-if="state" class="badge" :data-status="state.project.status">{{
          label(state.project.status)
        }}</span>
      </header>
      <div class="workspace-body">
        <div class="page-heading">
          <div>
            <div class="eyebrow">{{ areas.find((item) => item.id === area)?.short }} / WORKSPACE</div>
            <h1>{{ say(areas.find((item) => item.id === area)?.title) }}</h1>
          </div>
          <span v-if="state" class="muted small"
            >{{
              state.project.connection.provider === 'github'
                ? 'GitHub'
                : state.project.connection.provider === 'codecommit'
                  ? 'AWS CodeCommit'
                  : 'GitLab'
            }}
            · {{ state.project.connection.repository }}</span
          >
        </div>
        <div v-if="error" class="notice error" role="alert">
          {{ say(error) }}<button :aria-label="t`오류 메시지 닫기`" @click="error = ''">×</button>
        </div>
        <div v-if="notice" class="notice success" role="status">
          {{ say(notice) }}<button :aria-label="t`안내 메시지 닫기`" @click="notice = ''">×</button>
        </div>
        <ProjectsArea v-if="area === 'projects'" :key="'projects-' + selected" />
        <RequestsArea v-else-if="area === 'requests' && state" :key="'requests-' + selected" />
        <RunsArea v-else-if="area === 'runs' && state" :key="'runs-' + selected" />
        <PoliciesArea v-else-if="area === 'policies' && state" :key="'policies-' + selected" />
        <DashboardArea v-else-if="area === 'dashboard' && state" :key="'dashboard-' + selected" />
        <section v-else class="panel empty">
          <h2>{{ t`프로젝트를 먼저 연결하세요.` }}</h2>
          <p>{{ t`저장소와 기준 브랜치를 연결하면 요청과 실행을 관리할 수 있습니다.` }}</p>
          <button class="primary" @click="showNewProject">{{ t`프로젝트 연결` }}</button>
        </section>
      </div>
    </main>
  </div>
</template>
