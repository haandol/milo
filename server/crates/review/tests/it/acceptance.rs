//! What a review run's answer becomes.

use std::sync::LazyLock;

use cstore::validate;
use domain::Code;
use jsjson::{Object, Value};
use replaytest::{failure, unzipped};
use review::accept_review;
use serde::Deserialize;
use store::{Credential, Kind, atomic};
use storetest::{State, Table};

use crate::recording::document;
use crate::world::{KINDS, World, replayed};

/// The recorded answers of review runs, with what became of each.
pub static ANSWERS: LazyLock<Vec<Answered>> = LazyLock::new(|| {
    #[derive(Deserialize)]
    struct Recording {
        cases: Vec<Answered>,
    }
    let recording = unzipped(include_bytes!("../../testdata/typescript-review-results.json.gz"));
    jsjson::decode::<Recording>(&recording).expect("the recording").cases
});

#[derive(Clone, Deserialize)]
pub struct Answered {
    pub test: String,
    pub now: f64,
    /// The review run, as stored.
    pub run: Object,
    /// Its worker's answer.
    pub raw: Object,
    pub partial: bool,
    /// The review before the answer.
    pub review: Object,
    pub credential: ProjectCredential,
    /// The id of the review; None when the answer was refused.
    pub result: Option<String>,
    pub failure: Option<String>,
    /// The review the answer left; None when it was refused.
    pub after: Option<Object>,
}

/// The project's credential, which no review may show.
#[derive(Clone, Deserialize)]
pub struct ProjectCredential {
    id: String,
    credential: Credential,
}

impl Answered {
    /// A store that holds the review and the project's credential.
    pub async fn world(&self, table: &Table) -> World {
        let last = self.review.number("revision").expect("a revision") as i64;
        let revision = |revision| document(Kind::Reviews, &self.review, revision);
        let state = State {
            documents: vec![revision(last)],
            revisions: (1..last).map(revision).collect(),
            ..State::default()
        };
        let world = World::on(table, &state, self.now as i64).await;
        let ProjectCredential { id, credential } = &self.credential;
        world.save_secret(&self.run.text("projectId"), id, credential).await;
        world
    }

    /// The recorded failure under today's record contract. A review recorded as written that the contract refuses, such
    /// as one with a proposal that says nothing of a registered check, can no longer be written.
    fn current_failure(&self) -> Option<String> {
        let is_refused = |review: &Object| validate("reviews", review.to_json().as_bytes()).is_err();
        let refused = self.after.as_ref().is_some_and(is_refused).then(|| Code::InternalError.to_string());
        self.failure.clone().or(refused)
    }
}

pub async fn accept(world: &World, answered: &Answered) -> base::Result<String> {
    let store = &*world.store;
    let accept = |ctx| async move {
        accept_review(&ctx, &world.context, &answered.run, &answered.raw, answered.partial).await
    };
    atomic(store, &world.ctx, accept).await
}

/// Accepted answers leave the recorded review byte for byte, and a refused one leaves the review as it was.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_is_accepted_or_refused_as_recorded() {
    let differences = replayed(&ANSWERS, accept_as_recorded).await;
    assert!(
        differences.is_empty(),
        "{} differences\n{}",
        differences.len(),
        differences[..differences.len().min(3)].join("\n")
    );
}

async fn accept_as_recorded(table: &Table, answered: &Answered) -> Vec<String> {
    let world = answered.world(table).await;
    let before = world.records().await;
    let accepted = accept(&world, answered).await;
    let mut differences = Vec::new();
    match (&accepted, answered.current_failure()) {
        (Err(error), Some(wanted)) => {
            // A recorded `thrown` is any failure that is no public one.
            let failure = failure(error);
            if failure.split(':').next() != Some(wanted.as_str()) {
                differences.push(format!("failed with {failure}, want {wanted}"));
            }
            differences.extend(world.records().await.differences(&before, &KINDS));
        }
        (Ok(id), None) => {
            if Some(id) != answered.result.as_ref() {
                differences.push(format!("answered {id}, want {:?}", answered.result));
            }
            let stored = world.store.require(&world.ctx, Kind::Reviews, id).await.expect("the review");
            let stored = String::from_utf8_lossy(&stored);
            let wanted = Value::or_null(answered.after.as_ref()).to_json();
            if stored != wanted {
                differences.push(format!("review\n got {stored}\nwant {wanted}"));
            }
        }
        (outcome, wanted) => differences.push(format!("got {outcome:?}, want {wanted:?}")),
    }
    differences.into_iter().map(|difference| format!("{}: {difference}", answered.test)).collect()
}
