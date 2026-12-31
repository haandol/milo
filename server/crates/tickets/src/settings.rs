//! The settings a connection's tickets are judged by.

use base::Result;
use cstore::{EventConnection, EventConnectionWriteAccessState, EventProvider, Nullable, Profile, Project};
use ctx::Ctx;
use events::Capabilities;
use platform::{Context, StateStore};
use records::required;
use workscope::ticket::Tracker;

/// The ticket selection and write-back settings of a profile's factory definition.
pub(crate) fn tracker(profile: &Profile) -> Option<&Tracker> {
    profile.factory.as_ref()?.tracker.as_ref()
}

/// The profile the project works under.
pub(crate) async fn profile_of(ctx: &Ctx, store: &dyn StateStore, project_id: &str) -> Result<Profile> {
    let project = required::<Project>(ctx, store, project_id).await?;
    Ok(required::<Profile>(ctx, store, &project.value.profile_id).await?.value)
}

/// What the tracker of the provider can do; nothing in a context without tracker connectors.
pub(crate) fn capabilities(context: &Context, provider: EventProvider) -> Capabilities {
    context.events.as_ref().map(|events| events.capabilities(provider)).unwrap_or_default()
}

/// Whether a recorded time is set: absent, null and 0 are not.
pub(crate) fn is_set(at: &Nullable<f64>) -> bool {
    at.get().is_some_and(|at| *at != 0.0 && !at.is_nan())
}

/// Whether Milo's ticket review label is a signal on the connection: Milo can write it there. The tracker takes the
/// label and the section, write-back is on for the connection and in the factory definition, and the credential's write
/// permission is confirmed.
///
/// Only there does the label gate a passed ticket: an edit while it is on is recorded but not used, taking it off has
/// the ticket reviewed again, and a passed section is recovered only with it. Elsewhere a changed content is reviewed
/// again as for any ticket.
pub fn label_signal(context: &Context, connection: &EventConnection, tracker: Option<&Tracker>) -> bool {
    let declared = capabilities(context, connection.provider);
    let is_confirmed = connection
        .write_access
        .get()
        .is_some_and(|access| access.state == EventConnectionWriteAccessState::Confirmed);
    connection.enabled
        && declared.write_back
        && declared.ticket_review_section
        && declared.ticket_review_label
        && connection.write_back != Some(false)
        && tracker.and_then(|tracker| tracker.write_back) != Some(false)
        && is_confirmed
}
