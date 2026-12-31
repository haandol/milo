use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base::{Result, bail};
use connectors::providerhttp;
use cstore::{EventConnection, EventConnectionWriteAccessState, EventPollSweep, EventProvider, Nullable};
use ctx::Ctx;
use domain::{Code, code_of, ensure, fail};
use jsjson::JsStr;
use workscope::ticket::SECTION_START;

use crate::adapter::{Adapter, Window, misdeclared};
use crate::port::{
    BeforeTransition, Capabilities, Credential, PollOptions, PollResult, Port, TicketAccess, TicketEvent,
    TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome, Unchanged, iso_time,
};

/// How much before its cursor a poll reads changes again, so that a change at the cursor's own time is not missed.
const OVERLAP_MS: f64 = 1000.0;

/// How long after a change's time, by Milo's clock, the tracker's list surely shows it: the difference between the
/// tracker's clock and Milo's, and the lag of a search index that shows a change only after a later one, both fall
/// within it. An implementation bound, not a provider's guarantee.
///
/// A poll never moves its cursor later than this before the time it read, so every poll reads the changes of the last
/// two minutes again and a change listed late is still read; a window of changes is swept only once it has ended by this
/// long.
pub const POLL_SETTLE_MS: i64 = 2 * 60_000;

/// The port over the adapters of trackers.
pub struct Connector {
    http: Arc<providerhttp::Client>,
    adapters: Vec<Box<dyn Adapter>>,
}

impl Connector {
    /// The connector over these adapters, whose origins `http` may reach. A second adapter for a provider is refused, and
    /// so is one that declares what it does not offer.
    pub fn new(http: Arc<providerhttp::Client>, adapters: Vec<Box<dyn Adapter>>) -> Result<Connector> {
        let mut served = HashSet::new();
        for adapter in &adapters {
            let provider = adapter.provider();
            if !served.insert(provider) {
                bail!("Tracker adapter \"{}\" is already registered.", provider.as_str());
            }
            if let Some(problem) = misdeclared(adapter.as_ref()) {
                bail!("Tracker adapter \"{}\" declares \"{problem}\" inconsistently.", provider.as_str());
            }
        }
        Ok(Connector { http, adapters })
    }

    fn adapter(&self, provider: EventProvider) -> Option<&dyn Adapter> {
        self.adapters.iter().find(|adapter| adapter.provider() == provider).map(Box::as_ref)
    }

    /// Reads the next page of a sweep. The cursor moves to the window's end once the window is read. A page whose last key
    /// is the one it began after is `provider_unavailable`, because the sweep would not move on.
    async fn sweep(
        &self,
        ctx: &Ctx,
        adapter: &dyn Adapter,
        connection: &EventConnection,
        credential: &Credential,
        sweep: &EventPollSweep,
    ) -> Result<PollResult> {
        let sweeper = adapter.sweeper().ok_or(Code::ProviderUnavailable)?;
        let window = Window { from: js::date_parse(&sweep.from), to: js::date_parse(&sweep.to) };
        let page = sweeper.sweep(ctx, connection, credential, window, sweep.after.as_deref()).await?;
        let Some(next) = page.next else {
            let is_later = |cursor: &String| js::date_parse(cursor) > window.to;
            let cursor = connection.cursor.clone().filter(is_later).unwrap_or_else(|| sweep.to.clone());
            return Ok(PollResult { events: page.events, cursor: Some(cursor), more: true, sweep: Nullable::Null });
        };
        ensure(sweep.after.as_ref() != Some(&next), Code::ProviderUnavailable)?;
        Ok(PollResult {
            events: page.events,
            cursor: connection.cursor.clone(),
            more: true,
            sweep: Nullable::Value(EventPollSweep { after: Some(next), ..sweep.clone() }),
        })
    }
}

/// A context that ends within `timeout_ms`, when there is such a limit.
fn ending(ctx: &Ctx, timeout_ms: Option<i64>) -> Ctx {
    match timeout_ms {
        Some(limit) => ctx.with_timeout(Duration::from_millis(limit.clamp(0, i32::MAX.into()) as u64)),
        None => ctx.clone(),
    }
}

#[async_trait]
impl Port for Connector {
    fn capabilities(&self, provider: EventProvider) -> Capabilities {
        self.adapter(provider).map(|adapter| adapter.capabilities()).unwrap_or_default()
    }

    /// Reads one page of the connection's poll from its cursor: the changes from a second before it, oldest first, so
    /// nothing a poll read ever moves on its later pages. A page with changes after it moves the cursor to the newest
    /// change it holds (its changes at that time are read again by the next page); the last page moves it to the newest
    /// change of all. Neither moves it later than [`POLL_SETTLE_MS`] before the poll began: what changed since is read
    /// again by the next poll. A page that reaches past that time ends the poll. A page with changes after it that does
    /// not come oldest change first is `provider_unavailable`.
    ///
    /// A full page that holds nothing after the cursor has more changes at the cursor's time, as the tracker's filter
    /// tells times apart, than a page holds. A window from a second before the cursor's step to a second after it holds
    /// them all, and once that window has ended by [`POLL_SETTLE_MS`] the poll sweeps it, page by page over as many calls
    /// as it takes, in the order of a key of the tracker's own; the cursor then moves to the window's end. Until the
    /// window has ended, the poll reads the same page again at its next turn.
    async fn poll(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        options: PollOptions,
    ) -> Result<PollResult> {
        self.http.validate_origin(&connection.origin)?;
        let adapter = self.adapter(connection.provider).ok_or(Code::NotReady)?;
        let poller = adapter.poller().ok_or(Code::NotReady)?;
        let ctx = &ending(ctx, options.timeout_ms);
        if let Some(sweep) = connection.poll_sweep.get() {
            return self.sweep(ctx, adapter, connection, credential, sweep).await;
        }
        let from = connection.cursor.as_deref().map(js::date_parse);
        let since = from.map(|from| iso_time(js::max(0.0, from - OVERLAP_MS))).transpose()?;
        let page = poller.poll(ctx, connection, credential, since.as_deref()).await?;
        let events = page.events;

        let settle = POLL_SETTLE_MS as f64;
        // The tracker surely listed the changes up to here when the poll began; the cursor never passes it.
        let settled = options.now as f64 - settle;
        let floor = from.unwrap_or(f64::NEG_INFINITY);
        let cursor_at = |time: f64| iso_time(js::max(floor, js::min(time, settled)));

        if !page.more {
            let times = events.iter().map(|event| event.occurred_at).chain(page.through);
            let newest = times.fold(floor, js::max);
            let cursor = newest.is_finite().then(|| cursor_at(newest)).transpose()?;
            return Ok(PollResult { events, cursor, ..PollResult::default() });
        }

        let last = events.last().map(|event| event.occurred_at);
        let through = page.through.or(last);
        let is_ordered = events.is_sorted_by(|a, b| a.occurred_at <= b.occurred_at) && through >= last;
        ensure(is_ordered, Code::ProviderUnavailable)?;
        if let Some(through) = through.filter(|through| from.is_none_or(|from| *through > from)) {
            let cursor = Some(cursor_at(through)?);
            return Ok(PollResult { events, cursor, more: through <= settled, ..PollResult::default() });
        }

        let (Some(from), Some(sweeper)) = (from, adapter.sweeper()) else {
            return fail(Code::ProviderUnavailable);
        };
        let step = sweeper.step_ms();
        let window = Window {
            from: ((from - OVERLAP_MS) / step).floor() * step,
            to: (from / step).floor() * step + step + OVERLAP_MS,
        };
        let cursor = connection.cursor.clone();
        if window.to > settled {
            return Ok(PollResult { events, cursor, ..PollResult::default() });
        }
        let sweep = EventPollSweep { after: None, from: iso_time(window.from)?, to: iso_time(window.to)? };
        Ok(PollResult { events, cursor, more: true, sweep: Nullable::Value(sweep) })
    }

    async fn fetch_issues(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        object_ids: &[String],
        identifiers: &HashMap<String, String>,
        timeout_ms: Option<i64>,
    ) -> Result<Vec<TicketEvent>> {
        self.http.validate_origin(&connection.origin)?;
        let mut seen = HashSet::new();
        let distinct = object_ids.iter().filter(|id| seen.insert(id.as_str()));
        let ids: Vec<String> =
            distinct.filter(|id| (1..=1000).contains(&JsStr::new(id).length())).cloned().collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let fetcher = self.adapter(connection.provider).and_then(Adapter::issue_fetcher).ok_or(Code::NotReady)?;
        fetcher.fetch_issues(&ending(ctx, timeout_ms), connection, credential, &ids, identifiers).await
    }

    async fn ticket_access(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
    ) -> Result<TicketAccess> {
        self.http.validate_origin(&connection.origin)?;
        let answer = |state, reason: &str| Ok(TicketAccess { state, reason: Some(reason.to_owned()) });
        let Some(writer) = self.adapter(connection.provider).and_then(Adapter::ticket_writer) else {
            return answer(EventConnectionWriteAccessState::Denied, "이 공급자는 티켓 반영을 지원하지 않습니다.");
        };
        match writer.ticket_access(ctx, connection, credential).await {
            Ok(access) => Ok(access),
            Err(error) if code_of(&error) == Code::ProviderDenied => {
                answer(EventConnectionWriteAccessState::Denied, "공급자가 접근을 거절했습니다.")
            }
            Err(_) => answer(EventConnectionWriteAccessState::Unknown, "쓰기 권한을 확인하지 못했습니다."),
        }
    }

    async fn ticket_write(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketWrite,
        before: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        self.http.validate_origin(&connection.origin)?;
        ensure(input.body.contains(&input.marker), Code::InvalidInput)?;
        let writer = self.adapter(connection.provider).and_then(Adapter::ticket_writer).ok_or(Code::NotReady)?;
        writer.ticket_write(ctx, connection, credential, input, before).await
    }

    async fn ticket_review(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketReviewWrite,
        unchanged: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        self.http.validate_origin(&connection.origin)?;
        let is_milos = input.section.as_ref().is_none_or(|section| section.contains(SECTION_START));
        ensure(is_milos, Code::InvalidInput)?;
        let reviewer =
            self.adapter(connection.provider).and_then(Adapter::ticket_reviewer).ok_or(Code::NotReady)?;
        reviewer.ticket_review(ctx, connection, credential, input, unchanged).await
    }
}
