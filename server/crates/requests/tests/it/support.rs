//! The recorded behaviour in `testdata/`, and services over a store that holds one of its states.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use base::{Error, Result};
use cstore::{Decision, Membership, RequestSourceProvider, Role, User, WorkRequest};
use ctx::Ctx;
use domain::Failure;
use jsjson::{Object, Value, obj};
use platform::{Context, Dependencies, membership_id};
use records::{Entry, listed, required};
use requests::{Requests, TicketReviews, relevant_decision_basis};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use store::{Credential, Kind, Store, atomic};
use storetest::{Document, State, Table};

use crate::approvals::StoredApprovals;
use crate::source::Provider;

/// The credential recorded with the project, which no record or answer shows.
pub const SOURCE_SECRET: &str = "fixture-source-secret";

/// The user every recorded call was made by, an administrator of its project.
pub const ACTOR: &str = "admin";

/// What the request services answered and wrote for the records of an earlier state.
#[derive(Deserialize)]
pub struct Recording {
    /// The time of every call.
    now: i64,
    /// The records by kind.
    pub states: Vec<HashMap<String, Vec<Object>>>,
    pub cases: Vec<Case>,
}

/// A recorded call.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Case {
    pub name: String,
    pub call: String,
    pub args: Object,
    /// The version the source's branch is at.
    branch_sha: String,
    secrets: Vec<Secret>,
    /// The state it was made in.
    pub before: usize,
    pub result: Value,
    pub failure: Option<String>,
    /// The state it left; None when it changed nothing.
    pub after: Option<usize>,
    pub audits: Vec<RecordedAudit>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Secret {
    project_id: String,
    id: String,
    credential: Credential,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedAudit {
    pub project_id: String,
    pub actor_id: String,
    pub action: String,
    pub target_id: String,
    pub at: i64,
}

impl Case {
    /// Puts the source's branch at another version.
    pub fn move_branch(&mut self, sha: &str) {
        sha.clone_into(&mut self.branch_sha);
    }
}

pub fn recording() -> &'static Recording {
    static RECORDING: LazyLock<Recording> = LazyLock::new(|| {
        jsjson::decode(include_bytes!("../../testdata/typescript-requests.json")).expect("the recording")
    });
    &RECORDING
}

pub fn recorded_case(name: &str) -> &'static Case {
    recording().cases.iter().find(|case| case.name == name).unwrap_or_else(|| panic!("no recorded case {name}"))
}

/// The ticket review rules for the recorded requests, none of which a tracker took in.
pub struct DirectTickets;

#[async_trait]
impl TicketReviews for DirectTickets {
    fn needs_ticket_review(&self, request: &WorkRequest) -> bool {
        !request.origin.is_value() && request.source.provider != RequestSourceProvider::Direct
    }

    async fn passed_ticket_review(&self, _: &Ctx, _: &WorkRequest) -> Result<bool> {
        Ok(false)
    }
}

/// The services over a store of the test's own.
pub struct Harness {
    _table: Table,
    pub ctx: Ctx,
    pub store: Arc<Store>,
    pub context: Arc<Context>,
    pub requests: Requests,
    pub approvals: Arc<StoredApprovals>,
}

impl Harness {
    /// Holds the records the case was called with; None skips the test.
    pub async fn before(case: &Case) -> Option<Harness> {
        let harness = Harness::of(case.before, &case.branch_sha).await?;
        let (store, ctx) = (&harness.store, &harness.ctx);
        for Secret { project_id, id, credential } in &case.secrets {
            let saved =
                atomic(
                    &**store,
                    ctx,
                    |ctx| async move { store.save_secret(&ctx, project_id, id, credential).await },
                );
            saved.await.expect("a saved credential");
        }
        Some(harness)
    }

    /// Holds the recorded state, with the source's branch at the version; None skips the test.
    pub async fn of(state: usize, branch_sha: &str) -> Option<Harness> {
        let table = Table::create().await?;
        table.seed(&State { documents: documents(state), ..State::default() }).await;
        let store = apitest::store(&table);
        let dependencies = Dependencies {
            source: Some(Arc::new(Provider { branch_sha: branch_sha.to_owned() })),
            clock: Arc::new(|| recording().now),
            decision_basis: Some(Arc::new(relevant_decision_basis)),
            ..Dependencies::new(store.clone())
        };
        let context = Arc::new(Context::new(dependencies).expect("the context"));
        let approvals = Arc::new(StoredApprovals { context: context.clone() });
        let requests = Requests::new(context.clone(), Arc::new(DirectTickets), approvals.clone());
        Some(Harness { _table: table, ctx: Ctx::background(), store, context, requests, approvals })
    }

    pub async fn list<T: cstore::Document>(&self) -> Vec<Entry<T>> {
        listed(&self.ctx, &*self.store, None).await.expect("the stored records")
    }

    pub async fn record<T: cstore::Document>(&self, id: &str) -> Entry<T> {
        required(&self.ctx, &*self.store, id).await.expect("a stored record")
    }

    /// The case's project: the one project its records hold.
    pub async fn project_id(&self) -> String {
        let projects = self.list::<cstore::Project>().await;
        assert_eq!(projects.len(), 1, "projects");
        projects[0].value.id.clone()
    }

    /// Stores the record over the present one, or as a new one at revision 0.
    pub async fn put<T: cstore::Document + Send>(&self, record: &Object) -> Entry<T> {
        let store = &self.store;
        let expected = record.number("revision").unwrap_or_default();
        let put = atomic(&**store, &self.ctx, |ctx| async move {
            records::put(&ctx, &**store, record.clone(), expected).await
        });
        put.await.expect("a stored record")
    }

    /// Enables a user with the role in the project.
    pub async fn member(&self, user_id: &str, role: Role) {
        let project_id = self.project_id().await;
        let user = obj! {
            "id" => user_id, "projectId" => "installation", "name" => user_id, "operator" => false, "enabled" => true,
            "createdAt" => 1, "updatedAt" => 1,
        };
        let membership = obj! {
            "id" => membership_id(&project_id, user_id), "projectId" => &project_id, "userId" => user_id,
            "role" => role.as_str(), "createdAt" => 1, "updatedAt" => 1,
        };
        self.put::<User>(&user).await;
        self.put::<Membership>(&membership).await;
    }

    /// The proposed decision of the recorded records.
    pub async fn proposed_decision(&self) -> Entry<Decision> {
        let decisions = self.list::<Decision>().await;
        let proposed =
            decisions.into_iter().find(|decision| decision.value.status == cstore::DecisionStatus::Proposed);
        proposed.expect("a proposed decision")
    }
}

fn documents(state: usize) -> Vec<Document> {
    let state = &recording().states[state];
    let records = state.iter().flat_map(|(kind, records)| records.iter().map(move |record| (kind, record)));
    let document = |(kind, record): (&String, &Object)| {
        let revision = record.number("revision").expect("a revision") as i64;
        Document::new(kind, record.text("id"), record.text("projectId"), revision, record.to_json())
    };
    records.map(document).collect()
}

/// The kinds of the recorded states.
pub fn kinds(state: usize) -> Vec<Kind> {
    recording().states[state].keys().map(|kind| Kind::parse(kind).expect("a kind")).collect()
}

/// A record with the fields and the defaults of all others.
pub fn record<T: DeserializeOwned>(fields: Object) -> T {
    jsjson::from_value(fields.into()).expect("a record")
}

/// The code of a public failure, and the text of any other error.
pub fn failure(error: &Error) -> String {
    error.find::<Failure>().map_or_else(|| format!("thrown: {error}"), |failure| failure.code.to_string())
}
