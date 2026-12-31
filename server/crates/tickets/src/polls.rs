//! The polls of tracker connections: page after page, each page's events taken in before the cursor moves past them.

use std::error::Error as StdError;
use std::{any::Any, fmt};

use async_trait::async_trait;
use base::{Error, Result};
use cstore::{EventConnection, EventPollSweep, Role};
use ctx::Ctx;
use domain::{Code, Failure, ensure};
use events::{PollOptions, PollResult};
use jsjson::{Object, Value, obj};
use platform::source_credential;
use records::{Entry, put, required};
use store::atomic;
use work_domain::tickets::polled_tracker;

use crate::Intake;
use crate::settings::capabilities;

/// How long one poll of a connection may read pages, every provider request of it included: an administrator's poll and
/// a connection's periodic one. However slow or unresponsive a tracker is, its poll ends within it; a poll that reads a
/// large tracker goes on at a later one, from the cursor its last page recorded.
pub const POLL_READ_MS: i64 = 20_000;

/// The right to write what a read brought back. It ends when this is dropped.
pub struct WriteTurn {
    /// What every write of the turn goes through: it carries the lease the writes are made under.
    pub ctx: Ctx,
    /// Tells whoever gave the turn that it ended.
    _held: Option<Box<dyn Any + Send>>,
}

impl WriteTurn {
    /// A turn nothing waits for.
    pub fn new(ctx: &Ctx) -> WriteTurn {
        WriteTurn { ctx: ctx.clone(), _held: None }
    }

    /// A turn that keeps `held` until it ends.
    pub(crate) fn holding(ctx: Ctx, held: impl Send + 'static) -> WriteTurn {
        WriteTurn { ctx, _held: Some(Box::new(held)) }
    }
}

/// How a pass follows the periodic poll it started: what the poll writes is written in turns the pass gives, under its
/// lease.
#[async_trait]
pub trait PollLanding: Send + Sync {
    /// Waits for the turn to write what one page brought, or the poll's failure. Refused once the pass let the poll go.
    async fn turn(&self, ctx: &Ctx) -> Result<WriteTurn>;

    /// The request of a page goes to the tracker now.
    fn sending(&self);

    /// A page took in this many events.
    fn took(&self, count: usize);
}

async fn write_turn(ctx: &Ctx, landing: Option<&dyn PollLanding>) -> Result<WriteTurn> {
    match landing {
        Some(landing) => landing.turn(ctx).await,
        None => Ok(WriteTurn::new(ctx)),
    }
}

/// An event outside the ticket event contract: `invalid_input` for the caller who takes it in, and for the poll that read
/// it a failure of its provider.
#[derive(Debug)]
pub(crate) struct ForeignEvent;

impl fmt::Display for ForeignEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the event does not match the ticket event contract")
    }
}

impl StdError for ForeignEvent {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        const REFUSED: Failure = Failure { code: Code::InvalidInput };
        Some(&REFUSED)
    }
}

/// The bounded category a failed poll records: a public failure's own, `provider_unavailable` for any other.
fn poll_failure(error: &Error) -> Code {
    let public = error.find::<Failure>().filter(|_| !error.has::<ForeignEvent>());
    public.map_or(Code::ProviderUnavailable, |failure| failure.code)
}

/// Whether no other poll moved the connection on since it was read: it has the same cursor and sweep.
fn same_poll(latest: &EventConnection, read: &EventConnection) -> bool {
    latest.cursor == read.cursor && latest.poll_sweep.get() == read.poll_sweep.get()
}

fn sweep_object(sweep: &EventPollSweep) -> Object {
    obj! { "from" => &sweep.from, "to" => &sweep.to, "after" => Value::or_null(sweep.after.as_ref()) }
}

impl Intake {
    /// Polls the connection under the authority of the actor, a project administrator, and answers how many of the events
    /// it read became work.
    ///
    /// It reads page after page, each from the cursor or the sweep the page before recorded, until the tracker has no
    /// changes after them or until `until`, in milliseconds since the epoch, or [`POLL_READ_MS`] from now. Every provider
    /// request ends by then, and a further page begins only while more time is left than the page before took, so a page
    /// is rarely cut short. A page's events are taken in before its cursor and sweep are recorded with the connection, so
    /// a poll cut short loses nothing it accepted. A poll that finds them moved by another one leaves the rest to that
    /// one.
    ///
    /// A failed read, one the time ran out for included, records only its bounded category and time and keeps the cursor.
    /// With a landing every write is made in a turn it gives, and a poll that is refused one ends there.
    pub async fn poll(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        id: &str,
        until: Option<i64>,
        landing: Option<&dyn PollLanding>,
    ) -> Result<usize> {
        let context = &*self.context;
        let until = until.unwrap_or_else(|| context.now() + POLL_READ_MS);
        let connection = required::<EventConnection>(ctx, &*context.store, id).await?.value;
        context.project(ctx, actor_id, &connection.project_id, Role::Admin).await?;
        let is_polled = connection.enabled && polled_tracker(capabilities(context, connection.provider));
        ensure(is_polled, Code::NotReady)?;
        let read = self.read_pages(ctx, actor_id, connection, until, landing).await;
        if let Err(error) = &read {
            self.record_poll_failure(ctx, id, poll_failure(error), landing).await;
        }
        read
    }

    /// The periodic poll of a connection, under its owner's current authority, a human administrator's for a connection
    /// the installation agent made (see [`platform::Context::on_behalf_of`]). An owner who can no longer be used, or no
    /// longer administers the project, fails the poll as the provider would: the category and the time are recorded with
    /// the connection, so that its next periodic poll waits a full interval.
    pub async fn poll_scheduled(
        &self,
        ctx: &Ctx,
        id: &str,
        until: Option<i64>,
        landing: Option<&dyn PollLanding>,
    ) -> Result<usize> {
        let connection = required::<EventConnection>(ctx, &*self.context.store, id).await?.value;
        match self.poll_owner(ctx, &connection).await {
            Ok(actor_id) => self.poll(ctx, &actor_id, id, until, landing).await,
            Err(error) => {
                self.record_poll_failure(ctx, id, poll_failure(&error), landing).await;
                Err(error)
            }
        }
    }

    /// The administrator a connection's periodic poll acts as.
    async fn poll_owner(&self, ctx: &Ctx, connection: &EventConnection) -> Result<String> {
        let context = &*self.context;
        let actor = context.on_behalf_of(ctx, &connection.owner_id, &connection.project_id).await?;
        context.project(ctx, &actor.id, &connection.project_id, Role::Admin).await?;
        Ok(actor.id)
    }

    async fn read_pages(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        connection: EventConnection,
        until: i64,
        landing: Option<&dyn PollLanding>,
    ) -> Result<usize> {
        let context = &*self.context;
        let events = context.events.as_deref().ok_or(Code::NotReady)?;
        let secret = context.store.secret(ctx, &connection.project_id, &connection.credential_id).await?;
        let credential = source_credential(secret);
        let (mut current, mut count, mut took) = (Some(connection), 0, 0);
        while let Some(read) = &current
            && until - context.now() > took
        {
            let began = context.now();
            if let Some(landing) = landing {
                landing.sending();
            }
            let options = PollOptions { now: began, timeout_ms: Some(until - began) };
            let page = events.poll(ctx, read, &credential, options).await?;
            let turn = write_turn(ctx, landing).await?;
            let (taken, recorded) = self.take_page(&turn.ctx, actor_id, read, &page).await?;
            drop(turn);
            count += taken;
            if let Some(landing) = landing {
                landing.took(taken);
            }
            if !page.more {
                break;
            }
            current = recorded;
            took = context.now() - began;
        }
        Ok(count)
    }

    /// Takes the page's events in and then records its cursor and sweep with the connection. Answers how many became work
    /// and the connection as recorded; None when another poll moved it on.
    async fn take_page(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        read: &EventConnection,
        page: &PollResult,
    ) -> Result<(usize, Option<EventConnection>)> {
        let mut taken = 0;
        for event in &page.events {
            if self.receive(ctx, &read.id, event).await?.is_some() {
                taken += 1;
            }
        }
        let (context, store) = (&*self.context, &*self.context.store);
        let EventConnection { id, project_id, .. } = read;
        let write = context.write_once(ctx, actor_id, project_id, "events.polled", id, |ctx| async move {
            context.project(&ctx, actor_id, project_id, Role::Admin).await?;
            let latest = required::<EventConnection>(&ctx, store, id).await?;
            if !same_poll(&latest.value, read) {
                return Ok((None, false));
            }
            let record = latest.object().clone();
            let record = record
                .with("cursor", Value::or_null(page.cursor.as_ref()))
                .with("pollSweep", Value::or_null(page.sweep.get().map(sweep_object)))
                .with("lastPolledAt", context.now())
                .with("lastError", Value::Null)
                .with("updatedAt", context.now());
            let recorded: Entry<EventConnection> = put(&ctx, store, record, latest.value.revision).await?;
            Ok((Some(recorded.value), true))
        });
        Ok((taken, write.await?.0))
    }

    /// Records a failed poll's category and time with the connection. A pass that let the poll go records nothing more of
    /// it, and a record that cannot be written is left to the next poll.
    async fn record_poll_failure(&self, ctx: &Ctx, id: &str, failure: Code, landing: Option<&dyn PollLanding>) {
        let Ok(turn) = write_turn(ctx, landing).await else { return };
        let (context, store) = (&*self.context, &*self.context.store);
        let write = atomic(store, &turn.ctx, |ctx| async move {
            let current = required::<EventConnection>(&ctx, store, id).await?;
            let record = current.object().clone();
            let record = record.with("lastPolledAt", context.now()).with("lastError", failure.as_str());
            put::<EventConnection>(&ctx, store, record, current.value.revision).await
        });
        let _ = write.await;
    }
}
