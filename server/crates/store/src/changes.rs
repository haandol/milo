use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use ctx::Ctx;

use crate::Kind;

/// The kinds of documents written through a context (see [`with_changes`]): what a request changed, so the API
/// announces only a change the control loop reacts to.
#[derive(Clone, Default)]
pub struct Changes(Arc<Mutex<HashSet<Kind>>>);

/// A context whose document writes ([`crate::Store::put`]) are recorded in the [`Changes`], each once it was written in
/// its transaction. A write whose transaction then fails stays recorded: the caller reads the changes after a success.
pub fn with_changes(ctx: &Ctx) -> (Ctx, Changes) {
    let changes = Changes::default();
    (ctx.with_value(changes.clone()), changes)
}

impl Changes {
    /// Whether a document of a kind that matches was written.
    pub fn wrote(&self, matches: impl Fn(Kind) -> bool) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|kind| matches(*kind))
    }
}

pub fn note_change(ctx: &Ctx, kind: Kind) {
    if let Some(changes) = ctx.value::<Changes>() {
        changes.0.lock().unwrap_or_else(PoisonError::into_inner).insert(kind);
    }
}
