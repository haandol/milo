import type { Pull } from './model.js'

/**
 * What Milo records about the current head's failing required CI or its integration, if anything: left to
 * people, or (`outcome_unknown`) waiting while Milo reads its own commit on the pull request back.
 */
export const headRecord = (pull: Pull, field: 'ciRepair' | 'landing') =>
  pull[field]?.headSha === pull.remote.headSha ? (pull[field] ?? null) : null

/** Whether the record waits for Milo's read-back of its own commit rather than for a person. */
export const readingBack = (record: { state: string } | null | undefined) =>
  record?.state === 'outcome_unknown'

/**
 * How a person's merge Milo observed stood against the tier's qualified approvals for the merged head. Null
 * for a merge Milo made or has not attributed; the console and the dashboard word those themselves.
 */
export function personMerge(pull: Pull): string | null {
  const merged = pull.mergedBy
  if (!merged || merged.by === 'milo') return null
  if (merged.required === null) return '사람 병합 · 현재 head의 등급 판정 없음'
  if (merged.approved === null) return `사람 병합 · 등급 승인 충족 여부 미확인 (필요 ${merged.required}명)`
  return `사람 병합 · 등급 승인 ${merged.approved >= merged.required ? '충족' : '미충족'} (자격 승인 ${merged.approved}/${merged.required})`
}
