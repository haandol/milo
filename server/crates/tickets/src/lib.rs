//! Tickets: how a tracker's events become work, how a ticket's content is reviewed, how the state of a ticket holds and
//! resumes its work, and how a ticket shows what became of it.

mod baseline_waits;
mod claims;
mod connections;
mod edits;
mod intake;
mod polls;
mod receipts;
mod reconciliation;
mod review_records;
mod reviews;
mod revisions;
mod settings;
mod snapshots;
mod ticket_states;
mod ticket_writes;
mod tracker_reads;
mod view;
mod waits;
mod write_back;

pub use baseline_waits::{awaits_model, baseline_awaits_adoption, prepares_baseline};
pub use claims::{ClaimPick, Claims};
pub use edits::{apply_edits, release_review_hold, work_revision};
pub use intake::{Intake, Removals};
pub use polls::{POLL_READ_MS, PollLanding, WriteTurn};
pub use reconciliation::{AppliedRead, Pending, RunControl, TicketRead, TicketReconciliation, TicketRef};
pub use review_records::{
    Sealed, redacted_review, ticket_review_content, ticket_review_digest, ticket_review_id, ticket_review_seal,
};
pub use reviews::{
    Reviews, labelled_pass, milo_caused_review, needs_ticket_review, passed_ticket_review, record_ticket_review,
    reopen_milo_caused_review, settle_ticket_review, ticket_review_of,
};
pub use settings::label_signal;
pub use tracker_reads::{LANDING_MS, PassReads, ReadKind, ReadSession, TICKET_READ_MS, TrackerReads};
pub use view::{
    AWAITING_BASELINE_NOTICE, AWAITING_MODEL_NOTICE, Children, Stage, TICKET_MARKER, TicketReviewState, TicketView,
    UNAPPLIED_EDIT_NOTICE, ViewedReview, ticket_body, view_ticket,
};
pub use waits::{ticket_keeps_waiting, waits_for_ticket};
pub use write_back::{TicketWriteBack, ticket_status_id};
