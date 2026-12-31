//! How a pull request's state reads to people: what Milo records about its current head's failing required CI or
//! integration, whether that record waits for Milo rather than a person, and how a person's merge stood against the
//! tier's qualified approvals.

use cstore::{Pull, PullMergedByBy, PullState};
use jsjson::format_number;

/// What Milo records about a pull request's current head: left to people, or waiting while Milo reads its own commit on
/// the pull request back. A record of an earlier head is none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeadRecord<'a> {
    pub state: PullState,
    pub reason: &'a str,
}

impl HeadRecord<'_> {
    /// Whether the record waits for Milo's read-back of its own commit rather than for a person.
    pub fn reading_back(&self) -> bool {
        self.state == PullState::OutcomeUnknown
    }
}

/// The record of the current head's failing required CI.
pub fn ci_repair(pull: &Pull) -> Option<HeadRecord<'_>> {
    let record = pull.ci_repair.get().filter(|record| record.head_sha == pull.remote.head_sha)?;
    Some(HeadRecord { state: record.state, reason: &record.reason })
}

/// The record of the current head's integration with its target branch.
pub fn landing(pull: &Pull) -> Option<HeadRecord<'_>> {
    let record = pull.landing.get().filter(|record| record.head_sha == pull.remote.head_sha)?;
    Some(HeadRecord { state: record.state, reason: &record.reason })
}

/// How a person's merge Milo observed stood against the tier's qualified approvals for the merged head; None for a
/// merge Milo made or has not attributed, which a management screen and the dashboard word themselves.
pub fn person_merge(pull: &Pull) -> Option<String> {
    let merged = pull.merged_by.get().filter(|merged| merged.by != PullMergedByBy::Milo)?;
    let Some(required) = merged.required else {
        return Some("사람 병합 · 현재 head의 등급 판정 없음".to_owned());
    };
    let needed = format_number(required);
    let Some(approved) = merged.approved else {
        return Some(format!("사람 병합 · 등급 승인 충족 여부 미확인 (필요 {needed}명)"));
    };
    let met = if approved >= required { "충족" } else { "미충족" };
    Some(format!("사람 병합 · 등급 승인 {met} (자격 승인 {}/{needed})", format_number(approved)))
}
