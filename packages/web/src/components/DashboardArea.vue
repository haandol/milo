<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import {
  failureMessage,
  useConsole,
  type DashboardItem as Item,
  type DashboardItemState as ItemState,
  type DashboardMetrics as Metrics,
  type DashboardStage as Stage,
  type DashboardView as View,
} from '../console'
import {
  enforcementMeasureText,
  formatTime,
  label,
  minutes,
  tensionText,
  tokenLimitEndedText,
} from '../display'
import { pollWhileVisible } from '../visible-polling'
import { languageTag, say, t } from '../language'

const c = useConsole()
const projectId = c.selected.value
const view = ref<View | null>(null),
  metrics = ref<Metrics | null>(null),
  failure = ref(''),
  metricsFailure = ref(''),
  focused = ref<Stage | null>(null)
/** Server time minus client time when the view arrived, so elapsed times follow the server's clock. */
const offset = ref(0),
  now = ref(Date.now())

const POLL_MS = 2_000
const METRICS_MS = 30_000
let loading = false,
  loadingMetrics = false
let stopPolling = () => {}
async function load() {
  if (loading || c.selected.value !== projectId) return
  loading = true
  try {
    const next = await c.dashboard(projectId)
    if (c.selected.value !== projectId) return
    offset.value = next.generatedAt - Date.now()
    view.value = next
    failure.value = ''
  } catch (caught) {
    failure.value = failureMessage(caught, t`대시보드를 불러오지 못했습니다.`)
  } finally {
    loading = false
  }
}
async function loadMetrics() {
  if (loadingMetrics || c.selected.value !== projectId) return
  loadingMetrics = true
  try {
    const next = await c.dashboardMetrics(projectId)
    if (c.selected.value !== projectId) return
    metrics.value = next
    metricsFailure.value = ''
  } catch (caught) {
    metricsFailure.value = failureMessage(caught, t`지표를 불러오지 못했습니다.`)
  } finally {
    loadingMetrics = false
  }
}
onMounted(() => {
  void load()
  void loadMetrics()
  // A hidden dashboard reads nothing; once in view again it reads everything at once.
  stopPolling = pollWhileVisible([
    { run: () => void load(), everyMs: POLL_MS },
    { run: () => void loadMetrics(), everyMs: METRICS_MS },
    { run: () => (now.value = Date.now()), everyMs: 1_000 },
  ])
})
onUnmounted(() => stopPolling())

const tiles = computed(() => {
  const values = metrics.value?.values
  const tile = (key: keyof Metrics['values'], name: string, period: string, percent = false) => {
    const value = values?.[key]
    return {
      key,
      name,
      period,
      text:
        value && value.value !== null
          ? percent
            ? `${Math.round(value.value * 1000) / 10}%`
            : new Intl.NumberFormat(languageTag(), { maximumFractionDigits: 1 }).format(value.value)
          : t`미확인`,
      reason: value
        ? value.reason
        : metricsFailure.value || (metrics.value ? null : t`CloudWatch 지표를 불러오는 중입니다.`),
    }
  }
  return [
    tile('inFlight', t`진행 중`, t`지금`),
    tile('awaitingHuman', t`사람 대기`, t`지금`),
    tile('merged', t`병합`, t`최근 24시간`),
    tile('ciFirstPass', t`CI 최초 통과율`, t`최근 7일`, true),
    tile('spans', t`스팬`, t`최근 24시간`),
  ]
})
/** One reason every unknown value shares is shown once under the tiles instead of on each. */
const sharedReason = computed(() => {
  const reasons = new Set(tiles.value.map((tile) => tile.reason))
  const [only] = [...reasons]
  return reasons.size === 1 && only ? only : null
})

/* Canvas geometry: the main flow on one row, the two review outcomes above and below it. */
const NODE_W = 118,
  NODE_H = 88,
  GAP = 26,
  TOP = 100
const COLUMNS: Record<Stage, [number, number]> = {
  intake: [0, 0],
  analysis: [1, 0],
  decision: [2, 0],
  plan: [3, 0],
  change: [4, 0],
  checks: [5, 0],
  evaluation: [6, 0],
  delivery: [7, 0],
  tier: [8, 0],
  approval: [9, -1],
  fastlane: [9, 1],
  merged: [10, 0],
}
const ROW = NODE_H / 2 + 34
/** The feedback edge runs in its own lane below every node, so it never crosses one. */
const LANE = TOP + ROW + NODE_H + 30
const COLUMN_COUNT = Math.max(...Object.values(COLUMNS).map(([column]) => column)) + 1
const WIDTH = COLUMN_COUNT * NODE_W + (COLUMN_COUNT - 1) * GAP + 20,
  HEIGHT = LANE + 30
const position = (stage: Stage) => {
  const [column, row] = COLUMNS[stage]
  return { x: 10 + column * (NODE_W + GAP), y: TOP + row * ROW }
}
const byStage = computed(() => {
  const map = new Map<Stage, Item[]>()
  for (const item of view.value?.items ?? []) map.set(item.stage, [...(map.get(item.stage) ?? []), item])
  return map
})
const STATE_TEXT: Record<ItemState, string> = {
  active: '진행',
  queued: '대기',
  waiting_human: '사람 대기',
  stopped: '중단',
  done: '완료',
}
const STATE_MARK: Record<ItemState, string> = {
  active: '▶',
  queued: '…',
  waiting_human: '⏸',
  stopped: '■',
  done: '✓',
}
const nodes = computed(() =>
  (view.value?.stages ?? []).map((stage) => {
    const items = byStage.value.get(stage.id) ?? []
    const counts = (state: ItemState) => items.filter((item) => item.state === state).length
    // The node's tone follows its most urgent item: a stopped or human-waiting item outranks progress.
    const tone: ItemState | 'idle' = counts('stopped')
      ? 'stopped'
      : counts('waiting_human')
        ? 'waiting_human'
        : counts('active')
          ? 'active'
          : counts('queued')
            ? 'queued'
            : counts('done')
              ? 'done'
              : 'idle'
    const oldest = items.filter((item) => item.state !== 'done').sort((a, b) => a.since - b.since)[0]
    return { ...stage, ...position(stage.id), items, tone, oldest }
  })
)
/** The evaluation's return to the plan stage, as opposed to its re-build of the change. */
const replan = (edge: View['edges'][number]) => edge.kind === 'repair' && edge.to === 'plan'
const edgePath = (edge: View['edges'][number]) => {
  const from = position(edge.from),
    to = position(edge.to)
  const midY = (y: number) => y + NODE_H / 2
  if (edge.kind === 'repair') {
    // A re-build returns above the row; a re-plan returns below it, so the two loops never cross.
    const x1 = from.x + NODE_W / 2,
      x2 = to.x + NODE_W / 2
    if (replan(edge)) {
      const y = from.y + NODE_H + 4
      return `M ${x1} ${y} C ${x1} ${y + 70}, ${x2} ${y + 70}, ${x2} ${y}`
    }
    const y = from.y - 4
    return `M ${x1} ${y} C ${x1} ${y - 70}, ${x2} ${y - 70}, ${x2} ${y}`
  }
  if (edge.kind === 'feedback') {
    const x1 = from.x + NODE_W / 2,
      x2 = to.x + NODE_W / 2,
      y1 = from.y + NODE_H,
      y2 = to.y + NODE_H + 2
    return `M ${x1} ${y1} L ${x1} ${LANE - 12} Q ${x1} ${LANE} ${x1 - 12} ${LANE} L ${x2 + 12} ${LANE} Q ${x2} ${LANE} ${x2} ${LANE - 12} L ${x2} ${y2}`
  }
  return `M ${from.x + NODE_W} ${midY(from.y)} C ${from.x + NODE_W + GAP / 2} ${midY(from.y)}, ${to.x - GAP / 2} ${midY(to.y)}, ${to.x - 2} ${midY(to.y)}`
}
const edgeLabel = (edge: View['edges'][number]) => {
  const from = position(edge.from),
    to = position(edge.to)
  const x = (from.x + to.x + NODE_W) / 2
  if (edge.kind === 'feedback') return { x, y: LANE + 18, text: t`피드백·반복 개선` }
  return replan(edge)
    ? { x, y: from.y + NODE_H + 72, text: t`평가 후 다시 계획` }
    : { x, y: from.y - 62, text: t`검사·평가 실패 시 재시도` }
}
/** Elapsed time on the server's clock; the canvas uses the compact form to fit inside a node. */
const elapsed = (since: number, compact = false) => {
  const ms = Math.max(0, now.value + offset.value - since)
  if (ms < 60_000) return t`${Math.floor(ms / 1000)}초`
  if (ms < 3_600_000) return t`${Math.floor(ms / 60_000)}분`
  if (ms < 86_400_000)
    return compact
      ? t`${Math.floor(ms / 3_600_000)}시간`
      : t`${Math.floor(ms / 3_600_000)}시간 ${Math.floor((ms % 3_600_000) / 60_000)}분`
  return t`${Math.floor(ms / 86_400_000)}일`
}
const summary = computed(() =>
  nodes.value
    .filter((node) => node.items.length)
    .map((node) => t`${say(node.label)} ${node.items.length}건`)
    .join(', ')
)
const listed = computed(() =>
  focused.value ? (byStage.value.get(focused.value) ?? []) : (view.value?.items ?? [])
)
const timeOfDay = (value: number) =>
  new Intl.DateTimeFormat(languageTag(), { hour: '2-digit', minute: '2-digit', second: '2-digit' }).format(
    value
  )
/** Today's entries show the time only; older ones keep their date. */
const clock = (value: number) =>
  new Date(value).toDateString() === new Date(now.value).toDateString() ? timeOfDay(value) : formatTime(value)
const stageName = (stage: Stage) => view.value?.stages.find((item) => item.id === stage)?.label ?? stage
const updated = computed(() => (view.value ? timeOfDay(view.value.generatedAt) : null))
/** The two loops' tension pairs, the product loop first. */
const loops = computed(() =>
  view.value?.tension
    ? (
        [
          ['product', t`프로덕트 마일로 루프`, view.value.tension.product, view.value.tension.productDays],
          ['factory', t`팩토리 마일로 루프`, view.value.tension.factory, view.value.tension.factoryDays],
        ] as const
      ).map(([key, name, measure, days]) => ({ key, name, measure, days }))
    : []
)
</script>

<template>
  <section class="dashboard-metrics" :aria-label="t`팩토리 지표`">
    <div v-for="tile in tiles" :key="tile.key" class="stat metric-tile" :data-known="tile.reason === null">
      <span>{{ tile.name }}</span>
      <strong>{{ tile.text }}</strong>
      <small
        >{{ tile.period
        }}<template v-if="tile.reason && !sharedReason"> · {{ say(tile.reason) }}</template></small
      >
    </div>
  </section>
  <p class="small muted metrics-source">
    <strong v-if="sharedReason" class="metrics-reason">{{ t`미확인 이유: ${say(sharedReason)}` }}</strong>
    <template v-if="metrics?.source === 'cloudwatch'">{{
      t`지표 출처: Amazon CloudWatch (OpenTelemetry)`
    }}</template>
    <template v-else>{{
      t`지표는 CloudWatch에서만 계산합니다. 이 설치는 원격 측정을 보내지 않습니다.`
    }}</template>
    <a v-if="metrics?.consoleUrl" :href="metrics.consoleUrl" target="_blank" rel="noopener noreferrer">{{
      t`CloudWatch 콘솔 열기`
    }}</a>
  </p>

  <section v-if="view?.tension" class="panel" :aria-label="t`긴장 지표`">
    <h2>{{ t`긴장 지표` }}</h2>
    <p class="small muted">
      {{ t`관찰 지표이며 PR·병합·활성화를 막지 않습니다. 각 루프 정의의` }} <code>metrics</code
      >{{ t`가 정합니다.` }}
    </p>
    <ul>
      <li v-for="loop in loops" :key="loop.key">
        <strong>{{ loop.name }}</strong>
        ·
        {{
          t`최근 ${loop.days}일 · ${tensionText(loop.measure).goal} ↔ ${tensionText(loop.measure).tension}`
        }}
        <template v-if="loop.key === 'product'">
          · {{ tokenLimitEndedText(view.tension.productTokenLimitEnded) }}</template
        >
        <template v-if="loop.key === 'factory' && view.tension.factoryEnforcement">
          · {{ enforcementMeasureText(view.tension.factoryEnforcement) }}</template
        >
      </li>
    </ul>
  </section>

  <section class="panel">
    <div class="section-heading">
      <div>
        <h2>{{ t`작업 흐름` }}</h2>
        <p>{{ t`요청이 접수되어 병합되기까지의 단계와, 지금 각 단계에 있는 요청·실행·PR입니다.` }}</p>
      </div>
      <span class="small muted" role="status" aria-live="polite">
        <template v-if="updated">{{ t`실시간 · ${updated} 기준` }}</template>
        <template v-else>{{ t`불러오는 중` }}</template>
      </span>
    </div>
    <p v-if="failure" class="notice error" role="alert">{{ say(failure) }}</p>
    <div class="scroll-region canvas-region" tabindex="0" :aria-label="t`작업 흐름 캔버스`">
      <svg
        class="flow-canvas"
        :viewBox="`0 0 ${WIDTH} ${HEIGHT}`"
        role="img"
        :aria-label="t`작업 흐름 다이어그램. ${summary || t`진행 중인 항목이 없습니다.`}`"
      >
        <defs>
          <marker
            id="flow-arrow"
            viewBox="0 0 10 10"
            refX="9"
            refY="5"
            markerWidth="7"
            markerHeight="7"
            orient="auto"
          >
            <path d="M 0 0 L 10 5 L 0 10 z" class="arrow-head" />
          </marker>
        </defs>
        <g v-for="edge in view?.edges ?? []" :key="edge.from + edge.to">
          <path
            :d="edgePath(edge)"
            class="flow-edge"
            :data-kind="edge.kind"
            :data-from="edge.from"
            :data-to="edge.to"
            marker-end="url(#flow-arrow)"
          />
          <text
            v-if="edge.kind !== 'flow'"
            :x="edgeLabel(edge).x"
            :y="edgeLabel(edge).y"
            class="edge-label"
            text-anchor="middle"
          >
            {{ edgeLabel(edge).text }}
          </text>
        </g>
        <g
          v-for="node in nodes"
          :key="node.id"
          class="flow-node"
          :data-stage="node.id"
          :data-tone="node.tone"
          :data-focused="focused === node.id"
          :transform="`translate(${node.x} ${node.y})`"
          @click="focused = focused === node.id ? null : node.id"
        >
          <rect :width="NODE_W" :height="NODE_H" rx="9" />
          <text x="10" y="23" class="node-title">{{ say(node.label) }}</text>
          <text x="10" y="47" class="node-count">
            {{ node.items.length ? t`${node.items.length}건` : '—' }}
          </text>
          <text v-if="node.oldest" x="10" y="66" class="node-detail">
            {{ STATE_MARK[node.oldest.state] }} {{ say(STATE_TEXT[node.oldest.state]) }} ·
            {{ elapsed(node.oldest.since, true) }}
          </text>
          <text v-if="node.oldest" x="10" y="81" class="node-detail">
            {{ say(node.oldest.label) }}
          </text>
          <title>
            {{ say(node.label) }}:
            {{
              node.items.map((item) => `${say(item.label)} ${say(STATE_TEXT[item.state])}`).join(', ') ||
              t`없음`
            }}
          </title>
        </g>
      </svg>
    </div>
    <div class="stage-filter" role="group" :aria-label="t`단계별 보기`">
      <button :aria-pressed="focused === null" @click="focused = null">
        {{ t`전체 ${view?.items.length ?? 0}` }}
      </button>
      <button
        v-for="node in nodes.filter((item) => item.items.length)"
        :key="node.id"
        :aria-pressed="focused === node.id"
        @click="focused = node.id"
      >
        {{ say(node.label) }} {{ node.items.length }}
      </button>
    </div>
    <div class="scroll-region" tabindex="0" :aria-label="t`단계별 진행 항목`">
      <table class="runs-table">
        <thead>
          <tr>
            <th>{{ t`항목` }}</th>
            <th>{{ t`단계` }}</th>
            <th>{{ t`상태` }}</th>
            <th>{{ t`현재 활동` }}</th>
            <th>{{ t`단계 경과` }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-if="!listed.length">
            <td colspan="5" class="muted">{{ t`진행 중인 항목이 없습니다.` }}</td>
          </tr>
          <tr v-for="item in listed" :key="item.key">
            <td>
              <strong>{{ say(item.label) }}</strong> {{ say(item.title) }}
            </td>
            <td>{{ say(stageName(item.stage)) }}</td>
            <td>
              <span class="badge flow-state" :data-state="item.state"
                >{{ STATE_MARK[item.state] }} {{ say(STATE_TEXT[item.state]) }}</span
              >
            </td>
            <td>
              {{ say(item.activity) }}<template v-if="item.reason"> · {{ label(item.reason) }}</template>
            </td>
            <td>{{ item.state === 'done' ? formatTime(item.since) : elapsed(item.since) }}</td>
          </tr>
        </tbody>
      </table>
    </div>
  </section>

  <div class="split-layout dashboard-lower">
    <section class="panel">
      <h2>{{ t`최근 실행` }}</h2>
      <div class="scroll-region" tabindex="0" :aria-label="t`최근 실행`">
        <table class="dashboard-table">
          <thead>
            <tr>
              <th>{{ t`작업` }}</th>
              <th>{{ t`종류` }}</th>
              <th>{{ t`상태` }}</th>
              <th>{{ t`라운드` }}</th>
              <th>{{ t`활성 시간` }}</th>
              <th>{{ t`갱신` }}</th>
            </tr>
          </thead>
          <tbody>
            <tr v-if="!view?.runs.length">
              <td colspan="6" class="muted">{{ t`실행 기록이 없습니다.` }}</td>
            </tr>
            <tr v-for="run in view?.runs ?? []" :key="run.id">
              <td>{{ say(run.title) ?? '—' }}</td>
              <td>{{ label(run.kind) }}</td>
              <td>
                <span class="badge" :data-status="run.status">{{ label(run.status) }}</span>
                <span class="small muted"> {{ label(run.stage) }}</span>
              </td>
              <td>{{ run.rounds }}</td>
              <td>{{ t`${minutes(run.activeMs)}분` }}</td>
              <td>{{ clock(run.updatedAt) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </section>
    <section class="panel">
      <h2>{{ t`활동 기록` }}</h2>
      <ol class="activity-list scroll-region" tabindex="0" :aria-label="t`활동 기록`">
        <li v-if="!view?.activity.length" class="muted">{{ t`기록된 활동이 없습니다.` }}</li>
        <li v-for="entry in view?.activity ?? []" :key="entry.sequence">
          <time :datetime="new Date(entry.at).toISOString()">{{ clock(entry.at) }}</time>
          <span>{{ say(entry.text) }}</span>
        </li>
      </ol>
    </section>
  </div>
</template>
