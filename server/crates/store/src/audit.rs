//! The audit log.

use base::Result;
use ctx::Ctx;
use domain::{Code, ensure};
use serde::{Deserialize, Serialize};
use table::name::{ACTION, ACTOR, AT, SEQUENCE, TARGET};
use table::{Item, Key, number, ordered, partition, text};

use crate::items::Selection;
use crate::{PAGE_SIZE, Store};

/// The largest integer a JSON number holds exactly for its readers; the audit sequence stays at or below it.
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// One recorded action of a project, in the installation's audit sequence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub sequence: i64,
    pub actor_id: String,
    pub action: String,
    pub target_id: String,
    pub at: i64,
}

impl Store {
    /// Records an action in the transaction; entries take the next numbers of the installation's sequence.
    pub fn audit(&self, ctx: &Ctx, project: &str, actor: &str, action: &str, target: &str, at: i64) -> Result<()> {
        let sequence = self.require_transaction(ctx)?.with(|state| {
            state.sequence += 1;
            state.sequence
        })?;
        ensure(sequence <= MAX_SAFE_INTEGER, Code::NotReady)?;
        let entry = Item::from([
            (SEQUENCE, number(sequence)),
            (ACTOR, text(actor)),
            (ACTION, text(action)),
            (TARGET, text(target)),
            (AT, number(at)),
        ]);
        self.put_item(ctx, Key::audit(project, sequence), entry)
    }

    /// Up to `limit` (1 to [`PAGE_SIZE`]) of the project's audit entries after the sequence `after`, oldest first.
    pub async fn history(&self, ctx: &Ctx, project: &str, after: i64, limit: usize) -> Result<Vec<AuditEntry>> {
        ensure(after >= 0 && (1..=PAGE_SIZE).contains(&limit), Code::InvalidInput)?;
        let partition = partition::audit(project);
        self.entries(ctx, Selection { partition, after: ordered(after), limit: Some(limit), ..Default::default() })
            .await
    }

    /// The project's latest audit entries, up to `limit` (1 to [`PAGE_SIZE`]), newest first.
    pub async fn recent_history(&self, ctx: &Ctx, project: &str, limit: usize) -> Result<Vec<AuditEntry>> {
        ensure((1..=PAGE_SIZE).contains(&limit), Code::InvalidInput)?;
        let partition = partition::audit(project);
        self.entries(ctx, Selection { partition, descending: true, limit: Some(limit), ..Default::default() }).await
    }

    async fn entries(&self, ctx: &Ctx, selection: Selection<'_>) -> Result<Vec<AuditEntry>> {
        let found = self.select(ctx, selection).await?;
        Ok(found
            .iter()
            .map(|entry| AuditEntry {
                sequence: entry.number(SEQUENCE),
                actor_id: entry.text(ACTOR).to_owned(),
                action: entry.text(ACTION).to_owned(),
                target_id: entry.text(TARGET).to_owned(),
                at: entry.number(AT),
            })
            .collect())
    }
}
