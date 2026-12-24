import { afterEach, describe, expect, it, vi } from 'vitest'
import { language, languageTag, preferredLanguage, say, setLanguage, t } from './language.js'
import { formatTime, label, probeOutcome } from './display.js'

afterEach(async () => {
  vi.unstubAllGlobals()
  await setLanguage('ko')
})

/** A browser with these languages and this earlier choice. */
function browser(languages: string[], chosen: string | null = null) {
  vi.stubGlobal('navigator', { languages })
  vi.stubGlobal('localStorage', { getItem: () => chosen, setItem: () => {} })
}

describe('the console language', () => {
  it('is the member’s earlier choice, else the first browser language the console has, else English', () => {
    browser(['ko-KR', 'en-US'])
    expect(preferredLanguage()).toBe('ko')
    browser(['fr-FR', 'en-GB', 'ko'])
    expect(preferredLanguage()).toBe('en')
    browser(['fr-FR'])
    expect(preferredLanguage()).toBe('en')
    browser(['ko-KR'], 'en')
    expect(preferredLanguage()).toBe('en')
    browser(['ko-KR'], 'removed-language')
    expect(preferredLanguage()).toBe('ko')
  })

  it('still finds a language in a browser that refuses storage', () => {
    vi.stubGlobal('navigator', { languages: ['ko'] })
    vi.stubGlobal('localStorage', {
      getItem: () => {
        throw new Error('denied')
      },
    })
    expect(preferredLanguage()).toBe('ko')
  })

  it('shows a fixed text with its values in Korean and in English', async () => {
    const text = () => t`최대 ${3}회 수정·검사`
    expect(text()).toBe('최대 3회 수정·검사')
    await setLanguage('en')
    expect(language()).toBe('en')
    expect(languageTag()).toBe('en-US')
    expect(text()).toBe('Up to 3 change-and-check rounds')
    expect(t`현재 차이 ${1}개`).toBe('Current diff: 1 file')
    expect(t`현재 차이 ${2}개`).toBe('Current diff: 2 files')
    await setLanguage('ko')
    expect(text()).toBe('최대 3회 수정·검사')
  })

  it('names one Korean word by the state it stands for', async () => {
    expect([label('queued'), label('waiting'), label('pending')]).toEqual(['대기', '대기', '대기'])
    await setLanguage('en')
    expect([label('queued'), label('waiting'), label('pending')]).toEqual(['Queued', 'Waiting', 'Pending'])
    expect(label('a-state-without-a-name')).toBe('a-state-without-a-name')
    expect(label(null)).toBe('Unknown')
    expect(probeOutcome({ status: 'passed', exitCode: 0 })).toBe('Passed (exit 0)')
    expect(formatTime(Date.UTC(2026, 0, 15, 12))).toContain('Jan')
  })
})

describe('a text the API supplied', () => {
  it('stays as recorded in Korean', () => {
    expect(say('로그인이 필요합니다.')).toBe('로그인이 필요합니다.')
  })

  it('is shown in English with the values it carries', async () => {
    await setLanguage('en')
    expect(say('로그인이 필요합니다.')).toBe('You need to sign in.')
    expect(say('자격 승인 1건으로 필요 승인 2건이 모이지 않았습니다.')).toBe(
      'There is 1 qualified approval of the 2 needed.'
    )
    // A value may itself be a supplied text, and a text may be several joined into one.
    expect(say('계획 작업이 5분 동안 출력 없이 멈춰 중단했습니다.')).toBe(
      'Planning was stopped after 5 min without output.'
    )
    expect(say('코드 수정 · 3회차')).toBe('Code change · round 3')
    expect(say('4관점 리뷰 · 승인 1/2')).toBe('Four-perspective review · approvals 1/2')
    expect(say('src/a.ts은 허용 경로가 아닙니다. 업무 중요도가 low로 확인되지 않았습니다.')).toBe(
      'src/a.ts is not an allowed path. Business importance was not confirmed as low.'
    )
    // The value that ends the first text has no full stop before the next one.
    expect(
      say(
        '필수 인계·검사 또는 작업 결과가 미완료입니다: run-1 온톨로지 꺼짐: 온톨로지에 의존하는 판단은 미확인입니다.'
      )
    ).toBe(
      "A required handoff or check, or the work's result, is incomplete: run-1 Ontology off: judgments that depend on the ontology are unknown."
    )
    // The console's button and the server's record share one Korean text.
    expect([t`패턴 리뷰 시작`, say('패턴 리뷰 시작')]).toEqual([
      'Start the pattern review',
      'Pattern review started',
    ])
  })

  it('keeps what a person or an agent wrote, whole', async () => {
    await setLanguage('en')
    const written = '주문 목록에 배송 상태를 더했습니다. 로그인이 필요합니다.'
    expect(say(written)).toBe(written)
    expect(say('사람이 10분')).toBe('사람이 10분')
    expect(
      say(
        '업무 시나리오 주문-취소의 평가 프로브가 기대 결과를 확인하지 못했습니다: 변경 전 통과, 변경 후 실패'
      )
    ).toBe(
      'The evaluation probe of business scenario 주문-취소 did not confirm the expected outcome: Passed before the change, failed after it'
    )
    expect(say('constructor')).toBe('constructor')
    expect(say(null)).toBeNull()
  })
})
