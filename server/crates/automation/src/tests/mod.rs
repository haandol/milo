//! Tier processing over the records, provider and runner of recorded calls.
//!
//! They are in the crate, as some recorded calls are of its private parts.

mod boundaries;
mod calls;
mod examples;
mod failed_check;
mod fingerprint;
mod merges;
mod mode;
mod policies;
mod provider;
mod repairs;
mod replay;
mod support;
mod tier_untiered;
mod unclear_merge;
mod under_tier;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Mutex, PoisonError};

use base::Result;
use cstore::TierFacts;
use domain::Code;
use jsjson::Object;
use replaytest::ports::sorted_json;

/// What a test changes inside the service.
#[derive(Default)]
pub(crate) struct Seams {
    faults: Mutex<VecDeque<(String, Code)>>,
    leaves_strength_out: AtomicBool,
}

impl Seams {
    /// Fails, once each and in this order, the records of a pull request with exactly these `changes`, given with the
    /// `failure`'s code.
    fn fail_records(&self, faults: &[Object]) {
        let fault = |fault: &Object| {
            let failure = Code::parse(&fault.text("failure")).expect("a failure's code");
            (sorted_json(fault.member("changes")), failure)
        };
        self.faults.lock().unwrap_or_else(PoisonError::into_inner).extend(faults.iter().map(fault));
    }

    /// Judges from now on without fixing the project's verification strength, as the recorded service did. The recorded
    /// profiles declare no kind of check, so the strength changes no tier, provider call or merge
    /// ([`replay::a_judgment_fixes_the_verification_strength_and_changes_no_tier`]).
    fn leave_strengths_out(&self) {
        self.leaves_strength_out.store(true, SeqCst);
    }

    pub(crate) fn record_fault(&self, changes: &Object) -> Result<()> {
        let mut faults = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
        let is_next = |(expected, _): &mut (String, Code)| *expected == sorted_json(&changes.clone().into());
        faults.pop_front_if(is_next).map_or(Ok(()), |(_, failure)| Err(failure.error()))
    }

    pub(crate) fn leave_strength_out(&self, facts: &mut TierFacts) {
        if self.leaves_strength_out.load(SeqCst) {
            facts.verification_strength = None;
        }
    }
}
