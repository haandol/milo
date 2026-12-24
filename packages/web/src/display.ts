import type {
  EnforcementKind,
  ImprovementPoint,
  Review,
  ReviewProposal,
  Run,
  TensionMeasure,
} from '@milo/core'
import type { DashboardView } from './console'
import { languageTag, named, say, t } from './language'

const labels: Record<string, string> = {
  queued: '대기',
  running: '실행 중',
  awaiting_user: '사용자 확인',
  awaiting_external: '외부 결과 대기',
  completed: '완료',
  failed: '실패',
  cancelled: '취소',
  unknown: '확인 불가',
  active: '활성',
  paused: '일시정지',
  disconnected: '연결 해제',
  needs_attention: '연결 점검',
  candidate: '검토 후보',
  incomplete: '준비 미완료',
  awaiting_merge: '초기화 PR 대기',
  adopted: '채택',
  stale: '갱신 필요',
  init_instructions: '/init 기본 지침',
  preparation: '추가 준비 산출물',
  received: '접수',
  analyzing: '분석 중',
  needs_clarification: '추가 확인 필요',
  needs_decision: 'ADR 확인 필요',
  ready: '실행 준비',
  no_change: '수정 불필요',
  split: '하위 작업으로 분해',
  done: '완료',
  proposed: '제안',
  approved: '승인',
  changes_requested: '수정 요청',
  rejected: '거절',
  draft: '초안',
  archived: '보관',
  manual: '수동 검토',
  display: '표시만',
  apply: '적용',
  ci_waiting: 'CI 대기',
  review_waiting: '리뷰 대기',
  reviewer_shortage: '리뷰어 부족',
  integration_needed: '대상 브랜치 통합 필요',
  ci_failed: '필수 CI 실패',
  outcome_unknown: '결과 확인 필요',
  business: '업무 중요도',
  complexity: '복잡도',
  novelty: '기존 코드와의 차이',
  verification: '검증 근거',
  pattern: '패턴 리뷰',
  requirement_unclear: '요구·계약 불명확',
  knowledge_gap: '업무 지식 누락·오류',
  instruction_ignored: '지침 미준수',
  environment_gap: '실행·검증 환경 부족',
  evaluation_inaccurate: '평가 부정확',
  workflow_inefficient: '작업 절차 비효율',
  incidental: '일회성·원인 미확인',
  over: '과대 등급',
  under: '과소 등급',
  match: '일치',
  no_match: '비해당',
  waiting: '대기',
  blocked: '조건 미충족',
  merged: '병합 완료',
  not_requested: '병합 미요청',
  open: '검토 중',
  closed: '닫힘',
  passed: '통과',
  pending: '대기',
  low: '낮음',
  medium: '중간',
  high: '높음',
  bug: '기존 계약의 수정',
  feature: '새 기능',
  contract_change: '계약 변경',
  clarification: '확인 필요',
  baseline: '기준선 준비',
  ontology: '온톨로지',
  analysis: '요청 분석',
  decision: 'ADR 제안',
  change: '코드 수정·검사',
  review: '세션·워크플로우 리뷰',
  session: '세션 리뷰',
  workflow: '워크플로우 리뷰',
  needed: '변경 필요',
  unnecessary: '변경 불필요',
  met: '충족',
  violated: '위반',
  confirmed: '코드 반영 확인',
  admin: '관리자',
  contributor: '작업 담당자',
  viewer: '조회자',
  preparing: '준비 중',
  worker_waiting: '실행 자원 대기',
  repairing: '다시 빌드 중',
  planning: '계획 중',
  building: '빌드 중',
  evaluating: '평가 중',
  replanning: '다시 계획 중',
  plan_invalid: '계획 실패',
  candidate_ready: '검토 후보 준비',
  checks_passed: '개발 검사 통과',
  checks_failed: '개발 검사 실패',
  published: 'PR 게시',
  draft_published: 'Draft PR 게시',
  publication_waiting: '게시 결과 확인',
  publication_refused: '게시 거절 · 커밋 한도 초과',
  stopping: '종료 중',
  budget_exhausted: '한도 소진',
  model_output_rejected: '모델 결과 형식 위반 · 다시 시도',
  snapshot_too_large: '저장소 스냅샷 한도 초과',
  review_unverified: 'Milo 근거 확인 필요 · 다시 시도',
  scope_review: '계약 범위 확인',
  termination_unknown: '종료 확인 필요',
  usage_unknown: '누적 사용량 확인 필요',
  tool_unavailable: '실행 도구 미준비',
  interrupted: '재개 확인 필요',
  forbidden: '권한 확인 필요',
  conflict: '기준 변경 확인',
}
export const label = (value: string | null | undefined) =>
  value ? (labels[value] ? named(value, labels[value]) : say(value)) : t`미확인`
/**
 * What a business scenario's status rests on, kept apart as the control service recorded it: executed probe
 * evidence, acceptance without execution evidence (left to review), or a failure. A scenario that neither
 * passed nor failed has no evidence.
 */
export const scenarioEvidence = (scenario: {
  status: 'passed' | 'failed' | 'unknown'
  evidence?: 'executed' | 'unexecuted' | 'none'
}) =>
  scenario.evidence === 'executed'
    ? t`실행 근거`
    : scenario.evidence === 'unexecuted'
      ? t`실행 근거 없음(리뷰에서 확인)`
      : scenario.status === 'failed'
        ? t`실패`
        : t`근거 없음`
/** Whether a scenario describes behavior the change alters or behavior it must keep. */
export const scenarioBehavior = (behavior: 'changed' | 'preserved') =>
  behavior === 'changed' ? t`바뀌는 동작` : t`유지되는 동작`
/** What the runner observed running a fixed probe on one side: its result and exit code. */
export const probeOutcome = (outcome: { status: string; exitCode: number | null }) =>
  t`${label(outcome.status)}(종료 ${outcome.exitCode ?? t`미확인`})`
export const formatTime = (value: number) =>
  new Intl.DateTimeFormat(languageTag(), {
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  }).format(value)
export const minutes = (value: number) => Math.max(0, Math.round(value / 6000) / 10)

/** A loop's tension pair as the console reads it: the goal it works for against the cost that pulls against it. */
export function tensionText(measure: TensionMeasure): { goal: string; tension: string } {
  const share = (value: number | null) => (value === null ? t`미확인` : `${Math.round(value * 100)}%`)
  const goal =
    measure.goal === 'completion_rate'
      ? t`작업 완료율 ${share(measure.completionRate)} (끝난 요청 ${measure.ended}건 중 병합 ${measure.completed}건)`
      : t`CI 첫 통과율 ${share(measure.ciFirstPass)}`
  const tension =
    measure.tension === 'cost'
      ? measure.tokensPerCompleted === null
        ? t`비용 미확인 (병합한 요청 없음)`
        : t`비용 완료 요청당 토큰 ${Math.round(measure.tokensPerCompleted).toLocaleString(languageTag())} · 활성 ${Math.round(
            (measure.activeMsPerCompleted ?? 0) / 60_000
          )}분`
      : measure.roundsPerCompleted === null
        ? t`요청당 라운드 미확인`
        : t`요청당 라운드 ${measure.roundsPerCompleted.toFixed(1)}`
  return { goal, tension }
}

/** The token limit's tension metric as the console reads it, beside the product loop's pair. */
export const tokenLimitEndedText = (value: number | null) =>
  value === null
    ? t`토큰 한도로 끝난 요청 미확인 (끝난 요청 없음)`
    : t`토큰 한도로 끝난 요청 ${Math.round(value * 100)}%`

/** How the factory loop's activated improvements were enforced, beside its pair: an observation, not a gate. */
export const enforcementMeasureText = (value: DashboardView['tension']['factoryEnforcement']) =>
  (value.guidanceShare === null
    ? t`지침 문장 개선점 미확인 (활성화한 개선점 없음)`
    : t`지침 문장 개선점 ${Math.round(value.guidanceShare * 100)}% (${value.guidance}/${value.points})`) +
  t` · 묶음이 더한 검사로 실패한 작업 ${value.checkFailures}건`

/** What a request's runs used and cost: the amounts their ends froze, and the ended runs without a price. */
export interface RequestCost {
  /** The sum of the frozen amounts in USD; null when no run of the request has one. */
  usd: number | null
  /** Ended runs whose end had no amount because a price was unset ('단가 없음'). */
  unpriced: number
  inputTokens: number
  cachedInputTokens: number
  outputTokens: number
  activeMs: number
  runs: number
}
const ENDED_STATUSES = new Set(['completed', 'failed', 'cancelled'])
/**
 * A request's estimated cost as its runs' records hold it: the sum of the amounts their ends froze, the ended runs
 * that had no price, and the tokens and active time of all of them. Nothing else is added up here.
 */
export function requestCost(runs: Run[], requestId: string): RequestCost {
  const cost: RequestCost = {
    usd: null,
    unpriced: 0,
    inputTokens: 0,
    cachedInputTokens: 0,
    outputTokens: 0,
    activeMs: 0,
    runs: 0,
  }
  for (const run of runs) {
    if (run.requestId !== requestId) continue
    cost.runs += 1
    cost.inputTokens += run.usage?.inputTokens ?? 0
    cost.cachedInputTokens += run.usage?.cachedInputTokens ?? 0
    cost.outputTokens += run.usage?.outputTokens ?? 0
    cost.activeMs += run.activeMs
    if (run.costEstimate) cost.usd = (cost.usd ?? 0) + run.costEstimate.usd
    else if (ENDED_STATUSES.has(run.status)) cost.unpriced += 1
  }
  return cost
}
/** An estimated amount in USD, to the hundredth of a cent. */
export const formatUsd = (usd: number) => '$' + usd.toFixed(4)
/** The words of an improvement point's enforcement kind. */
export const enforcementLabels: Record<EnforcementKind, string> = {
  registered: '등록 검사',
  harness_check: '하네스 검사',
  guidance: '지침 문장',
}
/** The enforcement a proposal plans: a registered check when it describes one, guidance otherwise. */
export const proposedEnforcement = (proposal: Pick<ReviewProposal, 'registeredCheck'>): EnforcementKind =>
  proposal.registeredCheck?.trim() ? 'registered' : 'guidance'
/** How a point is enforced: the kind it records, or for a point recorded without one, the kind its proposal plans. */
export const enforcementOf = (point: Pick<ImprovementPoint, 'enforcement' | 'proposal'>): EnforcementKind =>
  point.enforcement ?? proposedEnforcement(point.proposal)
/**
 * The profile proposals of a pattern review that wait for the administrator outside its batch: those for a cause
 * the review's evidence says guidance no longer answers that propose no registered check.
 */
export function awaitingAdministrator(review: Review): ReviewProposal[] {
  const required = review.evidence.pattern?.checkRequiredCauses ?? []
  if (!review.assessment || !required.length) return []
  // The first finding of an id names its cause.
  const causes = new Map(
    review.assessment.findings.toReversed().map((finding) => [finding.id, finding.cause])
  )
  return review.assessment.proposals.filter((proposal) => {
    const cause = causes.get(proposal.findingIds[0]!)
    return (
      proposal.target === 'profile' &&
      !!cause &&
      required.includes(cause) &&
      proposedEnforcement(proposal) === 'guidance'
    )
  })
}
