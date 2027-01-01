//! Two processes over the same records: the dispatcher's, whose scheduled passes end at their handoff whatever read or
//! write they started beside their ticks, and the conductor step's, which runs the passes of the notifications.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base::Result;
use control::{BACKGROUND_LEASE, LeaseStore, PassOptions, Status};
use control_testkit::{Dispatch, Gate, PortCall, World, assert_holds, at, on_paused_clock, recorded, text_at};
use cstore::{EventConnectionWriteAccessState, TicketStatusRecordStage};
use events::{TicketAccess, TicketReviewOutcome, TicketWrite, TicketWriteOutcome};
use futures::FutureExt;
use jsjson::{Object, Value};
use store::Kind;

use crate::scene::{LATENCY_MS, numbered};

/// What the writes of both processes left on the tickets of a tracker. A write finds Milo's comment by its id or its
/// marker, and makes one when the ticket carries none.
#[derive(Default)]
pub struct Board(Mutex<BoardState>);

#[derive(Default)]
struct BoardState {
    comments: Vec<Comment>,
    moves: Vec<TicketStatusRecordStage>,
    /// Holds the next write back.
    gate: Option<Gate>,
    is_holding: bool,
}

struct Comment {
    id: String,
    object_id: String,
    body: String,
}

impl Board {
    /// The board of the world's tracker, whose credential may write.
    pub fn of(world: &World) -> Arc<Board> {
        let board = Arc::new(Board::default());
        world
            .tracker
            .access
            .set(|_| Ok(TicketAccess { state: EventConnectionWriteAccessState::Confirmed, reason: None }));
        let writing = board.clone();
        world.tracker.written.wait(move |write| {
            let board = writing.clone();
            async move { board.write(write).await }
        });
        world.tracker.reviewed.set(|_| Ok(TicketReviewOutcome::Written));
        board
    }

    fn state(&self) -> MutexGuard<'_, BoardState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets the next write be on its way until the gate opens.
    fn hold_next(&self) -> Gate {
        let gate = Gate::closed();
        self.state().gate = Some(gate.clone());
        gate
    }

    async fn write(&self, write: TicketWrite) -> Result<TicketWriteOutcome> {
        let gate = self.state().gate.take();
        if let Some(gate) = gate {
            self.state().is_holding = true;
            gate.passed().await;
            self.state().is_holding = false;
        }
        let mut state = self.state();
        let transitioned = write.stage.is_some();
        state.moves.extend(write.stage);
        let is_recorded = |comment: &Comment| Some(&comment.id) == write.comment_id.as_ref();
        let is_marked =
            |comment: &Comment| comment.object_id == write.object_id && comment.body.contains(&write.marker);
        let comments = &state.comments;
        let found = comments.iter().position(is_recorded).or_else(|| comments.iter().position(is_marked));
        let body = write.body.to_string();
        let comment_id = match found {
            Some(found) => {
                state.comments[found].body = body;
                state.comments[found].id.clone()
            }
            None => {
                let id = format!("comment-{}", state.comments.len() + 1);
                state.comments.push(Comment { id: id.clone(), object_id: write.object_id, body });
                id
            }
        };
        Ok(TicketWriteOutcome { comment_id, transitioned, ..TicketWriteOutcome::default() })
    }

    /// What the one comment says.
    #[track_caller]
    pub fn comment(&self) -> String {
        let state = self.state();
        let [comment] = &*state.comments else { panic!("{} comments", state.comments.len()) };
        comment.body.clone()
    }

    /// Fails unless a write is on its way.
    #[track_caller]
    fn assert_holding(&self) {
        assert!(self.state().is_holding, "no write is on its way");
    }

    /// Fails unless ticket 701 carries these comments alone.
    #[track_caller]
    fn assert_comments(&self, expected: &[&str]) {
        let state = self.state();
        assert!(state.comments.iter().all(|comment| comment.object_id == "701"));
        assert_eq!(state.comments.iter().map(|comment| &*comment.id).collect::<Vec<_>>(), expected);
    }

    /// Fails unless the ticket was moved to these stages, in this order.
    #[track_caller]
    fn assert_moves(&self, expected: &[TicketStatusRecordStage]) {
        assert_eq!(self.state().moves, expected);
    }
}

struct Processes {
    dispatcher: Arc<Dispatch>,
    conductor_step: World,
}

impl Processes {
    /// Both processes over the records the recorded test began with.
    async fn of(test: &str) -> Option<Arc<Processes>> {
        let case = recorded().case(test);
        let first = case.calls.iter().min_by_key(|call| call.now).expect("a call");
        let world = World::at(first, |all| all).await?;
        world.leases.set_latency(LATENCY_MS);
        world.tracker.set_ticket("701", numbered("In Progress", "701"));
        let conductor_step = world.another();
        Some(Arc::new(Processes { dispatcher: Dispatch::over(world, case), conductor_step }))
    }

    /// Runs a scheduled pass, whose announcements are lost, until its handoff at the latest.
    async fn scheduled(&self) {
        let scheduled_at = Some(self.dispatcher.clock.now());
        let announce: runtime_client::Announce = Arc::new(|_| std::future::ready(Ok(())).boxed());
        let options = PassOptions { scheduled_at, announce: Some(announce), ..PassOptions::default() };
        Box::pin(self.dispatcher.pass(options)).await;
    }

    /// Runs the pass of a notification, which waits for the work it starts beside its tick.
    async fn notified(&self) {
        let status = Box::pin(self.conductor_step.notified_pass()).await;
        assert_eq!(status.expect("a pass that ends"), Status::Dispatched);
    }

    /// Waits for the work that the scheduled passes left beside their ticks.
    async fn settled(&self) {
        self.dispatcher.services.control_loop.settled().await;
    }

    /// Fails unless the record of the ticket's write-back holds these values, and no process is about to write.
    async fn assert_written(&self, expected: &[(&str, Value)]) {
        let status = self.dispatcher.one(Kind::TicketStatuses, |_| true).await;
        assert_holds(&status, &[expected, &[("writer", Value::Null)]].concat());
    }

    fn has_background_lease(&self) -> bool {
        self.dispatcher.leases.held(BACKGROUND_LEASE).is_some()
    }
}

#[test]
fn a_write_left_at_the_handoff_and_one_of_the_other_process_leave_one_comment() {
    on_paused_clock(async || {
        let test =
            "leaves one Milo comment when the other process writes the ticket while a write a scheduled pass left";
        let Some(processes) = Processes::of(test).await else { return };
        let board = Board::of(&processes.dispatcher);
        let gate = board.hold_next();
        processes.scheduled().await;
        board.assert_holding();
        assert!(!processes.has_background_lease(), "the pass kept the lease past its handoff");
        // The other process takes the lease and writes back while that write is on its way.
        processes.notified().await;
        board.assert_holding();
        board.assert_comments(&[]);

        gate.open();
        processes.settled().await;
        board.assert_comments(&["comment-1"]);
        processes.assert_written(&[("commentId", "comment-1".into()), ("stage", "started".into())]).await;
        // Later passes of either process keep that one comment.
        processes.notified().await;
        processes.scheduled().await;
        processes.settled().await;
        board.assert_comments(&["comment-1"]);
        board.assert_moves(&[TicketStatusRecordStage::Started]);
    });
}

#[test]
fn a_scheduled_pass_beside_a_write_of_the_other_process_leaves_one_comment() {
    on_paused_clock(async || {
        let test = "leaves one Milo comment when a scheduled pass comes while the other process";
        let Some(processes) = Processes::of(test).await else { return };
        let board = Board::of(&processes.dispatcher);
        let gate = board.hold_next();
        let notified = tokio::spawn({
            let processes = processes.clone();
            async move { processes.notified().await }
        });
        let dispatcher = &processes.dispatcher;
        dispatcher.clock.pass(1_000).await;
        board.assert_holding();
        // That process holds the background lease until its write lands. It lets it go once its budget is over, the write
        // still being on its way.
        let held = dispatcher.leases.held(BACKGROUND_LEASE).expect("the lease of the other process");
        dispatcher.leases.release_lease(&dispatcher.ctx, &held).await.expect("the lease to let go");
        processes.scheduled().await;
        processes.settled().await;
        board.assert_holding();
        board.assert_comments(&[]);

        gate.open();
        notified.await.expect("the pass of the other process");
        board.assert_comments(&["comment-1"]);
        processes.scheduled().await;
        processes.settled().await;
        board.assert_comments(&["comment-1"]);
        board.assert_moves(&[TicketStatusRecordStage::Started]);
        processes.assert_written(&[("stage", "started".into())]).await;
    });
}

#[test]
fn a_ticket_merged_beside_a_review_write_moves_to_done_after_that_write_and_no_further() {
    on_paused_clock(async || {
        let test = "moves a merged ticket to done after a review write left at a handoff lands";
        let Some(processes) = Processes::of(test).await else { return };
        let dispatcher = &processes.dispatcher;
        let board = Board::of(dispatcher);
        // An earlier write-back left Milo's comment and moved the ticket nowhere.
        processes.assert_written(&[("commentId", "comment-1".into()), ("stage", Value::Null)]).await;
        let left = Comment { id: "comment-1".into(), object_id: "701".into(), body: "Milo".into() };
        board.state().comments.push(left);
        let gate = board.hold_next();
        processes.scheduled().await;
        board.assert_holding();

        // The pull request merges, and the other process writes back meanwhile.
        let recorded = dispatcher.case.asked("source", "pull").filter_map(PortCall::answered).last();
        let merged = recorded.and_then(Value::as_object).expect("a pull request").clone().with("state", "merged");
        dispatcher.source.on("pull").set(move |_| Ok(merged.clone().into()));
        let pull = dispatcher.one(Kind::Pulls, |_| true).await;
        let actor = dispatcher.user(&dispatcher.one(Kind::Users, |_| true).await.text("id")).await;
        let (project_id, pull_id) = (pull.text("projectId"), pull.text("id"));
        let refreshed = dispatcher.services.delivery.refresh(&dispatcher.ctx, &actor, &project_id, &pull_id).await;
        refreshed.expect("the merged pull request");
        processes.notified().await;
        gate.open();
        processes.settled().await;
        board.assert_moves(&[TicketStatusRecordStage::Review]);
        processes.assert_written(&[("stage", "review".into())]).await;

        // The next pass moves it on, and later ones move it no further.
        processes.notified().await;
        processes.assert_written(&[("stage", "done".into())]).await;
        processes.scheduled().await;
        processes.settled().await;
        processes.notified().await;
        board.assert_moves(&[TicketStatusRecordStage::Review, TicketStatusRecordStage::Done]);
        processes.assert_written(&[("stage", "done".into())]).await;
        board.assert_comments(&["comment-1"]);
    });
}

#[test]
fn a_ticket_whose_write_never_ends_is_written_by_the_other_process_once_the_hold_on_it_is_over() {
    on_paused_clock(async || {
        let test = "takes over a ticket whose write was left without an outcome once the hold on it is over";
        let Some(processes) = Processes::of(test).await else { return };
        let board = Board::of(&processes.dispatcher);
        // The process of the scheduled pass ends for good with its write on its way.
        let _never_opened = board.hold_next();
        processes.scheduled().await;
        board.assert_holding();
        processes.notified().await;
        board.assert_comments(&[]);
        processes.dispatcher.clock.pass(16 * 60_000).await;
        processes.notified().await;
        board.assert_comments(&["comment-1"]);
        board.assert_moves(&[TicketStatusRecordStage::Started]);
        processes.assert_written(&[("stage", "started".into())]).await;
    });
}

/// The MILO.md of a snapshot's files.
fn settings_of(snapshot: &Object) -> Option<&Object> {
    let mut files = snapshot.array("files")?.iter().filter_map(Value::as_object);
    files.find(|file| file.text("path") == "MILO.md")
}

/// The snapshot at another commit whose MILO.md sets the polling interval, as some recorded test read that file.
fn at_commit_that_sets(snapshot: &Object, sha: &str, interval: i64) -> Object {
    let content = format!("---\npolling:\n  interval_ms: {interval}\n---\n");
    let asked = recorded().cases.iter().flat_map(|case| case.asked("source", "snapshot"));
    let mut settings = asked.filter_map(PortCall::answered).filter_map(Value::as_object).filter_map(settings_of);
    let settings = settings.find(|file| file.text("content") == content).expect("a recorded MILO.md").clone();
    let mut files = snapshot.array("files").expect("the files").to_vec();
    let is_settings = |file: &&mut Value| file.member("path").as_js().is_some_and(|path| path == "MILO.md");
    *files.iter_mut().find(is_settings).expect("a MILO.md") = settings.into();
    snapshot.clone().with("sha", sha).with("files", files)
}

#[test]
fn a_definition_read_left_at_the_handoff_changes_nothing_once_the_other_process_read_the_head() {
    on_paused_clock(async || {
        let test =
            "keeps the head’s record and polling interval when a read a scheduled pass left at its handoff lands";
        let Some(processes) = Processes::of(test).await else { return };
        let (dispatcher, provider) = (&processes.dispatcher, &processes.dispatcher.provider);
        // Of the two commits the head polls every 10 seconds, which is read as the shortest interval, and the older one
        // every 10 minutes.
        let probes = dispatcher.case.asked("source", "probe").filter_map(PortCall::answered);
        let mut commits: Vec<String> =
            probes.map(|probe| probe.member("branchSha").as_js().expect("a commit").to_string()).collect();
        commits.dedup();
        let [older, head] = &*commits else { panic!("{commits:?}") };
        let snapshot = provider.snapshots().remove(head).expect("the snapshot of the head");
        let settings = settings_of(&snapshot).expect("its MILO.md").text("content");
        assert_eq!(settings, "---\npolling:\n  interval_ms: 10000\n---\n");
        provider.add_snapshot(at_commit_that_sets(&snapshot, older, 600_000));
        provider.move_branch(older);

        // The provider answers the read of the older commit only once the head was read.
        let (gate, asked) = (Gate::closed(), Arc::new(Mutex::new(Vec::new())));
        provider.reading.wait({
            let (gate, asked, older) = (gate.clone(), asked.clone(), older.clone());
            move |sha| {
                asked.lock().unwrap_or_else(PoisonError::into_inner).push(sha.clone());
                let gate = (sha == older).then(|| gate.clone());
                async move {
                    if let Some(gate) = gate {
                        gate.passed().await;
                    }
                    Ok(())
                }
            }
        });
        processes.scheduled().await;
        assert_eq!(*asked.lock().unwrap_or_else(PoisonError::into_inner), [&**older]);
        provider.move_branch(head);
        processes.notified().await;
        let is_product = |definition: &Object| text_at(definition, "goal") == "product";
        let definition = || dispatcher.one(Kind::FactoryDefinitions, is_product);
        let of_head = definition().await;
        assert_holds(&of_head, &[("commit", (&**head).into()), ("status", "applied".into())]);

        gate.open();
        processes.settled().await;
        let unchanged = ["commit", "revision"].map(|path| (path, at(&of_head, path).clone()));
        assert_holds(&definition().await, &unchanged);
        let project_id = text_at(&of_head, "projectId");
        let context = &dispatcher.services.context;
        let operations = projects::project_operations(&dispatcher.ctx, context, &project_id).await;
        assert_eq!(operations.expect("the project's settings").poll_interval_ms, 60_000.0);
    });
}
