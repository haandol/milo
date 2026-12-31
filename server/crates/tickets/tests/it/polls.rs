//! A periodic poll that a pass follows: what each page brought is written in a turn that the pass gives.

use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::EventConnection;
use ctx::Ctx;
use domain::Code;
use records::{listed, put};
use replaytest::failure;
use store::{PAGE_SIZE, atomic};
use tickets::{Intake, PollLanding, WriteTurn};

use crate::recording::{Case, SERVICES, World};

/// A pass that gives a turn for each page, or that let the poll go.
#[derive(Default)]
struct Pass {
    is_over: bool,
    followed: Mutex<Followed>,
}

/// What the pass was asked and told.
#[derive(Clone, Debug, Default, PartialEq)]
struct Followed {
    turns: usize,
    sent: usize,
    took: Vec<usize>,
}

impl Pass {
    fn follow(&self, follow: impl FnOnce(&mut Followed)) {
        follow(&mut self.followed.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn followed(self) -> Followed {
        self.followed.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl PollLanding for Pass {
    async fn turn(&self, ctx: &Ctx) -> Result<WriteTurn> {
        self.follow(|followed| followed.turns += 1);
        if self.is_over { Err(Code::NotReady.into()) } else { Ok(WriteTurn::new(ctx)) }
    }

    fn sending(&self) {
        self.follow(|followed| followed.sent += 1);
    }

    fn took(&self, count: usize) {
        self.follow(|followed| followed.took.push(count));
    }
}

fn pages(case: &Case) -> usize {
    case.tracker.iter().filter(|question| question.operation == "poll").count()
}

/// A recorded periodic poll that took events in.
fn recorded_poll() -> &'static Case {
    SERVICES.find(|case| {
        let took_events = case.result.as_number().is_some_and(|count| count > 0.0);
        case.call == "pollScheduled" && took_events && pages(case) > 0 && case.hooks.is_empty()
    })
}

/// The poll writes what one without a pass writes, each page's events and cursor in one turn. The pass is told before each
/// page's request, and of what each page took in.
#[tokio::test]
async fn a_poll_writes_each_page_in_a_turn_of_its_pass() {
    let case = recorded_poll();
    let Some(world) = World::start(&SERVICES, case, |all| all).await else { return };
    let (intake, pass) = (Intake::new(world.context.clone(), None), Pass::default());
    let polled = intake.poll_scheduled(&world.ctx, &case.arg("id"), case.until(), Some(&pass)).await;
    let count = polled.unwrap();
    assert_eq!(Some(count as f64), case.result.as_number());
    world.expect_state(case.after).await;
    let followed = pass.followed();
    let pages = pages(case);
    assert_eq!((followed.turns, followed.sent, followed.took.len()), (pages, pages, pages));
    assert_eq!(followed.took.iter().sum::<usize>(), count);
    assert!(world.tracker.differences().is_empty(), "{:?}", world.tracker.differences());
}

/// A pass during whose first turn another poll records its own page of the same connection.
struct Overtaken<'a>(&'a World);

#[async_trait]
impl PollLanding for Overtaken<'_> {
    async fn turn(&self, ctx: &Ctx) -> Result<WriteTurn> {
        let World { store, .. } = self.0;
        let [connection] = &listed::<EventConnection>(ctx, &**store, None).await?[..] else {
            panic!("one connection")
        };
        let moved = connection.object().clone().with("cursor", "of another poll");
        let revision = connection.value.revision;
        atomic(&**store, ctx, |ctx| {
            let moved = moved.clone();
            async move { put::<EventConnection>(&ctx, &**store, moved, revision).await }
        })
        .await?;
        Ok(WriteTurn::new(ctx))
    }

    fn sending(&self) {}

    fn took(&self, _: usize) {}
}

/// The page's events are taken in all the same; the connection is the other poll's, and nothing says this one moved it.
#[tokio::test]
async fn a_poll_that_another_one_overtook_records_no_page() {
    let case = SERVICES.find(|case| {
        case.call == "pollScheduled" && case.failure.is_none() && pages(case) == 1 && case.hooks.is_empty()
    });
    let Some(world) = World::start(&SERVICES, case, |all| all).await else { return };
    let intake = Intake::new(world.context.clone(), None);
    let landing = Overtaken(&world);
    intake.poll_scheduled(&world.ctx, &case.arg("id"), case.until(), Some(&landing)).await.expect("a poll");
    let connections = listed::<EventConnection>(&world.ctx, &*world.store, None).await.expect("the connection");
    assert_eq!(connections[0].value.cursor.as_deref(), Some("of another poll"));
    let entries = world.store.history(&world.ctx, &connections[0].value.project_id, 0, PAGE_SIZE).await;
    let entries = entries.expect("the audit entries");
    assert!(entries.iter().all(|entry| entry.action != "events.polled"), "{entries:?}");
}

/// A poll its pass let go ends at its first page: it takes nothing in and records nothing, not even its failure.
#[tokio::test]
async fn a_poll_ends_where_its_pass_refuses_the_turn() {
    let case = recorded_poll();
    let Some(world) = World::start(&SERVICES, case, |all| all).await else { return };
    let (intake, pass) = (Intake::new(world.context.clone(), None), Pass { is_over: true, ..Pass::default() });
    let refused = intake.poll_scheduled(&world.ctx, &case.arg("id"), case.until(), Some(&pass)).await;
    assert_eq!(failure(&refused.unwrap_err()), "not_ready");
    assert_eq!(world.tracker.asked(), 1);
    // The turn for the page was refused, and then the one for the failure.
    assert_eq!(pass.followed(), Followed { turns: 2, sent: 1, took: Vec::new() });
    world.expect_state(case.before).await;
}
