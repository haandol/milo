//! The reasons and notices Milo shows about review tiers.

/// The one reason Milo's withdrawn tier comment gives while a pull request is reviewed again. A review that then stops
/// keeps its reason in Milo only, so the provider sees a single withdrawal.
pub const REVIEW_AGAIN: &str = "변경·대상 또는 판정 입력이 바뀌어 다시 리뷰합니다.";

/// Why a bootstrap change's pull request gets no tier, re-check, review or merge.
pub const BOOTSTRAP_UNTIERED: &str = "부트스트랩 PR은 리뷰 등급과 Milo 병합 대상이 아니며 사람이 검토·병합합니다.";

/// Why Milo never merges a pull request of the factory canary's work.
pub const CANARY_UNMERGED: &str = "팩토리 카나리의 PR은 Milo가 병합하지 않고 판정 뒤 닫습니다.";

/// Why a head Milo is about to integrate its target into is neither re-checked nor reviewed yet.
pub const INTEGRATE_FIRST: &str = "대상 브랜치를 통합한 뒤 리뷰합니다.";

/// Why Milo sends no merge of a head while an earlier merge of it may still land.
pub const MERGE_UNCLEAR: &str = "이전 병합 요청의 실제 결과를 원격 조회로 먼저 확인해야 합니다.";

/// Why Milo does not merge a GitHub pull request whose branch protection requires fewer approvals than its tier:
/// nothing would stop the merge of an approval withdrawn after Milo counted it.
pub const TIER_UNPROTECTED: &str = "저장소 보호 규칙의 필요 승인 수가 이 등급의 필요 승인 수보다 적어 Milo가 병합하지 않습니다. 보호 규칙의 필요 승인 수를 등급만큼 올리거나 사람이 직접 병합해야 합니다.";

/// Why Milo's tier comment says no tier applies once the project moved to manual review.
pub const MANUAL_ONLY: &str = "처리 모드가 수동 검토로 바뀌어 등급과 근거는 Milo 화면에만 표시합니다.";

/// Why Milo does not merge a CodeCommit pull request whose approval rule is not exactly the one Milo set.
pub const RULE_DIFFERS: &str = "CodeCommit 승인 규칙이 없거나 현재 등급·자격과 다르거나 재정의되었습니다.";

/// Why Milo does not request reviews or merge in a CodeCommit project in apply mode that has no active reviewer.
pub const NO_ACTIVE_REVIEWER: &str =
    "활성 프로젝트 리뷰어가 없어, 리뷰어가 다시 등록될 때까지 Milo가 CodeCommit 리뷰 요청과 병합을 멈춥니다.";

/// Why Milo does not process a pull request no enabled member may reconcile.
pub const NO_RECONCILER: &str = "이 PR을 처리할 권한이 있는 구성원이 없어 Milo가 등급 처리와 병합을 멈춥니다. 요청자나 요청 담당자의 작업 권한, 또는 프로젝트 관리자가 다시 생기면 다음 조정에서 이어 갑니다.";

/// Why Milo neither merges nor lands a pull request of an apply-mode project without an enabled administrator, whose
/// authority its merge, required CI re-runs, CI repair rounds and target integration run under.
pub const NO_ADMINISTRATOR: &str = "활성 프로젝트 관리자가 없어 Milo가 이 PR의 병합과 마무리(필수 CI 재실행·CI 수정 라운드·대상 브랜치 통합)를 멈춥니다. 프로젝트 관리자가 다시 생기면 다음 조정에서 이어 갑니다.";

/// Why the provider enforces no approval for a direct merge of a head that has no Milo rule.
pub const UNENFORCED: &str = "활성 프로젝트 리뷰어도 Milo의 승인 규칙도 없어 이 head에는 CodeCommit 승인 규칙을 둘 수 없습니다. 리뷰어가 다시 등록될 때까지 직접 병합에는 저장소 규칙만 적용되며, Milo는 이 PR을 병합하지 않습니다.";
