/**
 * The texts the API and packages/core supply in English, by their Korean text. A value the text carries is `{0}`,
 * `{1}`, … in order; the texts are grouped by the server file that writes them.
 */
export const supplied: Record<string, string> = {
  // cmd/api/bootstrap.go
  운영자: 'Operator',

  // api/auth/identity.go
  '설치 에이전트': 'Installation agent',

  // api/features/delivery/handler/delivery_support.go
  '대상 브랜치 통합': 'Target branch integration',
  '충돌 해결': 'Conflict resolution',
  'CI 수정': 'CI fix',
  '수동 검토가 필요한 변경입니다.': 'This change needs manual review.',
  '부트스트랩 변경입니다. 이 프로젝트의 활성 프로파일에 등록 개발 검사가 없어 Draft PR로만 게시했습니다. 리뷰 등급과 Milo 병합 대상이 아니며 사람이 검토·병합합니다. 이 PR이 들여온 검사는 병합 뒤 기준선과 프로파일 활성화를 거쳐야 등록 검사가 됩니다.':
    "This is a bootstrap change. The project's active profile has no registered development check, so it was published only as a Draft PR. It gets no review tier and Milo does not merge it; a person reviews and merges it. The checks this PR brings in become registered checks only after the merge, through a baseline and a profile activation.",
  '관리자가 사람이 다시 쓴 PR로 확정했습니다. Milo가 게시하거나 검사한 head가 없습니다.':
    'An administrator settled this as a PR a person rewrote. There is no head that Milo published or checked.',
  '관리자가 반영(커밋 특정 불가)으로 확정했습니다. 이 전달의 변경은 PR에 있지만 Milo가 기록한 head가 없습니다.':
    'An administrator settled this as applied (commit not identified). The change of this delivery is on the PR, but Milo recorded no head for it.',
  '사람의 PR로 남은 개선 묶음 PR이 열려 있어 게시를 기다립니다':
    "Publication waits because an improvement batch PR left as a person's PR is open",
  '끝난 개선 묶음의 PR이 열려 있어 게시를 기다립니다':
    'Publication waits because the PR of an ended improvement batch is open',

  // api/features/delivery/handler/landing/landing.go
  'Milo 커밋의 결과를 확인하고 있어': 'Milo is confirming the result of its own commit;',
  '요청 한도를 모두 써서 실패한 필수 CI를 사람에게 남깁니다.':
    'The request used up its limits, so the failed required CI is left to a person.',
  '수정 라운드에서 실행 격리를 벗어난 쓰기가 감지되어 이 head의 통합과 CI 수정을 사람에게 남깁니다. 수동 검토가 필요합니다.':
    "A write that escaped the execution isolation was detected in the fix round, so this head's integration and CI fix are left to a person. Manual review is needed.",
  '작업 지침 템플릿 오류로 CI 수정 라운드를 시작하지 않아 사람에게 남깁니다.':
    'The work instruction template has an error, so the CI fix round did not start and is left to a person.',
  '작업 지침 템플릿 오류로 충돌 해결 라운드를 시작하지 않아 대상 브랜치 통합을 사람에게 남깁니다.':
    'The work instruction template has an error, so the conflict resolution round did not start and the target branch integration is left to a person.',
  '같은 head에서 결과가 엇갈린 흔들리는 필수 CI가 실패해 수정 라운드를 열지 않고 사람에게 남깁니다. 다시 실행하거나 고쳐야 합니다.':
    'A flaky required CI, whose results differ on the same head, failed. No fix round is opened and it is left to a person, who must rerun or fix it.',
  '{0} 대상 브랜치 통합을 기다립니다.': '{0} The target branch integration waits.',
  '사람 커밋이 있어 대상 브랜치 통합을 사람에게 남깁니다.':
    "The PR has a person's commit, so the target branch integration is left to a person.",
  '요청 한도를 모두 써서 대상 브랜치 통합을 기다립니다.':
    'The request used up its limits, so the target branch integration waits.',
  '읽을 수 없는 파일 변경이 있어 대상 브랜치 통합을 사람에게 남깁니다.':
    'There are file changes that cannot be read, so the target branch integration is left to a person.',
  'PR에 옮길 변경이 없어 대상 브랜치 통합을 사람에게 남깁니다.':
    'There is no change to move onto the PR, so the target branch integration is left to a person.',
  '바이너리 파일이 충돌해 대상 브랜치 통합을 사람에게 남깁니다.':
    'Binary files conflict, so the target branch integration is left to a person.',
  '{0} 실패한 필수 CI의 수정을 기다립니다.': '{0} The fix of the failed required CI waits.',
  '사람 커밋이 있어 실패한 필수 CI의 수정을 사람에게 남깁니다.':
    "The PR has a person's commit, so fixing the failed required CI is left to a person.",
  'CI 수정 라운드를 마치지 못해 사람에게 남깁니다.':
    'The CI fix round could not finish and is left to a person.',
  'CI 수정 라운드가 바꾼 것이 없어 사람에게 남깁니다.':
    'The CI fix round changed nothing, so it is left to a person.',
  'CI 수정 결과가 등록 검사를 통과하지 못해 사람에게 남깁니다.':
    'The CI fix did not pass the registered checks, so it is left to a person.',
  '{0} 다시 보내지 않습니다.': '{0} It is not sent again.',
  'CI 수정 결과를 PR에 게시하지 못해 사람에게 남깁니다.':
    'The CI fix could not be published on the PR and is left to a person.',
  '충돌 해결 결과가 등록 검사를 통과하지 못했습니다.':
    'The conflict resolution did not pass the registered checks.',
  '충돌 표시가 남아 통합하지 않았습니다.': 'Conflict markers remain, so nothing was integrated.',

  // api/features/delivery/handler/landing/pull_tasks.go
  '필수 CI 실패 수정': 'Fix failed required CI',
  '대상 브랜치 통합 충돌 해결': 'Resolve target branch integration conflicts',

  // api/features/delivery/handler/publication.go
  '팩토리 개선 요청': 'Factory improvement request',
  '프로젝트 ADR·하네스 기준선 준비': "Prepare the project's ADR and harness baseline",

  // api/features/delivery/handler/pull_ends.go
  '{0}. 그 PR이 닫히거나 병합되면 게시합니다.': '{0}. It is published once that PR is closed or merged.',

  // api/features/delivery/handler/pull_work.go
  '티켓이 작업 상태 밖에 있어 요청이 보류 중입니다. 보류가 풀릴 때까지 Milo는 이 PR을 병합하거나 대상 브랜치를 통합하지 않고, 필수 CI를 다시 실행하거나 수정하지 않습니다. 사람은 직접 병합할 수 있습니다.':
    'The ticket is outside its working states, so the request is on hold. Until the hold is released, Milo does not merge this PR or integrate the target branch, and does not rerun or fix required CI. A person can merge it directly.',
  '티켓의 리뷰됨 라벨이 떼어져 티켓을 다시 리뷰하고 있습니다. 리뷰가 끝날 때까지 Milo는 이 PR에 변경을 게시하거나 병합하지 않고, 대상 브랜치를 통합하거나 필수 CI를 다시 실행·수정하지 않습니다. 사람은 직접 병합할 수 있습니다.':
    "The ticket's reviewed label was removed, so the ticket is being reviewed again. Until the review ends, Milo publishes no change to this PR and does not merge it, integrate the target branch, or rerun or fix required CI. A person can merge it directly.",
  '요청이 취소되었거나, 새 입력 개정·재분석·분해·결정이나 확인 대기로 이 PR을 만든 분석이 더 이상 요청의 현재 분석이 아니어서, Milo가 대상 브랜치 통합과 필수 CI 재실행·수정을 하지 않습니다.':
    "The request was cancelled, or a new input revision, reanalysis, split, decision or pending confirmation means the analysis behind this PR is no longer the request's current one, so Milo does not integrate the target branch or rerun or fix required CI.",

  // api/features/delivery/handler/settlement.go
  '관리자가 PR 전달을 미반영으로 확정했습니다. 다시 전달할 수 있습니다.':
    'An administrator settled the PR delivery as not applied. It can be delivered again.',

  // api/features/factory-loop/domain/evolution_rules.go
  '일회성·원인 미확인 지적은 반복 수에 넣지 않습니다.':
    'Findings that are incidental or of unknown cause are not counted as repeats.',
  '업무 의미 원인은 요청 단위 리뷰에서 각 소유자의 확인을 기다립니다.':
    "Causes about business meaning wait for each owner's confirmation in the review of the request.",
  '평가 부정확 지적은 관리자의 평가 사례 검토로 보냅니다.':
    "Inaccurate evaluation findings go to an administrator's review of evaluation cases.",
  '진행 중이거나 개선 묶음을 기다리는 패턴 리뷰가 이미 묶은 지적입니다.':
    'A pattern review that is running or waiting for an improvement batch already includes this finding.',
  '진행 중이거나 활성화한 개선 묶음이 이미 묶은 지적입니다.':
    'An improvement batch that is running or activated already includes this finding.',
  '기계적으로 확인할 수 없어 관리자 확인을 기다리는 개선점의 지적입니다.':
    'This finding belongs to an improvement that cannot be checked mechanically and waits for an administrator.',

  // api/features/factory-loop/domain/improvement_batches.go
  '개선 묶음이 바꾼 정의는 그 묶음의 벤치마크 비교를 거쳐 개선 묶음으로만 활성화할 수 있습니다. 병합한 정의가 비교한 정의와 다르면 묶음을 다시 비교해야 합니다.':
    'A definition an improvement batch changed can be activated only as that batch, after its benchmark comparison. If the merged definition differs from the compared one, the batch must be compared again.',

  // api/features/factory-loop/domain/improvement_enforcement.go
  '등록 검사': 'Registered check',
  '하네스 검사': 'Harness check',
  '지침 문장': 'Guidance sentence',
  '개선점 {0}의 원인은 지침 문장으로 고친 뒤 다시 나와 등록 검사나 하네스 검사로 막아야 합니다.':
    'The cause of improvement {0} came back after guidance addressed it, so a registered check or a harness check must prevent it.',

  // api/features/factory-loop/domain/improvement_requests.go
  '팩토리 개선 요청 · 개선점 {0}개': 'Factory improvement request · improvements: {0}',
  '벤치마크 비교가 고정 사례를 현재 정의와 바뀐 정의로 재실행해 판정합니다.':
    'The benchmark comparison judges by rerunning the fixed cases with the current and the changed definition.',
  '실패 원인 {0}이 다시 나오지 않는다': 'Failure cause {0} does not appear again',
  '근거 요청 {0}의 고정 사례': 'Fixed cases of the supporting requests {0}',
  '바뀐 정의로 재실행한 근거 요청의 사례가 통과한다':
    'The cases of the supporting requests pass when rerun with the changed definition',
  '팩토리 개선은 업무 모델을 바꾸지 않습니다.': 'A factory improvement does not change the business model.',
  '반복된 실패 원인을 줄이도록 팩토리 정의·하네스 지침·검사를 고칩니다.':
    'Fix the factory definition, harness guidance and checks to reduce repeated causes of failure.',
  '벤치마크 비교': 'Benchmark comparison',
  '팩토리 정의·하네스 지침·등록 검사가 실행하는 기계적 검사':
    'Mechanical checks run by the factory definition, harness guidance and registered checks',
  '외부 CI 정의를 바꿀 수 없습니다: {0}': 'The external CI definition cannot be changed: {0}',
  '팩토리 마일로 루프 정의를 바꿀 수 없습니다: {0}':
    'The factory Milo loop definition cannot be changed: {0}',
  '팩토리 정의·하네스 지침·등록 검사가 실행하는 파일만 바꿀 수 있습니다: {0}':
    'Only the factory definition, harness guidance and files that registered checks run can be changed: {0}',
  '{0}이 올바른 팩토리 정의가 아닙니다.': '{0} is not a valid factory definition.',
  '실행 한도를 바꿀 수 없습니다.': 'Run limits cannot be changed.',
  '필수 외부 CI를 바꿀 수 없습니다.': 'Required external CI cannot be changed.',
  '동시 실행과 운영 설정을 바꿀 수 없습니다.': 'Concurrency and operating settings cannot be changed.',
  '에이전트 한도를 바꿀 수 없습니다.': 'Agent limits cannot be changed.',
  '{0}의 {1} 설정은 개선이 바꿀 수 없습니다.': 'An improvement cannot change the {1} setting of {0}.',
  '개선이 바꿀 수 없는 파일 변경: {0}': 'Changed files an improvement cannot change: {0}',
  '하네스 지침 파일 삭제: {0}': 'Deleted harness guidance files: {0}',
  '등록 검사가 실행하는 파일 삭제: {0}': 'Deleted files that registered checks run: {0}',
  '지침 문장을 지웠습니다: {0}': 'Removed guidance sentences: {0}',
  '등록 검사가 실행하는 파일을 바꿨습니다: {0}': 'Changed files that registered checks run: {0}',

  // api/features/factory-loop/handler/benchmarks.go
  '비교 한도가 소진되어 남은 사례는 미확인입니다.':
    "The comparison's limits ran out, so the remaining cases are unknown.",
  '두 쪽 재실행의 모델·도구 버전이 다른 사례가 있어 그 사례는 미확인입니다.':
    'Some cases were rerun with different model or tool versions on the two sides, so they are unknown.',
  '개선 묶음 PR 없이 만든 후보는 활성화할 수 없습니다.':
    'A candidate made without an improvement batch PR cannot be activated.',
  '끝난 개선 묶음의 후보는 활성화할 수 없습니다.':
    'The candidate of an ended improvement batch cannot be activated.',
  '벤치마크 비교가 없습니다.': 'There is no benchmark comparison.',
  '벤치마크 비교가 진행 중입니다.': 'The benchmark comparison is running.',
  '결과가 불명확한 개선 묶음 게시가 있어 활성화할 수 없습니다. 다음 조회나 관리자의 결과 확정으로 그 게시를 정리하거나, 번들을 거절하고 묶음을 끝내야 합니다.':
    "It cannot be activated because a publication of the improvement batch has an unclear outcome. Settle that publication with the next read or an administrator's settlement, or reject the bundle and end the batch.",
  '벤치마크 비교를 마치지 못했습니다.': 'The benchmark comparison could not finish.',
  '비교한 현재 프로파일이 지금의 활성 프로파일이 아닙니다.':
    'The current profile that was compared is no longer the active one.',
  '비교한 사례가 개선 묶음이 고정한 사례와 다릅니다.':
    'The compared cases differ from the ones the improvement batch fixed.',
  '효과 미확인 표시를 확인해야 활성화할 수 있습니다.':
    'It can be activated only after the unknown effect is acknowledged.',
  '개선 묶음 PR이 아직 병합되지 않았습니다.': 'The improvement batch PR is not merged yet.',
  '병합한 정의가 비교한 개정과 다릅니다. 다시 비교해야 합니다.':
    'The merged definition differs from the compared revision. It must be compared again.',

  // api/features/factory-loop/handler/evolution_activation.go
  '검토한 사람이 거절했습니다.': 'The person who reviewed it rejected it.',

  // api/features/factory-loop/handler/evolution_bundles.go
  '{0} · 리뷰 개정': '{0} · review revision',

  // api/features/factory-loop/handler/factory_loop_definitions.go
  '정의에 비밀처럼 보이는 값이 있습니다.': 'The definition has a value that looks like a secret.',
  '정의에 프로젝트 비밀이 있습니다.': 'The definition has a secret of the project.',

  // api/features/factory-loop/handler/improvement_comparison.go
  '개선점 {0}을 뺀 묶음으로 다시 비교합니다.': 'Comparing again with a batch without improvement {0}.',

  // api/features/factory-loop/handler/improvement_evaluation.go
  '빌드한 {0}가 올바른 정의가 아닙니다: {1}': 'The built {0} is not a valid definition: {1}',

  // api/features/factory-loop/handler/improvements.go
  '다른 정의로 다시 비교해 이 묶음을 대신합니다.':
    'A new comparison with another definition replaces this batch.',
  '정의 비교가 끝나지 않았습니다.': 'The definition comparison is not finished.',
  '다시 빌드한 정의로 비교합니다.': 'Comparing with the rebuilt definition.',
  '개선 요청의 활성 시간 한도를 다 써서 비교하지 못했습니다.':
    'The improvement request used up its active time limit, so it was not compared.',
  '정의 비교를 마치지 못했습니다.': 'The definition comparison could not finish.',
  '평가가 통과하지 않았고 남은 한도가 없습니다.': 'The evaluation did not pass and no limit remains.',
  '평가를 마치지 못했습니다.': 'The evaluation could not finish.',
  '개선 묶음 PR이 병합되지 않고 닫혔습니다.': 'The improvement batch PR was closed without merging.',
  '기준선이 바뀌어 이 개선 묶음을 게시할 수 없습니다. 묶은 지적은 다음 패턴 리뷰에서 다시 셉니다.':
    'The baseline changed, so this improvement batch cannot be published. Its findings are counted again in the next pattern review.',

  // api/features/factory-loop/handler/pattern_periods.go
  '리뷰를 시작하지 못했습니다.': 'The review could not start.',

  // api/features/observability/handler/dashboard.go
  접수: 'Intake',
  '요청 분석': 'Analysis',
  '결정 확인': 'Decision',
  계획: 'Plan',
  '코드 수정': 'Code change',
  '개발 검사': 'Dev checks',
  '독립 평가': 'Evaluation',
  'PR 전달': 'PR delivery',
  '리뷰 등급': 'Review tier',
  '사람 승인': 'Approval',
  '바로 병합': 'Direct merge',
  병합: 'Merge',
  '기준선 준비': 'Baseline preparation',
  '온톨로지 준비': 'Ontology preparation',
  '작업을 대기열에 넣었습니다': 'Queued the work',
  '작업을 마쳤습니다': 'Finished the work',
  '수정 라운드 결과를 기록했습니다': "Recorded a change round's result",
  'PR을 전달했습니다': 'Delivered the PR',
  '리뷰 등급을 정했습니다': 'Decided the review tier',
  '사람이 리뷰 등급을 올렸습니다': 'A person raised the review tier',
  '리뷰 등급 상향을 철회했습니다': 'Withdrew the raised review tier',
  '병합 조건을 확인했습니다': 'Checked the merge conditions',
  '원격 쓰기를 접수했습니다': 'Accepted a remote write',
  '요청을 접수했습니다': 'Received the request',
  'ADR 결정을 확인했습니다': 'Confirmed the ADR decision',
  '등급 기준을 활성화했습니다': 'Activated the tier rubric',
  '패턴 리뷰를 시작했습니다': 'Started a pattern review',
  '벤치마크 비교를 시작했습니다': 'Started a benchmark comparison',
  '벤치마크 재실행을 대기열에 넣었습니다': 'Queued a benchmark rerun',
  '작업을 취소했습니다': 'Cancelled the work',
  '작업을 다시 시작했습니다': 'Restarted the work',
  '작업 결과를 기록했습니다': "Recorded the work's result",
  '추가 확인에 답했습니다': 'Answered the clarification',
  '요청의 의미가 바뀌었습니다': "The request's meaning changed",
  '요청의 전제가 바뀌었습니다': "The request's premises changed",
  'ADR 결정을 고쳤습니다': 'Edited the ADR decision',
  'ADR 결정들을 확인했습니다': 'Confirmed the ADR decisions',
  '외부 이벤트를 받았습니다': 'Received an external event',
  '피드백을 기록했습니다': 'Recorded feedback',
  '기준 문서를 채택했습니다': 'Adopted the baseline',
  '개정을 제안했습니다': 'Proposed a revision',
  '개정을 확인했습니다': 'Confirmed a revision',
  '개정을 거절했습니다': 'Rejected a revision',
  '개정을 채택했습니다': 'Adopted a revision',
  '평가 사례를 보관했습니다': 'Archived an evaluation case',
  '리뷰 처리 방식을 바꿨습니다': 'Changed the review processing mode',
  '프로젝트를 연결했습니다': 'Connected the project',
  '프로젝트 설정을 바꿨습니다': 'Changed the project settings',
  '프로젝트를 다시 연결했습니다': 'Reconnected the project',
  '실행 프로필을 만들었습니다': 'Created a profile',
  '실행 프로필을 활성화했습니다': 'Activated a profile',
  '구성원 역할을 바꿨습니다': "Changed a member's role",
  '리뷰어를 등록했습니다': 'Registered a reviewer',
  '리뷰어를 해제했습니다': 'Unlinked a reviewer',
  '기준 문서 PR을 기록했습니다': 'Recorded the baseline PR',
  '기준 문서를 갱신했습니다': 'Renewed the baseline',
  '브랜치의 다른 커밋을 포함해 기준 문서를 갱신했습니다':
    'Renewed the baseline, including other commits on the branch',
  '제어 작업을 대기열에 넣었습니다': 'Queued control work',
  '이벤트 연결을 만들었습니다': 'Created an event connection',
  '티켓 상태 반영 설정을 바꿨습니다': 'Changed the ticket write-back setting',
  '요청을 하위 작업으로 나눴습니다': 'Split the request into subtasks',
  '범위 밖 작업을 발견해 요청으로 만들었습니다': 'Found work outside the request and made it a request',
  '발견한 작업이 이미 열린 요청과 같아 새 요청을 만들지 않았습니다':
    'The work found matches an open request, so no new one was made',
  '하위 작업이 모두 끝나 요청을 마쳤습니다': 'All subtasks ended, so the request is done',
  '대상 브랜치를 PR에 통합했습니다': 'Integrated the target branch into the PR',
  '실패한 필수 CI를 다시 실행했습니다': 'Reran the failed required CI',
  '외부 이벤트를 확인했습니다': 'Checked external events',
  '등급 예시를 표시했습니다': 'Marked a tier example',
  '판정 등급의 반례 후보를 기록했습니다': 'Recorded a counterexample candidate for a judged tier',
  '등급 기준 초안을 만들었습니다': 'Made a tier rubric draft',
  '등급 기준을 검증했습니다': 'Validated the tier rubric',
  '등급 기준을 멈췄습니다': 'Paused the tier rubric',
  '검증에서 과소 등급이 기록되어 등급 기준을 멈췄습니다':
    'Paused the tier rubric because validation recorded a too-low tier',
  '등급 기준을 보관했습니다': 'Archived the tier rubric',
  '개정 안의 ADR 결정을 확인했습니다': 'Confirmed the ADR decision in a revision',
  '개정 재작업을 기록했습니다': 'Recorded rework of a revision',
  '원본 티켓이 작업 상태 밖으로 옮겨져 요청을 보류했습니다':
    'The source ticket left its working states, so the request was put on hold',
  '원본 티켓이 돌아와 요청의 보류를 풀었습니다':
    "The source ticket came back, so the request's hold was released",
  '원본 티켓이 종료 상태가 되어 요청을 멈췄습니다':
    'The source ticket reached a terminal state, so the request was stopped',
  '인프라 실패로 작업을 다시 시도하도록 예약했습니다': 'Scheduled a retry after an infrastructure failure',
  'CloudWatch 지표를 조회할 수 없습니다.': 'CloudWatch metrics cannot be read.',
  '병합 완료': 'Merged',
  '개선 비교 재실행': 'Improvement comparison rerun',
  '패턴 리뷰': 'Pattern review',
  '범위 밖 변경 · 결정 확인 대기': 'Out-of-scope change · waiting for decision confirmation',
  'ADR 결정 초안 작성': 'Drafting the ADR decision',
  'PR 게시': 'Publishing the PR',
  '작업자 대기': 'Waiting for a worker',
  '사용자 확인 대기': 'Waiting for the user',
  '하위 작업 {0}/{1} 끝남': 'Subtasks {0}/{1} done',
  '티켓 리뷰 대기': 'Waiting for ticket review',
  '분석 대기': 'Waiting for analysis',
  '추가 확인 답변 대기': 'Waiting for the clarification answer',
  '티켓 보완 대기': 'Waiting for ticket additions',
  'ADR 결정 확인 대기': 'Waiting for ADR confirmation',
  '코드 수정 대기': 'Waiting for the code change',
  '선행 하위 작업이 취소되어 담당자 확인 대기':
    'A prerequisite subtask was cancelled; waiting for the requirement owner',
  '선행 하위 작업 대기': 'Waiting for a prerequisite subtask',
  'PR 전달 대기': 'Waiting for PR delivery',
  '실행 중단': 'Run stopped',
  '새 head 재검사': 'Rechecking the new head',
  '4관점 리뷰': 'Four-perspective review',
  '초안 PR · 사람 확인 필요': 'Draft PR · needs a person',
  '리뷰 등급 판정 대기': 'Waiting for the review tier',
  'low · 바로 병합 조건 확인': 'low · checking direct merge conditions',
  '병합 대기열': 'Merge queue',
  '{0} · 승인 {1}/{2}': '{0} · approvals {1}/{2}',

  // api/features/profile/domain/factory_definition.go
  '정의 파일을 텍스트로 읽을 수 없습니다.': 'The definition file cannot be read as text.',

  // api/features/profile/domain/prompt_template.go
  '본문 템플릿이 정의되지 않은 변수를 씁니다. `issue`의 필드와 `attempt`만 쓸 수 있습니다.':
    'The body template uses an undefined variable. Only the fields of `issue` and `attempt` can be used.',
  '본문 템플릿 구문이 올바르지 않거나 지원하지 않는 태그·필터를 씁니다.':
    "The body template's syntax is wrong, or it uses an unsupported tag or filter.",

  // api/features/profile/handler/baselines.go
  '관리자가 검토한 초기화 변경에 포함된 파일입니다.':
    'This file is part of the initialization change an administrator reviewed.',

  // api/features/profile/handler/factory_definitions.go
  '활성 워크플로우가 참조하는 기준선이 현재 기준 브랜치와 맞지 않아 워크플로우 호환을 확인할 수 없습니다. 참조를 갱신한 프로파일 개정이 필요합니다.':
    'The baseline the active workflow refers to does not match the current base branch, so workflow compatibility cannot be confirmed. A profile revision with updated references is needed.',
  '프로파일 검증을 통과하지 못했습니다 ({0}).': 'It did not pass profile validation ({0}).',
  '프로파일 후보 {0}: {1}': 'Profile candidate {0}: {1}',
  '활성 워크플로우가 이 정의의 검사와 맞지 않습니다 ({0}).':
    'The active workflow does not match the checks of this definition ({0}).',

  // api/features/profile/handler/factory_drafts.go
  '비밀로 보이는 값이 있습니다. 비밀은 연결 입력으로만 넘깁니다.':
    'There is a value that looks like a secret. Pass secrets only as connection inputs.',
  '팩토리 정의 초안을 받지 않았습니다. {0}': 'The factory definition draft was not accepted. {0}',

  // api/features/profile/handler/factory_verification.go
  '팩토리 정의 초안을 기준선 커밋에서 검증하지 못해 팩토리 정의 후보가 없습니다. 기준선을 다시 준비해야 합니다.':
    'The factory definition draft could not be verified at the baseline commit, so there is no factory definition candidate. Prepare the baseline again.',
  '기준선 커밋의 MILO.md 검사를 확인한 결과가 없습니다. 기준선을 다시 준비해야 합니다.':
    'There is no result of checking MILO.md at the baseline commit. Prepare the baseline again.',
  '이 실행이 고정한 초안 개정을 찾을 수 없습니다.': 'The draft revision this run fixed was not found.',

  // api/features/profile/handler/profile_workflow.go
  '이 설치에는 확장을 등록하는 경로가 없어 확장을 참조하는 프로파일을 받지 않습니다.':
    'This installation has no way to register extensions, so it does not accept a profile that refers to one.',

  // api/features/projects/handler/approvals.go
  '승인한 결정 또는 선행 결정이 변경되었습니다.': 'The approved decision or a prerequisite decision changed.',

  // api/features/projects/handler/projects.go
  '기본 프로파일': 'Default profile',

  // api/features/requests/handler/decomposition.go
  'Milo 하위 작업 {0}/{1}: {2}': 'Milo subtask {0}/{1}: {2}',

  // api/features/requests/handler/meaning_reconfirmation.go
  '채택한 업무 모델이 이 요청의 분석·결정과 다른 업무 의미를 말합니다. 현재 모델로 다시 분석하고 다시 만든 결정을 검토해야 합니다.':
    "The adopted business model gives a different business meaning from this request's analysis and decisions. Analyze again with the current model and review the remade decisions.",
  '바뀐 업무 의미로 다시 검토해야 하는 결정입니다: {0}':
    'This decision must be reviewed again with the changed business meaning: {0}',

  // api/features/requests/handler/request_premises.go
  '같은 요청의 새 입력 개정이 있습니다. 이 개정의 분석으로는 실행하지 않으며 새 개정의 분석을 확인해야 합니다.':
    "The same request has a new input revision. This revision's analysis is not run; confirm the analysis of the new revision.",
  '분석한 뒤 대상 코드 버전이 바뀌었습니다. 현재 코드로 다시 분석해야 합니다.':
    'The target code version changed after the analysis. Analyze again with the current code.',
  '분석한 뒤 다른 기준선이 채택되었습니다. 현재 기준선으로 다시 분석해야 합니다.':
    'Another baseline was adopted after the analysis. Analyze again with the current baseline.',
  '분석한 뒤 온톨로지 사용 설정이 바뀌었습니다. 현재 설정으로 다시 분석해야 합니다.':
    'The ontology setting changed after the analysis. Analyze again with the current setting.',
  '상위 요청의 새 입력 개정이 분해를 다시 정했습니다. 이 하위 작업을 계속할지 담당자가 확인해야 합니다.':
    'A new input revision of the parent request split it differently. The requirement owner must confirm whether to continue this subtask.',
  '분석한 뒤 다른 업무 모델이 채택되었습니다. 현재 업무 모델로 다시 분석해야 합니다.':
    'Another business model was adopted after the analysis. Analyze again with the current business model.',
  '요청을 다시 분석했거나 요청이 실행 준비 상태가 아니어서, 이전 분석으로 만든 이 변경을 자동으로 병합하지 않습니다.':
    'The request was analyzed again or is not ready to run, so this change made from an earlier analysis is not merged automatically.',
  '분석·결정한 뒤 결정의 근거가 바뀌었습니다. 다시 분석하고 결정을 다시 만들어야 합니다: {0}':
    'The evidence of the decision changed after the analysis and decision. Analyze again and remake the decision: {0}',

  // api/features/review/domain/business_boundaries.go
  // The record of a period; the console's own button of the same Korean text starts one.
  '패턴 리뷰 시작': 'Pattern review started',
  '업무 경계 {0}': 'Business boundary {0}',
  '기준 커밋에 없는 위치입니다.': 'The location is not in the base commit.',
  '변경 파일과 다른 업무 경계·패키지의 위치입니다.':
    'The location is in a different business boundary or package from the changed files.',
  '기준 커밋을 모두 읽지 못했습니다.': 'The base commit could not be read in full.',
  '기준 커밋의 내용을 읽지 못했습니다.': 'The content of the base commit could not be read.',
  '기준 커밋의 파일에 없는 행 범위입니다.': 'The line range is not in the file at the base commit.',

  // api/features/review/domain/business_verification.go
  '현재 변경에 고정한 업무 범위·시나리오가 없습니다.':
    'There is no business scope or scenario fixed for the current change.',
  '업무 동작에 반영할 실제 변경이 없습니다.': 'There is no actual change to reflect in business behavior.',
  '검토한 업무 범위 밖의 변경입니다: {0}': 'The change is outside the reviewed business scope: {0}',
  '여러 업무 경계의 공통 책임을 검토해야 합니다: {0}':
    'The shared responsibility of several business boundaries must be reviewed: {0}',
  '새 검사·CI 설정을 별도로 확인해야 합니다: {0}':
    'New check or CI settings must be confirmed separately: {0}',
  '기존 검사·CI 근거의 변경을 별도로 확인해야 합니다: {0}':
    'Changes to existing check or CI evidence must be confirmed separately: {0}',
  '같은 변경과 계획으로 실행한 평가 근거가 없습니다.':
    'There is no evaluation evidence from the same change and plan.',
  '변경 전 통과, 변경 후 실패': 'Passed before the change, failed after it',
  '변경 전과 변경 후 모두 실패': 'Failed both before and after the change',
  '업무 시나리오 {0}의 평가 프로브가 기대 결과를 확인하지 못했습니다: {1}':
    'The evaluation probe of business scenario {0} did not confirm the expected outcome: {1}',
  '실제 입력·결과·인계의 필수 실행 근거가 미완료입니다.':
    'The required execution evidence of actual inputs, results and handoffs is incomplete.',
  '같은 변경의 모든 필수 등록 검사가 확인되지 않았습니다.':
    'Not every required registered check of the same change is confirmed.',
  '필수 업무 시나리오의 검사 결과가 미확인 또는 실패입니다.':
    'The check result of a required business scenario is unknown or failed.',

  // api/features/review/domain/check_changes.go
  '{0} {1} (작업 단위로 판정하지 못함)': '{0} {1} (could not be judged by job)',
  '{0} (정의를 읽지 못함)': '{0} (the definition could not be read)',

  // api/features/review/domain/review_rules.go
  '변경·대상 또는 판정 입력이 바뀌어 다시 리뷰합니다.':
    'The change, its target or the judgment inputs changed, so it is reviewed again.',
  '부트스트랩 PR은 리뷰 등급과 Milo 병합 대상이 아니며 사람이 검토·병합합니다.':
    'A bootstrap PR gets no review tier and Milo does not merge it; a person reviews and merges it.',
  '팩토리 카나리의 PR은 Milo가 병합하지 않고 판정 뒤 닫습니다.':
    "Milo does not merge a factory canary's PR and closes it after the judgment.",
  '대상 브랜치를 통합한 뒤 리뷰합니다.': 'It is reviewed after the target branch is integrated.',
  '이전 병합 요청의 실제 결과를 원격 조회로 먼저 확인해야 합니다.':
    'The actual result of the previous merge request must first be confirmed by reading the remote.',
  '저장소 보호 규칙의 필요 승인 수가 이 등급의 필요 승인 수보다 적어 Milo가 병합하지 않습니다. 보호 규칙의 필요 승인 수를 등급만큼 올리거나 사람이 직접 병합해야 합니다.':
    "The repository's protection rules require fewer approvals than this tier, so Milo does not merge. Raise the required approvals to match the tier, or have a person merge it.",
  '처리 모드가 수동 검토로 바뀌어 등급과 근거는 Milo 화면에만 표시합니다.':
    'The processing mode changed to manual review, so the tier and its evidence are shown only in Milo.',
  'CodeCommit 승인 규칙이 없거나 현재 등급·자격과 다르거나 재정의되었습니다.':
    'The CodeCommit approval rule is missing, differs from the current tier or eligibility, or was overridden.',
  '활성 프로젝트 리뷰어가 없어, 리뷰어가 다시 등록될 때까지 Milo가 CodeCommit 리뷰 요청과 병합을 멈춥니다.':
    'There is no active project reviewer, so Milo stops CodeCommit review requests and merging until one is registered again.',
  '이 PR을 처리할 권한이 있는 구성원이 없어 Milo가 등급 처리와 병합을 멈춥니다. 요청자나 요청 담당자의 작업 권한, 또는 프로젝트 관리자가 다시 생기면 다음 조정에서 이어 갑니다.':
    'No member has permission to process this PR, so Milo stops tier processing and merging. It continues in the next dispatcher pass once the requester or the requirement owner has work permission again, or there is a project administrator again.',
  '활성 프로젝트 관리자가 없어 Milo가 이 PR의 병합과 마무리(필수 CI 재실행·CI 수정 라운드·대상 브랜치 통합)를 멈춥니다. 프로젝트 관리자가 다시 생기면 다음 조정에서 이어 갑니다.':
    'There is no active project administrator, so Milo stops merging and landing this PR (rerunning required CI, CI fix rounds and target branch integration). It continues in the next dispatcher pass once there is a project administrator again.',
  '활성 프로젝트 리뷰어도 Milo의 승인 규칙도 없어 이 head에는 CodeCommit 승인 규칙을 둘 수 없습니다. 리뷰어가 다시 등록될 때까지 직접 병합에는 저장소 규칙만 적용되며, Milo는 이 PR을 병합하지 않습니다.':
    "There is neither an active project reviewer nor a Milo approval rule, so this head can have no CodeCommit approval rule. Until a reviewer is registered again, only the repository's rules apply to a direct merge, and Milo does not merge this PR.",
  'CI 조회': 'Read CI',
  '리뷰어 요청과 승인 확인': 'Request reviewers and check approvals',
  '조건부 병합': 'Merge conditionally',
  '연결의 {0} 능력이 확인되지 않아, 다시 확인될 때까지 Milo가 리뷰 요청과 병합을 멈춥니다.':
    "The connection's capability is not confirmed ({0}), so Milo stops review requests and merging until it is confirmed again.",
  '과소 등급이 기록된 개정은 활성화하지 않습니다. 새 개정으로 다시 검증하세요.':
    'A revision with a recorded too-low tier is not activated. Validate again with a new revision.',
  '과소 등급이 기록된 개정과 내용이 같은 기준은 활성화하지 않습니다. 기준을 바꾼 새 개정으로 검증하세요.':
    'A rubric with the same content as a revision with a recorded too-low tier is not activated. Validate a new revision that changes the rubric.',
  '과소 등급이 기록된 사례를 모두 포함한 검증이 아닙니다.':
    'The validation does not include every case recorded as too low.',
  '등급 기준이 없거나 필수 항목이 빠졌습니다.': 'The tier rubric is missing or lacks required items.',
  '현재 기준으로 검증하지 않았습니다.': 'It was not validated with the current rubric.',
  '검증에 쓴 리뷰 작업 개정이 없습니다.': 'There is no review work revision used for the validation.',
  '등급 검증 결과가 없습니다.': 'There is no tier validation result.',
  '{0}로 확인한 검증 사례가 없습니다.': 'There is no validation case confirmed as {0}.',
  'low로 확인한 검증 사례 중 low로 판정한 사례가 없습니다.':
    'None of the validation cases confirmed as low was judged low.',
  '과소 등급 사례가 있습니다.': 'There is a case with a too-low tier.',
  '미확인 사례가 있습니다.': 'There is an unknown case.',
  '{0} {1}개': '{0}: {1}',
  '업무 경계 미확인 ({0})': 'business boundaries unknown ({0})',
  '업무 경계 {0}개': '{0} business {0|boundary|boundaries}',
  '업무 경계 {0}개 ({1})': '{0} business {0|boundary|boundaries} ({1})',
  '#{0} {1}: {2}행 · {3}개 파일 · {4}': '#{0} {1}: {2} {2|line|lines} · {3} {3|file|files} · {4}',
  'low 예시가 없어 바로 머지 범주가 없으며 low를 판정하지 않습니다.':
    'There is no low example, so there is no direct-merge category and nothing is judged low.',
  '바로 머지 범주 low-examples: 최대 {0}행 · {1}개 파일 — low 예시의 최댓값':
    'Direct-merge category low-examples: at most {0} {0|line|lines} · {1} {1|file|files} — the largest values of the low examples',
  '마킹 예시 {0}에서 만들었습니다.': 'Made from the marked examples {0}.',
  '예시별 실제 수치: {0}.': 'Actual numbers by example: {0}.',
  '복잡도 low: 최대 {0}행 · {1}개 파일 · 업무 경계 {2}개 — low 예시의 최댓값.':
    'Complexity low: at most {0} {0|line|lines} · {1} {1|file|files} · {2} business {2|boundary|boundaries} — the largest values of the low examples.',
  '복잡도 medium: 최대 {0}행 · {1}개 파일 · 업무 경계 {2}개 — low·medium 예시의 최댓값.':
    'Complexity medium: at most {0} {0|line|lines} · {1} {1|file|files} · {2} business {2|boundary|boundaries} — the largest values of the low and medium examples.',
  '업무 경계 수는 예시의 파일을 업무 경계에 대응시키지 못해 기본값({0})입니다: {1}.':
    "The number of business boundaries is the default ({0}) because the examples' files could not be matched to business boundaries: {1}.",
  '고정 상향 위치는 기본값이므로 검토해야 합니다.':
    'The fixed escalation locations are defaults and need review.',

  // api/features/review/domain/tier_display.go
  '업무 중요도': 'Business importance',
  복잡도: 'Complexity',
  '기존 코드와의 차이': 'Difference from existing code',
  '검증 근거': 'Verification evidence',
  '권한·인증·비밀': 'Permissions, authentication and secrets',
  '실행 지침·하네스': 'Execution instructions and harness',
  'CI·검사 설정': 'CI and check settings',
  '자동화 정책·등급 기준': 'Automation policies and tier rubrics',
  'ADR 계약': 'ADR contracts',
  '인프라·배포': 'Infrastructure and deployment',
  '저장 구조 이전': 'Storage structure migration',
  '이 변경 전부터 기준 커밋에 있던 결함입니다. 등급을 바꾸지 않습니다.':
    'This defect was in the base commit before this change. It does not change the tier.',

  // api/features/review/handler/automation/conditional_merge.go
  '사람이 켠 공급자 병합 대기가 있습니다. Milo는 이 대기를 취소하지 않으며 저장소 보호 규칙만 적용됩니다.':
    "A person turned on the provider's merge wait. Milo does not cancel it, and only the repository's protection rules apply.",
  '공급자 병합 대기가 취소되었습니다.': "The provider's merge wait was cancelled.",
  '공급자 병합 대기의 취소 결과를 확인해야 합니다.':
    "The result of cancelling the provider's merge wait must be confirmed.",
  '원격 병합 결과를 조회해야 합니다.': 'The remote merge result must be read.',
  '이전 병합 대기 취소의 실제 결과를 먼저 확인해야 합니다.':
    'The actual result of cancelling the previous merge wait must be confirmed first.',
  '리뷰 요청 또는 승인 규칙 반영 결과를 원격 조회로 먼저 확인해야 합니다.':
    'The result of the review request or approval rule must first be confirmed by reading the remote.',
  '프로젝트가 실행 가능 상태가 아닙니다.': 'The project is not in a state that can run.',
  '처리 모드가 적용이 아닙니다.': 'The processing mode is not apply.',
  '현재 변경에 대한 리뷰 등급 판정이 필요합니다.': 'The current change needs a review tier judgment.',
  '약화 변경은 Milo가 병합하지 않으며 사람이 직접 병합해야 합니다.':
    'Milo does not merge a weakening change; a person must merge it.',
  '일반 PR과 현재 head의 개발 검사 통과가 필요합니다.':
    'A regular PR whose current head passed the development checks is required.',
  '현재 통합 변경의 필수 외부 CI가 통과하지 않았습니다.':
    'The required external CI of the current integrated change did not pass.',
  '대상 브랜치를 통합해야 합니다. 통합한 head는 개발 검사·리뷰·승인을 다시 받습니다.':
    'The target branch must be integrated. The integrated head goes through development checks, review and approval again.',
  '저장소 승인·보호 조건·충돌 상태를 확인해야 합니다.':
    "The repository's approvals, protection conditions and conflicts must be checked.",
  '같은 변경의 업무 경계·규칙·인계와 필수 시나리오 검증을 확인해야 합니다.':
    'The business boundaries, rules, handoffs and required scenario verification of the same change must be confirmed.',
  '실행이 중단되었거나 종료 결과가 불명확합니다.': 'The run was stopped or its end is unclear.',
  '저장소 보호 규칙의 필요 승인 수를 확인하지 못했습니다.':
    "The number of approvals the repository's protection rules require could not be confirmed.",
  '자격 승인 {0}건으로 필요 승인 {1}건이 모이지 않았습니다.':
    'There {0|is|are} {0} qualified {0|approval|approvals} of the {1} needed.',
  '현재 대상 커밋의 채택 기준선이 필요합니다.': 'The current target commit needs an adopted baseline.',
  '현재 대상의 기준이 달라졌습니다.': 'The base of the current target changed.',

  // api/features/review/handler/automation/review_policies.go
  '사용자가 기준을 직접 입력했습니다. 도출 예시의 실제 수치: {0}':
    'A user entered the rubric directly. Actual numbers of the examples it was derived from: {0}',

  // api/features/review/handler/automation/review_validation.go
  '검증 사례의 고정한 차이를 읽지 못했습니다.': 'The fixed diff of the validation case could not be read.',
  '검증 사례의 리뷰 작업을 마치지 못했습니다.': 'The review work of the validation case could not finish.',
  '검증 사례마다 다른 리뷰 모델이 쓰였습니다.': 'The validation cases were reviewed with different models.',
  '등급 기준 개정이 바뀌어 다시 리뷰해야 합니다.':
    'The tier rubric revision changed, so it must be reviewed again.',

  // api/features/review/handler/automation/reviewer_requests.go
  '연결 능력을 다시 확인하지 못해 Milo가 리뷰 요청을 보내지 않습니다.':
    "The connection's capabilities could not be confirmed again, so Milo sends no review request.",

  // api/features/review/handler/automation/tier_judgement.go
  '새 head의 개발 검사를 기다립니다.': "Waiting for the new head's development checks.",
  '리뷰 작업을 기다립니다.': 'Waiting for the review work.',
  '변경 조회에 실패했습니다.': 'The change could not be read.',
  '기준선 초기화 PR은 수동 검토 대상이며 등급을 매기지 않습니다.':
    'A baseline initialization PR is reviewed manually and gets no tier.',
  'Milo가 요청 처리에서 전달한 PR만 등급을 매깁니다.':
    'Only PRs Milo delivered while processing a request get a tier.',
  '열린 PR이 아닙니다.': 'The PR is not open.',
  'Draft PR은 등급 처리와 병합 대상이 아닙니다.': 'A Draft PR is not processed for a tier or merged.',
  '연결 브랜치를 대상으로 하지 않는 PR입니다.': 'The PR does not target the connected branch.',
  '실행이 중단되었습니다.': 'The run was stopped.',
  '원본 요청이 취소되었습니다.': 'The original request was cancelled.',
  '같은 요청의 새 입력 개정이 있어 이 PR의 등급을 매기지 않습니다.':
    'The same request has a new input revision, so this PR gets no tier.',
  '현재 대상 커밋에 채택한 기준선이 필요합니다.': 'The current target commit needs an adopted baseline.',
  '새 head의 개발 검사를 마치지 못했습니다: {0}': "The new head's development checks could not finish: {0}",
  '리뷰 작업을 마치지 못했습니다: {0}': 'The review work could not finish: {0}',
  '요청의 누적 한도가 소진되었습니다.': "The request's cumulative limits are used up.",
  '요청이 취소되었습니다.': 'The request was cancelled.',

  // api/features/review/handler/review_evidence.go
  '리뷰 도구 또는 근거를 확인해야 합니다.': 'The review tools or evidence must be checked.',
  '온톨로지 꺼짐: 온톨로지에 의존하는 판단은 미확인입니다.':
    'Ontology off: judgments that depend on the ontology are unknown.',
  '원래 시나리오와 같은 기준의 비교가 필요합니다.':
    'A comparison with the same criteria as the original scenario is needed.',
  '채택한 조합과 고정 입력이 다릅니다.': 'The fixed inputs differ from the adopted combination.',
  '채택 개정을 사용한 실제 변경과 필수 시나리오를 확인했습니다.':
    'The actual change and required scenarios that used the adopted revision were confirmed.',
  '실제 변경·필수 검사 또는 완료 근거가 미확인입니다.':
    'The actual change, required checks or evidence of completion is unknown.',
  '원래 결과 개정을 확인해야 합니다: {0}': 'The original result revision must be confirmed: {0}',
  '같은 시나리오의 기준이 달라졌습니다: {0}': 'The criteria of the same scenario changed: {0}',
  '고정 업무 범위를 확인해야 합니다: {0}': 'The fixed business scope must be confirmed: {0}',
  '원래 요청 개정을 확인해야 합니다: {0}': 'The original request revision must be confirmed: {0}',
  '필수 인계·검사 또는 작업 결과가 미완료입니다: {0}':
    "A required handoff or check, or the work's result, is incomplete: {0}",
  '결정의 고정 개정이 없습니다: {0}': 'The decision has no fixed revision: {0}',

  // api/features/review/handler/review_results.go
  '온톨로지 꺼짐': 'Ontology off',
  '온톨로지 꺼짐: ADR·코드·문서와 실행 근거만 검토했습니다.':
    'Ontology off: only ADRs, code, documents and execution evidence were reviewed.',
  '리뷰가 원인 유형을 정하지 못해 일회성·원인 미확인으로 둡니다.':
    'The review could not decide the kind of cause, so it is left as incidental or unknown.',
  '리뷰가 이 원인 유형의 이유를 남기지 않았습니다.': 'The review gave no reason for this kind of cause.',
  '중단된 리뷰의 부분 근거입니다.': 'This is partial evidence of a stopped review.',
  '{0}회차: {1}': 'Round {0}: {1}',
  '{0}회차 필수 업무 시나리오의 실제 검사가 {1}입니다: {2}':
    'The actual check of a required business scenario in round {0} is {1}: {2}',

  // api/features/review/handler/review_support.go
  '같은 요청의 새 입력 개정이 있어 이 변경을 자동으로 병합하지 않습니다.':
    'The same request has a new input revision, so this change is not merged automatically.',
  '상위 요청의 새 입력 개정을 담당자가 확인하기 전에는 이 하위 작업의 변경을 자동으로 병합하지 않습니다.':
    "This subtask's change is not merged automatically until the requirement owner confirms the parent request's new input revision.",

  // api/features/runs/domain/candidate_rules.go
  '바뀌는 동작을 검사하는 새 테스트 파일이 없습니다. 기준 커밋에 없던 테스트 파일에 그 동작의 테스트를 추가해야 합니다.':
    'There is no new test file that checks the changed behavior. Add a test of that behavior in a test file that was not in the base commit.',
  '같은 실패가 {0}라운드 연속 반복되어 다시 빌드하지 않습니다.':
    'The same failure repeated for {0} rounds in a row, so it is not built again.',
  '분석이 확인할 질문을 남기지 않았습니다. 요청이 기존 계약의 수정인지 새 결정이 필요한 변경인지, 영향을 받는 업무와 기대하는 결과를 확인해 주세요.':
    'The analysis left no question to confirm. Please confirm whether the request fixes an existing contract or needs a new decision, which business it affects and what outcome you expect.',
  '티켓 리뷰가 정한 필수 업무 시나리오와 검사 방법을 바꾸지 않고 다시 분석해야 합니다. 바꿔야 하면 티켓 본문을 고치고, 리뷰됨 라벨이 있으면 떼어 다시 리뷰받아 주세요.':
    "It must be analyzed again without changing the required business scenarios and check methods the ticket review set. To change them, edit the ticket's description and remove the reviewed label, if present, to have it reviewed again.",
  '요청이 연결한 프로젝트 밖의 저장소도 필요로 합니다. 이 프로젝트에서 처리할 범위와 다른 저장소의 작업을 어떻게 나눌지 확인해 주세요: {0}':
    'The request also needs a repository outside the connected project. Please confirm the scope to handle in this project and how to split off the work in the other repository: {0}',

  // api/features/runs/handler/candidate_analysis.go
  '이전 반복의 필수 업무 시나리오·입력·기대 결과·검사를 보존해야 합니다.':
    'The required business scenarios, inputs, expected outcomes and checks of the previous iteration must be kept.',

  // api/features/runs/handler/candidate_baseline.go
  '중단된 분석의 부분 결과입니다. 남은 범위를 확인해야 합니다.':
    'This is a partial result of a stopped analysis. The remaining scope must be confirmed.',
  '중단된 분석의 부분 결과입니다.': 'This is a partial result of a stopped analysis.',

  // api/features/runs/handler/candidate_change.go
  '계획이 승인된 업무 시나리오를 그대로 실행할 수 없다고 보고했습니다. 벤치마크 재실행은 사람을 기다리지 않으므로 이 재실행을 실패로 끝냈습니다.':
    'The planner reported that the approved business scenarios cannot run as written. A benchmark rerun does not wait for a person, so this rerun ended as failed.',
  '계획이 승인된 업무 시나리오를 그대로 실행할 수 없다고 보고했습니다. 시나리오를 다시 확인해야 합니다.':
    'The planner reported that the approved business scenarios cannot run as written. The scenarios must be confirmed again.',
  '계획 출력이 계획 형식에 맞지 않았습니다.': "The plan's output did not match the plan format.",
  '계획이 필수 업무 시나리오마다 인터페이스와 테스트 방법을 하나씩 정하지 않았습니다.':
    'The plan did not set exactly one interface and test method for every required business scenario.',
  '등록 개발 검사가 통과하지 않았습니다.': 'The registered development checks did not pass.',

  // api/features/runs/handler/candidate_evaluation.go
  '같은 변경과 계획으로 실행한 평가 근거': 'Evaluation evidence from the same change and plan',
  '평가가 판단을 남기지 않았고 실행 근거가 없는 시나리오가 있습니다. 시나리오를 실행할 시험 방법을 다시 찾습니다.':
    'The evaluation left no judgment and some scenarios have no execution evidence. Looking again for a way to test them.',
  '평가가 판단을 남기지 않았습니다. 확정한 실패 근거로 구현을 고칩니다.':
    'The evaluation left no judgment. The implementation is fixed from the confirmed failure evidence.',

  // api/features/runs/handler/candidate_results.go
  '필수 입력·결과·인계의 실행 근거를 확인해야 합니다.':
    'The execution evidence of required inputs, results and handoffs must be confirmed.',
  '부분 결과를 보존했습니다.': 'The partial result was kept.',

  // api/features/runs/handler/run_admission.go
  '현재 코드 버전의 준비로 대체했습니다.': 'Replaced by the preparation of the current code version.',
  'PR의 현재 상태가 바뀌어 이 작업의 결과를 쓰지 않습니다.':
    "The PR's current state changed, so this work's result is not used.",

  // api/features/runs/handler/run_execution.go
  '기준 코드의 전체 파일 목록을 확보했습니다. 분석 결과를 기다립니다.':
    'The full file list of the base code is ready. Waiting for the analysis result.',
  '분석 결과를 기다립니다.': 'Waiting for the analysis result.',

  // api/features/runs/handler/run_recovery.go
  '프로세스 재시작 후 실제 실행 결과와 누적 사용을 확인해야 합니다.':
    'After the process restarted, the actual run result and cumulative usage must be confirmed.',
  '재시작으로 PR 전달이 중단되었습니다. 아무것도 보내지 않았으므로 다시 전달할 수 있습니다.':
    'A restart interrupted the PR delivery. Nothing was sent, so it can be delivered again.',
  '누적 활성 실행시간 한도에 도달했습니다.': 'The cumulative active time limit was reached.',

  // api/features/runs/handler/run_rounds.go
  '격리를 벗어난 쓰기가 감지된 라운드의 결과를 근거로만 보존했습니다.':
    'The result of a round in which an escaped write was detected was kept only as evidence.',
  '중단된 실행의 부분 결과를 보존했습니다.': 'The partial result of the stopped run was kept.',
  '수락하지 않은 라운드의 결과를 근거로 보존했습니다.':
    'The result of a round that was not accepted was kept as evidence.',
  '누적 토큰 한도에 도달했습니다.': 'The cumulative token limit was reached.',

  // api/features/runs/handler/run_steps.go
  '누적 사용 기록이 없어 실제 실행 결과와 사용량을 확인해야 합니다.':
    'There is no cumulative usage record, so the actual run result and usage must be confirmed.',

  // api/features/runs/handler/run_support.go
  '중단된 실행의 부분 결과입니다. 완료와 코드 반영은 미확인입니다.':
    'This is a partial result of a stopped run. Completion and confirmation in code are unknown.',
  '실행 중 허가·요청 상태·근거 또는 대상 코드 버전이 바뀌어 이 라운드의 결과를 수락하지 않았습니다. 변경과 검사는 근거로만 보존합니다.':
    "The permission, request state, evidence or target code version changed during the run, so this round's result was not accepted. Its changes and checks are kept only as evidence.",
  '승인된 계약 범위를 다시 확인해야 합니다.': 'The approved contract scope must be confirmed again.',
  '실행 격리를 벗어난 쓰기가 감지되어 이 라운드의 결과를 수락하지 않았습니다. 변경과 검사는 근거로만 보존합니다.':
    "A write that escaped the execution isolation was detected, so this round's result was not accepted. Its changes and checks are kept only as evidence.",
  '모델 결과가 티켓 리뷰 형식에 맞지 않아 받아들이지 않았습니다. 남은 한도 안에서 다시 리뷰합니다.':
    "The model's result did not match the ticket review format, so it was not accepted. It is reviewed again within the remaining limits.",
  '실행 격리를 벗어난 쓰기가 감지되어 실행을 중단했습니다. 이 라운드의 결과는 근거로만 남았으며 수동 검토가 필요합니다.':
    "A write that escaped the execution isolation was detected, so the run was stopped. This round's result is kept only as evidence, and manual review is needed.",
  '확인하지 못했던 실행의 종료를 확인했습니다. 남은 한도로 재개할 수 있습니다.':
    'The end of a run that could not be confirmed earlier is now confirmed. It can resume within the remaining limits.',
  '원본 티켓이 작업 상태 밖으로 옮겨져 작업을 보류했습니다. 티켓이 돌아오면 이어서 진행합니다.':
    'The source ticket left its working states, so the work is on hold. It continues when the ticket comes back.',
  렌더링: 'render',
  해석: 'parse',
  '작업 지침 템플릿을 {0}하지 못해 Codex를 시작하지 않았습니다 (template_{1}_error).':
    'The work instruction template failed to {0}, so Codex did not start (template_{1}_error).',

  // api/features/tickets/handler/tickets.go
  '기준선 준비 중': 'Preparing the baseline',
  '업무 모델 준비 중': 'Preparing the business model',
  '요청 분석 중': 'Analyzing the request',
  'ADR 결정 초안 작성 중': 'Drafting the ADR decision',
  '병합 미요청': 'Merge not requested',
  'CI 대기': 'Waiting for CI',
  '리뷰 대기': 'Waiting for review',
  '리뷰어 부족': 'Not enough reviewers',
  '대상 브랜치 통합 필요': 'Needs target branch integration',
  '병합 조건 확인 중': 'Checking the merge conditions',

  // api/platform/context.go
  '현재 소스 접근 권한이 거부되었습니다.': 'Access to the current source was denied.',
  '현재 소스 접근 능력을 확인하지 못했습니다.': 'Access to the current source could not be confirmed.',

  // api/platform/source.go
  '자격 증명과 일치하는 내용은 분석에서 제외합니다.':
    'Content that matches a credential is left out of the analysis.',

  // api/platform/telemetry/cloudwatch.go
  'CloudWatch 지표 조회가 거절되었습니다 ({0}).': 'CloudWatch refused the metric read ({0}).',
  'CloudWatch 지표 조회가 실패했습니다.': 'The CloudWatch metric read failed.',
  '조회 기간에 기록된 지표가 없습니다.': 'No metric was recorded in the period.',
  '지표가 한 값으로 모이지 않았습니다.': 'The metric did not resolve to a single value.',
  'CloudWatch 지표 응답 형식을 확인할 수 없습니다.':
    'The format of the CloudWatch metric response is not recognized.',
  '지표 값을 계산할 수 없습니다.': 'The metric value cannot be computed.',

  // api/platform/telemetry/port.go
  'CloudWatch 원격 측정이 구성되지 않았습니다.': 'CloudWatch telemetry is not configured.',

  // connectors/codecommit/builds.go
  '필수 CodeBuild 프로젝트가 등록되지 않아 CI 조회를 확인할 수 없습니다.':
    'No required CodeBuild project is registered, so reading CI cannot be confirmed.',
  'CodeBuild 엔드포인트가 허용되지 않아 CI 조회를 확인할 수 없습니다.':
    'The CodeBuild endpoint is not allowed, so reading CI cannot be confirmed.',
  '등록한 CodeBuild 프로젝트 {0}을(를) 찾을 수 없습니다.':
    'The registered CodeBuild project {0} was not found.',
  '위임된 역할로 CodeBuild 프로젝트 {0}의 빌드를 조회할 수 없습니다.':
    'The delegated role cannot read the builds of the CodeBuild project {0}.',
  '필수 CodeBuild 빌드 조회 권한을 확인하지 못했습니다.':
    'Permission to read the required CodeBuild builds could not be confirmed.',

  // connectors/codecommit/codecommit.go
  'CodeCommit은 PR 라벨을 지원하지 않아 리뷰 등급을 PR 코멘트로만 표시합니다.':
    'CodeCommit does not support PR labels, so the review tier is shown only as a PR comment.',
  '위임된 역할에 코드 읽기 권한이 없습니다.': 'The delegated role has no permission to read code.',
  '코드 읽기 권한을 확인하지 못했습니다.': 'Permission to read code could not be confirmed.',
  '위임된 역할에 브랜치·커밋·PR 작성 권한이 없습니다.':
    'The delegated role has no permission to create branches, commits and PRs.',
  'PR 작성 권한을 조회로 확인하지 못했습니다.': 'Permission to create PRs could not be confirmed by reading.',
  '위임된 역할에 승인 규칙 관리·승인 상태 조회·코멘트 권한이 없습니다.':
    'The delegated role has no permission to manage approval rules, read approval states and comment.',
  '승인 규칙 관리·승인 상태 조회·코멘트 권한을 조회로 확인하지 못했습니다.':
    'Permission to manage approval rules, read approval states and comment could not be confirmed by reading.',
  '위임된 역할에 PR fast-forward 병합 권한이 없습니다.':
    'The delegated role has no permission to fast-forward merge a PR.',
  'PR fast-forward 병합 권한을 조회로 확인하지 못했습니다.':
    'Permission to fast-forward merge a PR could not be confirmed by reading.',
  '병합 권한은 확인했지만 필수 CodeBuild 결과를 확인할 수 없어 조건부 병합을 사용하지 않습니다.':
    'Merge permission is confirmed, but the required CodeBuild results cannot be read, so conditional merge is not used.',

  // connectors/codecommit/reviewers.go
  'IAM Identity Center가 발급하지 않은 역할 세션은 역할을 맡는 사람이 세션 이름을 정할 수 있어 리뷰어로 등록할 수 없습니다.':
    'A role session that IAM Identity Center did not issue cannot be registered as a reviewer, because whoever assumes the role can choose the session name.',
  '역할·그룹·루트·페더레이션 사용자처럼 한 사람을 식별하지 않는 IAM 주체는 리뷰어로 등록할 수 없습니다.':
    'An IAM principal that does not identify one person, such as a role, group, root or federated user, cannot be registered as a reviewer.',
  '저장소와 다른 AWS 계정의 IAM 주체는 이 저장소에 접근할 수 없어 리뷰어로 등록할 수 없습니다.':
    "An IAM principal of a different AWS account from the repository's cannot access it, so it cannot be registered as a reviewer.",
  'IAM 엔드포인트가 허용되지 않아 저장소 접근을 확인할 수 없습니다.':
    'The IAM endpoint is not allowed, so access to the repository cannot be confirmed.',
  '저장소 접근을 확인하지 못했습니다.': 'Access to the repository could not be confirmed.',
  '위임된 역할에 IAM 사용자·역할 조회 또는 정책 시뮬레이션 권한이 없어 접근을 확인할 수 없습니다.':
    'The delegated role has no permission to read IAM users and roles or to simulate policies, so access cannot be confirmed.',
  'IAM 사용자를 찾을 수 없습니다.': 'The IAM user was not found.',
  'IAM 역할을 찾을 수 없습니다.': 'The IAM role was not found.',
  'IAM 주체를 찾을 수 없습니다.': 'The IAM principal was not found.',
  '저장소 접근 시뮬레이션 결과를 확인하지 못했습니다.':
    'The result of simulating repository access could not be confirmed.',
  '이 IAM 주체는 저장소의 PR 조회·승인 권한이 없습니다.':
    "This IAM principal has no permission to read and approve the repository's PRs.",

  // connectors/events/connector.go
  '이 공급자는 티켓 반영을 지원하지 않습니다.': 'This provider does not support ticket write-back.',
  '공급자가 접근을 거절했습니다.': 'The provider denied access.',
  '쓰기 권한을 확인하지 못했습니다.': 'Write permission could not be confirmed.',

  // connectors/forge/forge.go
  '현재 대상 브랜치의 보호 검사와 조건부 병합 보장을 확인해야 합니다.':
    "The target branch's protection checks and conditional merge guarantee must be confirmed.",
  '현재 토큰의 PR 쓰기 범위가 없거나 조회로 확인되지 않아 자동 머지를 활성화하지 않습니다.':
    'The current token lacks PR write scope, or it could not be confirmed by reading, so auto-merge is not enabled.',
  '리뷰어 요청에 필요한 PR 쓰기 권한을 확인하지 못했습니다.':
    'The PR write permission needed to request reviewers could not be confirmed.',
  'GitHub 사용자를 찾을 수 없습니다.': 'The GitHub user was not found.',
  '봇·조직 계정은 한 사람을 식별하지 않아 리뷰어로 등록할 수 없습니다.':
    'A bot or organization account does not identify one person, so it cannot be registered as a reviewer.',
  '현재 토큰으로 저장소 협업자 권한을 조회할 수 없습니다.':
    'The current token cannot read the permissions of repository collaborators.',
  '이 GitHub 사용자는 저장소 접근 권한이 없습니다.': 'This GitHub user has no access to the repository.',

  // connectors/source/snapshot.go
  '민감한 파일은 분석에서 제외합니다.': 'Sensitive files are left out of the analysis.',
  '연결 파일은 실행·분석 범위를 별도로 확인해야 합니다.':
    'The run and analysis scope of a linked file must be confirmed separately.',
  '파일 크기가 개별 분석 한도를 초과합니다.': 'The file is larger than the limit for one analyzed file.',
  '스냅샷 전체 분석 한도를 초과합니다.': 'It exceeds the analysis limit of the whole snapshot.',
  '바이너리 의미는 별도로 검토합니다.': 'The meaning of a binary is reviewed separately.',

  // connectors/trackers/github/github.go
  '저장소 권한을 확인할 수 없습니다.': 'Repository permission cannot be confirmed.',
  '이슈에 쓸 권한이 없습니다.': 'There is no permission to write to the issue.',

  // connectors/trackers/jira/jira.go
  '이슈에 코멘트를 쓸 권한이 없습니다.': 'There is no permission to comment on the issue.',

  // connectors/trackers/linear/linear.go
  '팀에 접근할 수 없습니다.': 'The team is not accessible.',

  // domain/approval/approval.go
  '1인 운영: 요청자가 프로젝트의 유일한 관리자이자 리뷰어라 요청자의 현재 head 승인을 1건까지 셉니다.':
    "Single-operator mode: the requester is the project's only administrator and reviewer, so one approval of theirs on the current head counts.",
  '1인 운영은 요청자 승인 1건만 셀 수 있어, 필요 승인이 2명 이상인 PR은 다른 리뷰어의 승인이나 사람의 직접 병합을 기다립니다.':
    "Single-operator mode can count only one approval by the requester, so a PR that needs two or more waits for another reviewer's approval or a person's direct merge.",
  '1인 운영이 켜져 있지만 이 변경에는 요청자가 없어 적용하지 않습니다.':
    'Single-operator mode is on, but this change has no requester, so it does not apply.',
  '1인 운영이 켜져 있지만 요청자가 프로젝트 관리자가 아니어서 요청자 승인을 세지 않습니다.':
    'Single-operator mode is on, but the requester is not a project administrator, so their approval does not count.',
  '1인 운영이 켜져 있지만 요청자가 활성 리뷰어로 등록되지 않아 요청자 승인을 세지 않습니다.':
    'Single-operator mode is on, but the requester is not an active reviewer, so their approval does not count.',
  '1인 운영이 켜져 있지만 요청자 밖에 리뷰어가 있어 요청자 승인을 세지 않습니다.':
    "Single-operator mode is on, but there is a reviewer besides the requester, so the requester's approval does not count.",
  '1인 운영이 켜져 있지만 요청자 밖에 관리자가 있어 요청자 승인을 세지 않습니다.':
    "Single-operator mode is on, but there is an administrator besides the requester, so the requester's approval does not count.",
  '1인 운영이 켜져 있지만 요청자가 이 head에 커밋을 더해 요청자 승인을 세지 않습니다.':
    'Single-operator mode is on, but the requester added a commit to this head, so their approval does not count.',
  '작성자를 확인하지 못한 사람 커밋이 있어 Milo가 병합하지 않습니다: {0}':
    "There is a person's commit whose author could not be confirmed, so Milo does not merge: {0}",
  '리뷰·커밋 목록을 모두 읽지 못해 승인 수를 확정하지 못했습니다.':
    'The reviews and commits could not be read in full, so the number of approvals is not settled.',
  '자격 리뷰어가 {0}명으로 필요 승인 {1}명보다 적습니다.':
    'There {0|is|are} {0} qualified {0|reviewer|reviewers}, fewer than the {1} approvals needed.',

  // domain/errors.go
  '로그인이 필요합니다.': 'You need to sign in.',
  '이 작업을 수행할 현재 권한이 없습니다.': 'You do not have permission to do this now.',
  '요청한 항목을 찾을 수 없습니다.': 'The requested item was not found.',
  '검토한 이후 내용이 변경되었습니다. 현재 개정을 확인해 주세요.':
    'The content changed after you reviewed it. Check the current revision.',
  '입력 형식이나 범위를 확인해 주세요.': 'Check the format and range of what you entered.',
  '필요한 준비 또는 확인이 완료되지 않았습니다.': 'A required preparation or confirmation is not complete.',
  '이 실행의 시간 또는 반복 한도를 모두 사용했습니다.': 'This run used up its time or iteration limit.',
  '외부 서비스의 결과를 확인할 수 없습니다.': 'The result of the external service cannot be confirmed.',
  '외부 서비스 접근 권한을 확인해 주세요.': 'Check the access permission of the external service.',
  '외부 동작의 실제 결과를 확인하고 있습니다. 같은 쓰기를 반복하지 않습니다.':
    'The actual result of the external action is being confirmed. The same write is not repeated.',
  '필요한 실행 도구 또는 인증 설정을 확인해 주세요.':
    'Check the required execution tools and authentication settings.',
  '작업을 완료하지 못했습니다. 저장된 상태를 확인해 주세요.':
    'The work could not be completed. Check the saved state.',
  '변경 파일이 공급자의 커밋 한도(파일 100개, 파일당 6MB)를 넘어 게시하지 않았습니다. 요청을 나눠 주세요.':
    "The change exceeds the provider's commit limit (100 files, 6 MB per file), so it was not published. Please split the request.",
  '저장소의 텍스트 파일만으로 작업 입력의 스냅샷 한도(48 MiB)를 넘어 작업을 시작하지 않았습니다. 생성물이나 큰 텍스트 파일을 추적에서 빼거나 저장소를 나눠 주세요.':
    "The repository's text files alone exceed the snapshot limit for work input (48 MiB), so the work did not start. Stop tracking generated or large text files, or split the repository.",

  // domain/factory/check_exclusions.go
  '도구 없음': 'tool missing',
  '네트워크·외부 서비스 필요': 'needs the network or an external service',
  실패: 'failed',
  '시간 초과': 'timed out',

  // domain/factory/parse.go
  '머리말이 `---` 줄로 닫히지 않았습니다.': 'The front matter is not closed with a `---` line.',
  '머리말이 올바른 YAML이 아닙니다.': 'The front matter is not valid YAML.',
  '머리말은 키-값 맵이어야 합니다.': 'The front matter must be a key-value map.',
  '본문은 {0}자를 넘을 수 없습니다.': 'The body cannot be longer than {0} characters.',
  '{0}: 알 수 없는 키 {1}': '{0}: unknown key {1}',

  // domain/probes.go
  '필수 외부 CI가 재실행 뒤에도 실패했습니다. 실패 원인을 고치고 범위를 넓히지 않습니다.':
    'Required external CI failed even after a rerun. Fix the cause without widening the scope.',
  '{0}분': '{0} min',
  '{0}초': '{0}s',
  '계획 작업이 {0} 동안 출력 없이 멈춰 중단했습니다.': 'Planning was stopped after {0} without output.',
  '빌드가 끝난 뒤 평가가 {0} 동안 출력 없이 멈춰 중단했습니다.':
    'After the build ended, the evaluation was stopped after {0} without output.',
  '수정 작업이 {0} 동안 출력 없이 멈춰 라운드를 중단했습니다.':
    'The round was stopped after the change work gave no output for {0}.',

  // domain/pulldisplay/pulldisplay.go
  '사람 병합 · 현재 head의 등급 판정 없음': 'Merged by a person · no tier judgment for the current head',
  '사람 병합 · 등급 승인 충족 여부 미확인 (필요 {0}명)':
    "Merged by a person · not known whether the tier's approvals were met (needed: {0})",
  미충족: 'not met',
  충족: 'met',
  '사람 병합 · 등급 승인 {0} (자격 승인 {1}/{2})':
    'Merged by a person · tier approvals {0} (qualified approvals {1}/{2})',

  // domain/reviewtier/judge.go
  '리뷰 출력에 이 관점의 판정이 없습니다.': 'The review output has no judgment for this perspective.',
  '변경 행 {0}이 {1}을 넘습니다.': 'Changed lines ({0}) exceed {1}.',
  '변경 파일 {0}개가 {1}개를 넘습니다.': 'Changed files ({0}) exceed {1}.',
  '{0}은 허용 경로가 아닙니다.': '{0} is not an allowed path.',
  '{0}은 제외 조건에 해당합니다.': '{0} matches an exclusion.',
  '이름 변경·바이너리·생성물은 바로 머지 범주가 아닙니다.':
    'Renames, binaries and generated files are not in a direct-merge category.',
  '업무 중요도가 low로 확인되지 않았습니다.': 'Business importance was not confirmed as low.',
  '현재 기준의 채택 온톨로지가 필요합니다.': 'An ontology adopted for the current baseline is required.',
  '상태·동시성·저장 구조 영향이 있습니다.': 'It affects state, concurrency or storage structure.',
  '범주가 허용하지 않은 영향이 있습니다: {0}': 'It has effects the category does not allow: {0}',
  '리뷰가 범주의 목적과 일치함을 확인하지 않았습니다.':
    "The review did not confirm that it matches the category's purpose.",
  '리뷰가 범주의 변경 유형과 일치함을 확인하지 않았습니다.':
    "The review did not confirm that it matches the category's change type.",
  '변경 전체를 확인하지 못했습니다.': 'The whole change could not be read.',
  '업무 경계 근거가 없는 파일: {0}': 'Files without evidence of a business boundary: {0}',
  '핵심 업무 경계·규칙을 바꿉니다: {0}': 'It changes core business boundaries or rules: {0}',
  '핵심 업무 경계·규칙에 닿으면 high': 'High when it touches a core business boundary or rule',
  '닿는 업무 요소의 중요도를 확인하지 못했습니다.':
    'The importance of the business elements it touches could not be confirmed.',
  없음: 'None',
  '닿는 업무 경계 {0} · 중요도 {1}': 'Business boundaries touched: {0} · importance {1}',
  '활성 기준이 없어 규모 조건을 확인할 수 없습니다.':
    'There is no active rubric, so the size conditions cannot be checked.',
  '변경 행 {0} (low ≤ {1}, medium ≤ {2})': 'Changed lines {0} (low ≤ {1}, medium ≤ {2})',
  '변경 파일 {0} (low ≤ {1}, medium ≤ {2})': 'Changed files {0} (low ≤ {1}, medium ≤ {2})',
  '업무 경계 {0} (low ≤ {1}, medium ≤ {2})': 'Business boundaries {0} (low ≤ {1}, medium ≤ {2})',
  '새 테스트 파일 {0}개({1}행)는 규모에 세지 않음':
    '{0} new test {0|file|files} ({1} {1|line|lines}) are not counted in the size',
  '변경 규모가 medium 조건을 넘습니다.': 'The size of the change exceeds the medium conditions.',
  '특수 변경: {0}': 'Special changes: {0}',
  '상태·동시성·저장 구조 변경: {0}': 'State, concurrency or storage structure changes: {0}',
  '바로 머지 범주 {0}의 경로·규모 조건을 만족하지 않아 변경 유형 일치 주장을 받지 않습니다: {1}':
    'It does not meet the path and size conditions of the direct-merge category {0}, so the claim that the change type matches is not accepted: {1}',
  '새 외부 의존성: {0}': 'New external dependencies: {0}',
  '기준 커밋에 없던 패키지·서비스 경로: {0}': 'Package or service paths not in the base commit: {0}',
  '리뷰가 새 구조를 지적했습니다.': 'The review pointed out a new structure.',
  '리뷰가 새 통합 방식을 지적했습니다.': 'The review pointed out a new way of integrating.',
  '리뷰가 새 외부 의존성을 지적했습니다.': 'The review pointed out a new external dependency.',
  '의존성 목록을 비교하지 못했습니다: {0}': 'The dependency lists could not be compared: {0}',
  '바로 머지 범주 변경 유형 일치: {0}': 'Matches the change type of the direct-merge category: {0}',
  '확인된 유사 구현: {0}': 'Confirmed similar implementations: {0}',
  '기준 커밋의 같은 패키지·서비스(패키지 밖 파일은 같은 업무 경계)에서 확인된 유사 구현이 없습니다.':
    'No similar implementation was confirmed in the same package or service of the base commit (for files outside packages, in the same business boundary).',
  '기준 커밋에서 확인된 유사 구현이 없는 단위가 있습니다: {0}':
    'Some units have no similar implementation confirmed in the base commit: {0}',
  '패키지·서비스 단위를 정하지 못한 변경 파일: {0}':
    'Changed files whose package or service could not be determined: {0}',
  '인용 위치를 확인하지 못했습니다: {0}': 'The cited locations could not be confirmed: {0}',
  '확인하지 못한 단위: {0}': 'Units that could not be confirmed: {0}',
  '정적 검사(type 또는 lint)': 'a static check (type or lint)',
  '테스트(test)': 'a test (test)',
  '검사 종류를 선언한 프로젝트의 등록 검사에 {0}가 없어 low가 아닙니다.':
    'The project declares check kinds and its registered checks lack {0}, so it is not low.',
  '검증 사례에는 요청 시나리오가 없어 바뀐 동작의 실행 근거가 있는 것으로 두고 판정합니다.':
    'A validation case has no request scenario, so it is judged as if the changed behavior had execution evidence.',
  '평가가 실행 근거 없이 받아들인 시나리오가 있어 low가 아닙니다: {0}':
    'The evaluation accepted scenarios without execution evidence, so it is not low: {0}',
  '같은 변경의 시나리오 결과: {0}': 'Scenario results of the same change: {0}',
  '같은 변경의 시나리오 실행 근거: {0}': "Execution evidence of the same change's scenarios: {0}",
  '바뀐 동작에 대응하는 시나리오 결과가 같은 변경에 없습니다.':
    'The same change has no scenario result for the changed behavior.',
  '바뀐 동작: {0}': 'Changed behavior: {0}',
  '수동 처리가 필요합니다.': 'Manual handling is needed.',
  '지정 위치의 변경입니다.': 'It changes a listed location.',
  '등록 검사 또는 필수 CI 제거: {0}': 'Removed registered checks or required CI: {0}',
  '테스트 단언 삭제: {0}': 'Deleted test assertions: {0}',
  'CI 수정 라운드가 CI 정의·검사·테스트를 바꿈: {0}':
    'The CI fix round changed a CI definition, check or test: {0}',
  '리뷰가 약화를 지적했습니다.': 'The review pointed out a weakening.',
  '테스트를 지웠습니다: {0}.': 'Tests were deleted: {0}.',
  '테스트 단언을 지우거나 바꿨습니다: {0}.': 'Test assertions were deleted or changed: {0}.',
  '고정 상향 범주를 바꾸었습니다.': 'It changed a fixed escalation category.',
  '{0} 리뷰가 약화가 아님을 기준·head에서 확인되는 근거와 함께 확인하지 않았습니다.':
    '{0} The review did not confirm, with evidence found in the base and the head, that this is not a weakening.',
  '미확인 관점이 있어 high입니다.': 'It is high because a perspective is unknown.',
  '고정 상향 범주: {0}': 'Fixed escalation categories: {0}',
  '추가 상향 범주: {0}': 'Additional escalation categories: {0}',
  '약화 변경입니다. Milo는 병합하지 않으며 사람이 직접 병합해야 합니다.':
    'This is a weakening change. Milo does not merge it; a person must merge it.',
  '활성 등급 기준이 없거나 일시정지·보관 상태입니다.':
    'There is no active tier rubric, or it is paused or archived.',
  '수정이 필요한 결함 의심이 있어 low가 아닙니다.': 'It is not low because a suspected defect needs fixing.',
  '바로 머지 범주의 모든 조건을 만족하지 않습니다: {0}':
    'It does not meet every condition of a direct-merge category: {0}',
  '활성 기준에 바로 머지 범주가 없습니다.': 'The active rubric has no direct-merge category.',
  '리뷰 작업의 프로파일 개정 또는 모델이 기준 검증 때와 달라 low를 판정하지 않습니다.':
    'The profile revision or model of the review work differs from when the rubric was validated, so low is not judged.',
  결함: 'Defect',
  '결함 의심 {0}건이 있습니다.': 'Suspected defects: {0}.',
  '기준 커밋부터 있던 기존 결함 {0}건은 등급을 바꾸지 않습니다.':
    'Pre-existing defects in the base commit ({0}) do not change the tier.',
  '사람이 {0}로 올렸습니다.': 'A person raised it to {0}.',

  // domain/reviewtier/tiers.go
  '바뀐 파일이 닿는 업무 요소의 채택 모델 중요도가 모두 low (모델이 중요도를 말하지 않으면 근거가 있는 리뷰 중요도)':
    "Every business element the changed files touch has low importance in the adopted model (if the model gives none, the review's importance with evidence)",
  '그 중요도가 medium. 기준이 핵심으로 지정한 업무 경계·규칙에 닿으면 high, 업무 경계 근거가 없는 파일이 있으면 미확인':
    'That importance is medium. High when it touches a business boundary or rule the rubric marks as core, unknown when a file has no evidence of a business boundary',
  '바로 머지 범주의 허용·제외 경로와 행·파일 수를 실제 차이가 만족하고, 리뷰가 그 범주의 변경 유형과 일치함을 근거와 함께 확인':
    "The actual diff meets the allowed and excluded paths and the line and file counts of a direct-merge category, and the review confirms with evidence that it matches that category's change type",
  '코드를 바꾼 패키지·서비스 단위마다 기준 커밋의 그 단위 안에서 제어 서비스가 확인한 유사 구현을 따름(패키지·서비스 밖 파일은 같은 업무 경계 안의 위치). 새 외부 의존성·새 패키지 경로가 있거나 확인된 유사 구현이 없는 단위가 하나라도 있으면 high':
    'Every package or service whose code changed follows a similar implementation the control service confirmed inside that unit at the base commit (for files outside packages and services, a location in the same business boundary). High when there is a new external dependency or package path, or any unit without a confirmed similar implementation',
  '바뀐 동작의 필수 업무 시나리오가 같은 변경에서 실행 근거로 충족됨':
    'The required business scenarios of the changed behavior are met with execution evidence from the same change',
  '시나리오 결과가 같은 변경에 없거나, 실행 근거 없이 받아들인 시나리오가 있음':
    'The same change has no scenario result, or has a scenario accepted without execution evidence',

  // domain/rules.go
  '새 테스트': 'New test',
  '필수 외부 CI': 'Required external CI',
  '병합 전 검사 불가': 'Cannot be checked before merging',

  // domain/ticket/causes.go
  '분석에 고정한 요청·기준선·소스·업무 모델의 현재 개정을 확인해야 합니다.':
    'The current revisions of the request, baseline, source and business model fixed for the analysis must be confirmed.',
  '분류 근거의 현재 위치·내용·개정을 확인해야 합니다.':
    'The current location, content and revision of the classification evidence must be confirmed.',
  '영향 중요도의 근거를 확인해야 합니다.': 'The evidence for the importance of the effect must be confirmed.',
  '채택된 구현 계약의 근거를 확인해야 합니다.':
    'The evidence for the adopted implementation contract must be confirmed.',

  // domain/ticket/review.go
  '티켓에 비즈니스 의도(이 변경이 왜 필요한지)가 없습니다. 티켓 본문에 적어 주세요.':
    "The ticket has no business intent (why this change is needed). Please add it to the ticket's description.",
  '티켓에 목표(이 변경으로 무엇을 이루는지)가 없습니다. 티켓 본문에 적어 주세요.':
    "The ticket has no goal (what this change achieves). Please add it to the ticket's description.",

  // domain/workflow.go
  '기존 결정과 개발 지침을 검토 가능한 기준선 후보로 보존한다.':
    'Keeps existing decisions and development instructions as a baseline candidate that can be reviewed.',
  '고정한 소스 전체의 검토 범위와 기준선 후보를 반환한다.':
    'Returns the review scope of the whole fixed source and a baseline candidate.',
  '채택된 기준선의 업무 의미를 근거가 있는 모델 후보로 전달한다.':
    'Delivers the business meaning of the adopted baseline as a model candidate with evidence.',
  '고정한 기준선과 소스에 대응하는 온톨로지 후보와 근거를 반환한다.':
    'Returns an ontology candidate and evidence for the fixed baseline and source.',
  '요청과 기존 계약의 차이를 분류하고 확인할 범위를 전달한다.':
    'Classifies how the request differs from the existing contract and delivers the scope to confirm.',
  '고정 요청의 분석 결과와 소스 근거, 검사 후보를 반환한다.':
    "Returns the fixed request's analysis, source evidence and candidate checks.",
  '새 계약이나 계약 변경을 사용자가 검토할 결정 후보로 만든다.':
    'Turns a new contract or a contract change into a decision candidate for the user to review.',
  '분석에 대응하는 결정 후보와 관찰 기준, 선행 결정 참조를 반환한다.':
    'Returns a decision candidate for the analysis, with observable criteria and references to prerequisite decisions.',
  '승인된 범위의 실제 변경과 같은 변경에서 실행한 개발 검사 결과를 전달한다.':
    'Delivers the actual change within the approved scope and the results of the development checks run on it.',
  '고정 분석과 필요한 결정 승인을 확인하고 변경 후보, 검사 결과와 범위 결과를 반환한다.':
    'Confirms the fixed analysis and the approvals it needs, then returns the change candidate, check results and scope result.',
  '고정 실행의 관찰 근거를 검토하고 의미 변경 후보를 반환한다.':
    'Reviews the observed evidence of fixed runs and returns candidate changes of meaning.',
  '업무 경계와 인계·검사·중단을 대조하며 어떤 대상도 승인하지 않는다.':
    'Compares business boundaries with handoffs, checks and stops, and approves nothing.',

  // domain/workscope/context.go
  '개념 식별자가 중복됩니다.': 'A concept identifier is duplicated.',
  '개념의 근거를 고정 소스에서 확인해야 합니다: {0}':
    "The concept's evidence must be confirmed in the fixed source: {0}",
  '관계 식별자가 중복됩니다: {0}': 'A relation identifier is duplicated: {0}',
  '관계가 가리키는 개념이 없습니다: {0}': 'The concept a relation points to does not exist: {0}',
  '관계의 근거를 고정 소스에서 확인해야 합니다: {0}':
    "The relation's evidence must be confirmed in the fixed source: {0}",
  '코드와 승인 문서가 이 업무 의미를 서로 다르게 말합니다. 어느 의미를 따를지 결정으로 확인해야 합니다: {0}':
    'The code and the approved documents give this business meaning differently. A decision must confirm which one to follow: {0}',
  '업무 경계·규칙·흐름·인계의 검토 범위를 확인해야 합니다.':
    'The review scope of business boundaries, rules, flows and handoffs must be confirmed.',
  '업무 경계 식별자가 없거나 중복됩니다.': 'A business boundary identifier is missing or duplicated.',
  '업무 요소 식별자가 중복됩니다.': 'A business element identifier is duplicated.',
  '업무 의미의 근거 확인이 필요합니다: {0}': 'The evidence of the business meaning needs confirmation: {0}',
  '개념의 소속 업무 경계가 미확인입니다: {0}': "The concept's business boundary is unknown: {0}",
  '대응 관계의 서로 다른 업무 의미를 확인해야 합니다: {0}':
    'The different business meanings of the mapping must be confirmed: {0}',
  '책임 업무 경계가 없습니다: {0}': 'The responsible business boundary does not exist: {0}',
  '실현할 계약을 확인해야 합니다: {0} · {1}': 'The contract to realize must be confirmed: {0} · {1}',
  '실현할 계약 또는 미확인 이유가 없습니다: {0}':
    'There is no contract to realize, nor a reason it is unknown: {0}',
  '관련 ADR의 정확한 계약과 현재 근거를 확인해야 합니다: {0}':
    'The exact contract and current evidence of the related ADR must be confirmed: {0}',
  '규칙이 적용되는 업무 단계가 미확인입니다: {0}': 'The business step the rule applies to is unknown: {0}',
  '업무 단계와 규칙의 대응이 맞지 않습니다: {0}': 'The business step and the rule do not match: {0}',
  '업무 흐름의 선행 단계가 맞지 않습니다: {0}':
    'The prerequisite steps of the business flow do not match: {0}',
  '사건 인계의 책임과 대상이 미확인입니다: {0}':
    'The responsibility and target of the event handoff are unknown: {0}',
  '업무 모델의 분석 범위가 미확인입니다: {0}': 'The analysis scope of the business model is unknown: {0}',
  '실현 계약 미확인': 'Realizing contract unknown',

  // domain/workscope/scope.go
  '현재 기준선과 소스에 대응하는 채택 업무 모델을 확인해야 합니다.':
    'The adopted business model for the current baseline and source must be confirmed.',
  '현재 온톨로지 사용 설정과 작업 범위의 근거 종류가 다릅니다.':
    'The current ontology setting differs from the kind of evidence in the work scope.',
  '영향 중요도의 현재 근거를 확인해야 합니다.':
    'The current evidence for the importance of the effect must be confirmed.',
  '영향받는 업무 경계의 용어·중요도·근거가 채택 모델과 다릅니다.':
    'The terms, importance or evidence of the affected business boundary differ from the adopted model.',
  '영향받는 업무 단계의 인계가 빠졌습니다: {0}': 'A handoff of the affected business step is missing: {0}',
  '채택 업무 모델의 식별자·의미·책임·근거와 다릅니다: {0} {1}':
    "It differs from the adopted business model's identifier, meaning, responsibility or evidence: {0} {1}",
  '업무 경계·규칙·인계·시나리오를 연결한 작업 범위가 없습니다.':
    'There is no work scope that connects business boundaries, rules, handoffs and scenarios.',
  '작업 범위의 구조와 허용된 필드를 확인해야 합니다.':
    'The structure and allowed fields of the work scope must be checked.',
  '요청 진술 근거와 같은 저장소 경로가 있어 근거를 구분할 수 없습니다.':
    'A repository path is the same as the request statement evidence, so the evidence cannot be told apart.',
  '제안 업무 경계의 규칙·단계·인계는 요청 진술을 근거로 결정 확인을 기다려야 합니다: {0}':
    "The rules, steps and handoffs of a proposed business boundary must rest on the request statement and wait for a decision's confirmation: {0}",
  '현재 근거 또는 의미 확인이 필요합니다: {0}': 'The current evidence or meaning needs confirmation: {0}',
  용어: 'Term',
  작업: 'Work unit',
  '공통 범위': 'Shared scope',
  시나리오: 'Scenario',
  '{0} 식별자가 중복됩니다.': '{0}: the identifier is duplicated.',
  '업무 용어의 중요도를 낮추거나 미확인으로 사용할 수 없습니다: {0}':
    'The importance of a business term cannot be lowered or used as unknown: {0}',
  '업무 용어 관계 {0} → {1}': 'Business term relation {0} → {1}',
  '승인한 결정이 포함하지 않은 제안 업무 경계입니다: {0}':
    'The approved decision does not include this proposed business boundary: {0}',
  '승인한 결정이 포함하지 않은 요청 진술 규칙입니다: {0}':
    'The approved decision does not include this request statement rule: {0}',
  '승인한 결정이 포함하지 않은 요청 진술 인계입니다: {0}':
    'The approved decision does not include this request statement handoff: {0}',
  '승인한 결정이 포함하지 않은 요청 진술 단계입니다: {0}':
    'The approved decision does not include this request statement step: {0}',
  '영향받는 업무 규칙·단계와 담당 작업을 확인해야 합니다.':
    'The affected business rules and steps and the work in charge of them must be confirmed.',
  '업무 규칙과 인계를 관찰할 시나리오가 없습니다.':
    'There is no scenario to observe the business rules and handoffs.',
  '업무 경계의 규칙과 담당 책임이 빠졌습니다: {0}':
    'The rules and responsibility of the business boundary are missing: {0}',
  '업무 경계의 근거 있는 용어가 없습니다: {0}': 'The business boundary has no term with evidence: {0}',
  '업무 규칙을 담당하는 작업이 없습니다: {0}': 'No work is in charge of the business rule: {0}',
  '업무 규칙과 적용 단계의 대응이 맞지 않습니다: {0}':
    'The business rule and the steps it applies to do not match: {0}',
  '업무 규칙의 관찰 시나리오가 없습니다: {0}': 'The business rule has no scenario to observe it: {0}',
  '업무 단계를 담당하는 작업이 없습니다: {0}': 'No work is in charge of the business step: {0}',
  '인계를 담당하는 양쪽 작업의 대응이 빠졌습니다: {0}/{1}':
    'The matching work on both sides of the handoff is missing: {0}/{1}',
  '허용된 인계 조건을 수신 작업의 선행 조건으로 확인해야 합니다: {0}':
    'The allowed handoff condition must be confirmed as a prerequisite of the receiving work: {0}',
  '인계의 관찰 시나리오가 없습니다: {0}': 'The handoff has no scenario to observe it: {0}',
  '공통 범위의 책임·규칙·경로 대응을 확인해야 합니다: {0}':
    'The responsibility, rules and paths of the shared scope must be confirmed: {0}',
  '영향 경로가 중복됩니다.': 'An affected path is duplicated.',
  '영향 경로를 담당하는 작업이 없습니다: {0}': 'No work is in charge of the affected path: {0}',
  '공통 변경 경로의 책임과 영향 근거가 빠졌습니다: {0}':
    'The responsibility and evidence of a shared change path are missing: {0}',
  '시나리오의 업무 규칙·인계 대응이 맞지 않습니다: {0}':
    'The business rules and handoffs of the scenario do not match: {0}',
  '시나리오가 참조하는 등록 검사를 확인해야 합니다: {0}':
    'The registered checks the scenario refers to must be confirmed: {0}',
  '인계 시나리오에 양쪽 업무 규칙이 빠졌습니다: {0}/{1}':
    'The handoff scenario lacks the business rules of both sides: {0}/{1}',
  '작업의 책임 업무 경계가 없습니다: {0}': 'The work has no responsible business boundary: {0}',
  '작업의 규칙·단계 소유권을 확인해야 합니다: {0}':
    "The ownership of the work's rules and steps must be confirmed: {0}",
  '작업 범위의 대응이 중복됩니다: {0}': 'A mapping in the work scope is duplicated: {0}',
  '분석한 영향 범위 밖의 작업 경로가 있습니다: {0}': 'There is a work path outside the analyzed effect: {0}',
  '작업이 실현할 담당 계약의 대응과 현재 근거를 확인해야 합니다: {0}':
    'The match and current evidence of the contracts the work realizes must be confirmed: {0}',
  '선행 조건 {0}': 'Prerequisite {0}',
  '작업의 선행 업무 단계가 없습니다: {0}': "The work's prerequisite business step does not exist: {0}",
  '다른 업무 경계의 선행 결과를 받을 인계가 없습니다: {0}':
    'There is no handoff to receive the prerequisite result of another business boundary: {0}',
  '작업의 선행 조건이 빠졌습니다: {0}/{1}': 'A prerequisite of the work is missing: {0}/{1}',
  '작업의 인계 대응이 맞지 않습니다: {0}/{1}': "The work's handoffs do not match: {0}/{1}",
  '병합 전 검사 불가로 표시한 시나리오의 이유를 확인해야 합니다: {0}':
    'The reason a scenario is marked as not checkable before merging must be confirmed: {0}',
  '시나리오의 검사 방법 근거를 현재 저장소에서 확인해야 합니다: {0}':
    "The evidence for the scenario's check method must be confirmed in the current repository: {0}",
  '시나리오의 병합 전 검사 방법과 그것이 가능하다는 저장소 근거를 확인해야 합니다: {0}':
    "The scenario's pre-merge check method, and the repository evidence that it is possible, must be confirmed: {0}",
  '복구하거나 새로 만드는 동작을 유지되는 동작으로 표시한 시나리오입니다. 바뀌는 동작으로 표시해야 합니다: {0}':
    'The scenario marks behavior it restores or creates as behavior that stays. It must be marked as behavior that changes: {0}',
  '채택된 계약과 실제 동작의 차이에 대한 근거가 없습니다.':
    'There is no evidence of a difference between the adopted contract and the actual behavior.',
  '계약과 실제 동작의 차이 및 복구 시나리오를 확인해야 합니다: {0}':
    'The difference between the contract and the actual behavior, and the scenario that restores it, must be confirmed: {0}',

  // Texts joined from parts, and those of packages/core
  '회귀 사례가 있습니다: {0}': 'There are cases with a regression: {0}',
  '약화 변경이 있습니다: {0}': 'There are weakening changes: {0}',
  '약화 여부를 사람이 확인해야 하는 변경이 있습니다: {0}':
    'There are changes a person must check for weakening: {0}',
  '등록 검사 제거·변경: {0}': 'Removed or changed registered checks: {0}',
  '필수 외부 CI 제거: {0}': 'Removed required external CI: {0}',
  '강제 방식: {0}': 'enforced by: {0}',
  '지침 문장만으로 고칠 수 없음': 'cannot be fixed with guidance only',
  '개선 묶음': 'improvement batch',
  '개선 요청': 'improvement request',
  '팩토리 카나리': 'Factory canary',
  '{0}회차': 'round {0}',
  '승인 {0}/{1}': 'approvals {0}/{1}',
  '{0} Milo가 기준선 커밋의 격리 환경에서 확인해 통과한 검사만 등록했습니다.':
    '{0} Milo registered only the checks that passed in an isolated environment at the baseline commit.',
  'Milo가 기준선 커밋의 격리 환경에서 확인해 통과한 검사만 등록했습니다.':
    'Milo registered only the checks that passed in an isolated environment at the baseline commit.',
  '통과한 검사가 없어 등록한 검사가 없습니다(검사 없음).':
    'No check passed, so none is registered (no checks).',
  '제외한 검사:': 'Excluded checks:',
  '하네스 후보가 같은 파일을 여러 번 변경합니다: {0}':
    'The harness candidate changes the same file more than once: {0}',
  '하네스 후보에 필요한 산출물이 없습니다: {0}': 'The harness candidate lacks a required output: {0}',
  'AGENTS.md나 개발 안내에 등록된 개발 검사 명령이 없습니다: {0}':
    'AGENTS.md or the development guide lacks a registered development check command: {0}',
  '승인된 결정 문서의 삭제는 별도 결정이 필요합니다: {0}':
    'Deleting an approved decision document needs a separate decision: {0}',
  '승인된 결정 문서의 변경은 별도 결정이 필요합니다: {0}':
    'Changing an approved decision document needs a separate decision: {0}',
  '필수 실행 근거가 미완료여서 변경 불필요로 확정할 수 없습니다. {0}':
    'Required execution evidence is incomplete, so it cannot be settled that no change is needed. {0}',
  '{0} 실행 방식의 변경은 여러 요청에서 반복된 원인을 묶은 패턴 리뷰에서 다룹니다.':
    '{0} Changes to how work is done are handled in a pattern review, which groups causes repeated across requests.',
  '업무 규칙의 리뷰 근거가 없습니다: {0}': 'The business rule has no review evidence: {0}',
  '업무 인계의 리뷰 근거가 없습니다: {0}': 'The business handoff has no review evidence: {0}',
  '검토 가능한 의미 차이가 없습니다: {0}': 'There is no difference of meaning to review: {0}',
  '{0} 실패 원인 유형과 맞지 않아 변경 후보에서 제외했습니다: {1}':
    '{0} Left out of the change candidates because they do not fit the kind of cause: {1}',
  '{0} 지침 미준수 원인의 프로파일 후보가 등록 검사를 제안하지도, 기계적 검사를 택하지 않은 이유를 남기지도 않아 변경 후보에서 제외했습니다: {1}':
    '{0} Left out of the change candidates because, for an instruction that was not followed, the profile candidate neither proposes a registered check nor says why no mechanical check was chosen: {1}',
  '{0} 지침 문장으로 고친 뒤 다시 나온 원인의 프로파일 후보가 검사를 제안하지도, 기계적 검사를 택하지 않은 이유를 남기지도 않아 변경 후보에서 제외했습니다: {1}':
    '{0} Left out of the change candidates because, for a cause that came back after guidance addressed it, the profile candidate neither proposes a check nor says why no mechanical check was chosen: {1}',
  '{0} 지침 문장으로 고친 뒤 다시 나온 원인을 기계적으로 확인할 수 없다는 후보는 개선 묶음에 넣지 않고 관리자 확인 대기로 보냅니다: {1}':
    '{0} Candidates that say a cause that came back after guidance addressed it cannot be checked mechanically are left out of the improvement batch and wait for an administrator: {1}',
  'Milo가 확인해야 할 원인만 남아 티켓 리뷰 판정을 기록하지 않았습니다. 남은 한도 안에서 다시 리뷰합니다. 원인:{0}':
    'Only causes Milo itself must verify remained, so no ticket review verdict was recorded. It is reviewed again within the remaining limits. Causes:{0}',
  '영향받는 대상을 고정 소스에서 확인해야 합니다: {0}':
    'What is affected must be confirmed in the fixed source: {0}',
  '업무 경계·용어·작업 범위는 요청 진술만으로 정할 수 없습니다: {0}':
    'Business boundaries, terms and work scope cannot be set from the request statement alone: {0}',
  '닿는 업무 경계 {0} · 중요도 {1} (리뷰 근거)':
    "Business boundaries touched: {0} · importance {1} (from the review's evidence)",
  '{0}와 {1}': '{0} and {1}',
  '바로 머지 범주 low-examples: 최대 {0}행 · {1}개 파일 — low 예시의 최댓값.':
    'Direct-merge category low-examples: at most {0} {0|line|lines} · {1} {1|file|files} — the largest values of the low examples.',
  '바로 머지 범주 low-examples: 최대 {0}행 · {1}개 파일 — low 예시의 최댓값은 {2}행 · {3}개 파일이며 범주 조건은 1 이상입니다.':
    'Direct-merge category low-examples: at most {0} {0|line|lines} · {1} {1|file|files} — the largest values of the low examples are {2} {2|line|lines} · {3} {3|file|files}, and a category condition is at least 1.',
  '경로는 low 예시가 바꾼 파일이며, 허용 영향은 기본값(documentation)이므로 검토해야 합니다.':
    'Its paths are the files the low examples changed, and its allowed effects are the default (documentation), so they need review.',
  '타입 검사': 'type check',
  린트: 'lint',
  테스트: 'test',
  '아키텍처 검사': 'architecture check',
  빌드: 'build',
  기타: 'other',
  '정적 검사(타입 검사 또는 린트)': 'a static check (type check or lint)',
  '평가 부정확 지적: {0}': 'Inaccurate evaluation finding: {0}',
  '평가 부정확으로 보관합니다.': 'Archived as an inaccurate evaluation.',
}
