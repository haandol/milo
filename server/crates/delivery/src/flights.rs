//! The publications and read-backs of runs in progress here, which later calls for the same run join.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base::Result;
use cstore::Pull;
use ctx::Ctx;
use domain::Code;
use records::Entry;
use tokio::sync::watch;

/// What a flight does for its run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Flight {
    /// It may write, or read an earlier write back.
    Publication,
    /// It only reads an earlier write back.
    ReadBack,
}

/// The pull request a flight answers with; None while it is in progress.
type Landing = watch::Receiver<Option<Result<Entry<Pull>>>>;

type InProgress = HashMap<(Flight, String), Landing>;

#[derive(Clone, Default)]
pub(crate) struct Flights(Arc<Mutex<InProgress>>);

impl Flights {
    fn in_progress(&self) -> MutexGuard<'_, InProgress> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether any flight of the run is in progress.
    pub(crate) fn has(&self, run_id: &str) -> bool {
        let flights = self.in_progress();
        [Flight::Publication, Flight::ReadBack].iter().any(|kind| flights.contains_key(&(*kind, run_id.to_owned())))
    }

    /// Waits for the run's flight in progress, or for `work`, which becomes its flight. A read-back joins a publication or
    /// another read-back. A publication joins only a publication, since a read-back may answer that nothing was sent.
    ///
    /// The work is a task of its own: what it wrote is recorded even when the caller that started it is cancelled or gives
    /// up, while others may still wait for it. It gets the caller's context without its cancellation, but with its deadline,
    /// after which the process may stop. A caller whose own context ends stops waiting.
    pub(crate) async fn join<Work>(
        &self,
        ctx: &Ctx,
        flight: Flight,
        run_id: &str,
        work: impl FnOnce(Ctx) -> Work,
    ) -> Result<Entry<Pull>>
    where
        Work: Future<Output = Result<Entry<Pull>>> + Send + 'static,
    {
        ctx.check()?;
        let mut landing = self.board(ctx, flight, run_id, work);
        let landed = ctx.run(landing.wait_for(Option::is_some)).await?;
        // A flight that panicked landed nothing.
        landed.ok().and_then(|landed| landed.clone()).unwrap_or_else(|| Err(Code::InternalError.error()))
    }

    fn board<Work>(&self, ctx: &Ctx, flight: Flight, run_id: &str, work: impl FnOnce(Ctx) -> Work) -> Landing
    where
        Work: Future<Output = Result<Entry<Pull>>> + Send + 'static,
    {
        let mut flights = self.in_progress();
        let joined = [Flight::Publication, flight].map(|kind| flights.get(&(kind, run_id.to_owned())).cloned());
        if let Some(landing) = joined.into_iter().flatten().next() {
            return landing;
        }
        let key = (flight, run_id.to_owned());
        let (land, landing) = watch::channel(None);
        flights.insert(key.clone(), landing.clone());
        let departed = Departed { flights: self.clone(), key };
        let uncancelled = ctx.without_cancel();
        let work = work(match ctx.deadline() {
            Some(deadline) => uncancelled.with_deadline(deadline),
            None => uncancelled,
        });
        tokio::spawn(async move {
            let landed = work.await;
            drop(departed);
            land.send_replace(Some(landed));
        });
        landing
    }
}

/// Takes the flight out of those in progress once it is over, also when it panicked.
struct Departed {
    flights: Flights,
    key: (Flight, String),
}

impl Drop for Departed {
    fn drop(&mut self) {
        self.flights.in_progress().remove(&self.key);
    }
}
