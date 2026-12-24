import { verificationStrength } from '@milo/core'
import { describe, expect, it } from 'vitest'
import { strengthEffect, withCurrentKinds } from './check-kinds.js'

describe('the checks of a profile revision', () => {
  it('keeps the kind of each current check whose command is unchanged', () => {
    const current = [
      { name: 'unit', command: ['npm', 'test'], kind: 'test' as const },
      { name: 'lint', command: ['npm', 'run', 'lint'], kind: 'lint' as const },
      { name: 'plain', command: ['node', 'check.mjs'] },
    ]
    expect(
      withCurrentKinds(
        [
          { name: '검사 1', command: ['npm', 'test'] },
          { name: '검사 2', command: ['npm', 'run', 'lint', '--fix'] },
          { name: '검사 3', command: ['node', 'check.mjs'] },
        ],
        current
      )
    ).toEqual([
      { name: '검사 1', command: ['npm', 'test'], kind: 'test' },
      { name: '검사 2', command: ['npm', 'run', 'lint', '--fix'] },
      { name: '검사 3', command: ['node', 'check.mjs'] },
    ])
    expect(withCurrentKinds([{ name: '검사 1', command: ['npm', 'test'] }])).toEqual([
      { name: '검사 1', command: ['npm', 'test'] },
    ])
  })
})

describe('what a verification strength does to a review tier', () => {
  it('refuses low once a check declares a kind, other included, and a static check or a test is missing', () => {
    const lintOnly = verificationStrength([{ kind: 'lint' }, {}])
    expect(lintOnly).toEqual({ kinds: ['lint', 'other'], missing: ['test'], declared: true })
    expect(strengthEffect(lintOnly, true)).toBe(
      '검사 종류를 선언한 프로젝트라 검증 근거 관점이 low가 아닙니다.'
    )
    expect(strengthEffect(lintOnly)).toContain('low가 아닙니다')
    const other = verificationStrength([{ kind: 'other' }])
    expect(other.declared).toBe(true)
    expect(strengthEffect(other, true)).toBe('검사 종류를 선언한 프로젝트라 검증 근거 관점이 low가 아닙니다.')
  })

  it('shows that no kind is declared and leaves the tier alone while none is', () => {
    const undeclared = verificationStrength([{}, {}])
    expect(undeclared).toEqual({ kinds: ['other'], missing: ['static', 'test'], declared: false })
    expect(strengthEffect(undeclared, true)).toBe(
      '종류를 선언한 검사가 없어 이 표시는 리뷰 등급을 바꾸지 않습니다.'
    )
    expect(strengthEffect(undeclared)).toContain('종류를 선언한 검사가 없어')
    // A judgment fixed before declarations were recorded changed no tier.
    expect(strengthEffect({ kinds: ['lint'], missing: ['test'] }, true)).toBe(
      '이 표시는 리뷰 등급을 바꾸지 않습니다.'
    )
  })

  it('says nothing when a static check and a test are both there', () => {
    expect(strengthEffect(verificationStrength([{ kind: 'type' }, { kind: 'test' }]), true)).toBe('')
  })
})
