//! Deliveries of one event at once.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use base::Result;
use cstore::{EventReceipt, WorkRequest};
use ctx::Ctx;
use futures::future::join_all;
use platform::{Context, Dependencies, StateStore};
use records::listed;
use store::{Boxed, Transactions};
use storetest::Table;
use tickets::Intake;
use tokio::sync::Barrier;

use crate::recording::{SERVICES, World};
use crate::tracker::event_of;

/// The store of one process, whose first transaction commits only once those of the others have read the records too.
struct ReadsWithOthers {
    store: Arc<dyn StateStore>,
    has_met: AtomicBool,
    others: Arc<Barrier>,
}

impl StateStore for ReadsWithOthers {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }
}

impl Transactions for ReadsWithOthers {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            let meeting = move |ctx: Ctx| -> Boxed<'_, Result<()>> {
                Box::pin(async move {
                    operation(ctx).await?;
                    if !self.has_met.swap(true, Ordering::SeqCst) {
                        self.others.wait().await;
                    }
                    Ok(())
                })
            };
            self.store.atomic_dyn(ctx, &meeting).await
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn five_deliveries_of_one_event_at_once_make_one_request() {
    let case = SERVICES.find(|case| {
        case.call == "receive" && case.test.ends_with("commits one logical request for five concurrent deliveries")
    });
    let Some(table) = Table::create().await.map(Arc::new) else { return };
    let mut shared = None;
    let world = World::on(table.clone(), &SERVICES, case, |all| shared.insert(all).clone()).await;
    let (shared, others) = (shared.expect("the dependencies"), Arc::new(Barrier::new(5)));
    let processes = [(); 5].map(|()| {
        let store = apitest::store(&table);
        let store = ReadsWithOthers { store, has_met: AtomicBool::new(false), others: others.clone() };
        let dependencies = Dependencies { store: Arc::new(store), ..shared.clone() };
        Intake::new(Arc::new(Context::new(dependencies).expect("a context")), None)
    });
    let (connection_id, event) =
        (&case.arg("connectionId"), &event_of(case.args.member("event")).expect("an event"));
    let deliver =
        async |process: &Intake| process.receive(&world.ctx, connection_id, event).await.expect("an answer");

    let answers = join_all(processes.iter().map(&deliver)).await;
    let made: Vec<String> = answers.into_iter().flatten().map(|request| request.value.id).collect();
    assert_eq!(made.len(), 1, "{made:?}");
    assert!(deliver(&processes[0]).await.is_none(), "the event was taken in again");
    let requests = listed::<WorkRequest>(&world.ctx, &*world.store, None).await.expect("the requests");
    assert_eq!(requests.iter().map(|request| &request.value.id).collect::<Vec<_>>(), [&made[0]]);
    let receipts = listed::<EventReceipt>(&world.ctx, &*world.store, None).await.expect("the receipts");
    let named: Vec<_> = receipts.iter().map(|receipt| receipt.value.request_id.as_ref()).collect();
    assert_eq!(named, [Some(&made[0])]);
}
