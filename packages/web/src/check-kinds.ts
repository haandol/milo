import type { DevelopmentCheck, VerificationStrength } from '@milo/core'
import { t } from './language'

const sameCommand = (a: readonly string[], b: readonly string[]) =>
  a.length === b.length && a.every((part, index) => part === b[index])

/**
 * The checks an administrator entered, each with the kind of the current profile's check that runs the same
 * command, so editing a profile does not drop the kinds its repository definition declared. A check whose
 * command is new or changed declares none.
 */
export function withCurrentKinds(
  entered: DevelopmentCheck[],
  current: readonly DevelopmentCheck[] = []
): DevelopmentCheck[] {
  return entered.map((check) => {
    const kind = current.find((known) => known.kind && sameCommand(known.command, check.command))?.kind
    return kind ? { ...check, kind } : check
  })
}

/**
 * What a verification strength that lacks a static check or a test does to a review tier: once a check declares
 * a kind, the verification perspective is not low; while none declares one, it is shown only. `judged` words it
 * for a tier judgment, which may have fixed it before declarations were recorded; empty when nothing is missing.
 */
export function strengthEffect(strength: VerificationStrength, judged = false): string {
  if (!strength.missing.length) return ''
  if (strength.declared === true) {
    return judged
      ? t`검사 종류를 선언한 프로젝트라 검증 근거 관점이 low가 아닙니다.`
      : t`검사 종류를 선언했으므로 이 프로젝트의 변경은 검증 근거 관점이 low가 아닙니다.`
  }
  if (strength.declared === false) {
    return judged
      ? t`종류를 선언한 검사가 없어 이 표시는 리뷰 등급을 바꾸지 않습니다.`
      : t`종류를 선언한 검사가 없어 리뷰 등급은 바뀌지 않습니다. 종류를 하나라도 선언하면 검증 근거 관점이 low가 아니게 됩니다.`
  }
  return judged ? t`이 표시는 리뷰 등급을 바꾸지 않습니다.` : ''
}
