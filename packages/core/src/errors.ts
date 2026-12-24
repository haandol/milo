export type ErrorCode =
  | 'unauthenticated'
  | 'forbidden'
  | 'not_found'
  | 'conflict'
  | 'invalid_input'
  | 'not_ready'
  | 'budget_exhausted'
  | 'provider_unavailable'
  | 'provider_denied'
  | 'outcome_unknown'
  | 'tool_unavailable'
  | 'cancelled'
  | 'internal_error'

const messages: Record<ErrorCode, string> = {
  unauthenticated: '로그인이 필요합니다.',
  forbidden: '이 작업을 수행할 현재 권한이 없습니다.',
  not_found: '요청한 항목을 찾을 수 없습니다.',
  conflict: '검토한 이후 내용이 변경되었습니다. 현재 개정을 확인해 주세요.',
  invalid_input: '입력 형식이나 범위를 확인해 주세요.',
  not_ready: '필요한 준비 또는 확인이 완료되지 않았습니다.',
  budget_exhausted: '이 실행의 시간 또는 반복 한도를 모두 사용했습니다.',
  provider_unavailable: '외부 서비스의 결과를 확인할 수 없습니다.',
  provider_denied: '외부 서비스 접근 권한을 확인해 주세요.',
  outcome_unknown: '외부 동작의 실제 결과를 확인하고 있습니다. 같은 쓰기를 반복하지 않습니다.',
  tool_unavailable: '필요한 실행 도구 또는 인증 설정을 확인해 주세요.',
  cancelled: '실행이 중단되었습니다.',
  internal_error: '작업을 완료하지 못했습니다. 저장된 상태를 확인해 주세요.',
}

/** Public failures carry fixed categories, never provider payloads or credentials. */
export class DomainError extends Error {
  readonly code: ErrorCode
  constructor(code: ErrorCode) {
    super(messages[code])
    this.name = 'DomainError'
    this.code = code
  }
}

export function invariant(condition: unknown, code: ErrorCode = 'invalid_input'): asserts condition {
  if (!condition) throw new DomainError(code)
}
