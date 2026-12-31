//! What happens to a project while one of its calls is on its way: the authority and the revision a call began with are
//! read again before it writes.

use std::sync::{Arc, OnceLock};

use base::{Error, Result, err};
use cstore::{Project, Role, User};
use ctx::Ctx;
use domain::Code;
use futures::FutureExt;
use jsjson::{Object, Value, obj};
use platform::{Dependencies, StateStore};
use records::{put, required};
use replaytest::{Case, KINDS, Records, World, failure};
use store::{Boxed, Transactions, atomic};

use crate::services::{CALLS, projects_of, succeeded, with_decision_basis};

/// What a table holds that a refused call must leave: the records, the audit entries and the sealed credentials.
#[derive(Debug, PartialEq)]
struct Held {
    records: Records,
    audits: Vec<String>,
    secrets: usize,
}

async fn held(world: &World) -> Held {
    Held {
        records: world.records(&KINDS).await,
        audits: world.audits().await,
        secrets: world.table.state().await.secrets.len(),
    }
}

async fn project(world: &World, id: &str) -> Project {
    required::<Project>(&world.ctx, &*world.store, id).await.unwrap().value
}

/// A store whose audit log takes no entry.
struct Unaudited {
    store: Arc<dyn StateStore>,
    failure: Error,
}

impl StateStore for Unaudited {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }

    fn audit(&self, _: &Ctx, _: &str, _: &str, _: &str, _: &str, _: i64) -> Result<()> {
        Err(self.failure.clone())
    }
}

impl Transactions for Unaudited {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        self.store.atomic_dyn(ctx, operation)
    }
}

/// The connection is one transaction: without its audit entry there is no project, profile, membership or sealed
/// credential.
#[tokio::test]
async fn a_connection_that_cannot_be_audited_stores_nothing() {
    let case = succeeded("create");
    let failure = err!("the audit log is away");
    let unaudited = |dependencies: Dependencies| {
        let store = Arc::new(Unaudited { store: dependencies.store.clone(), failure: failure.clone() });
        Dependencies { store, ..with_decision_basis(dependencies) }
    };
    let Some(world) = World::start(&CALLS, case, unaudited).await else { return };
    let before = held(&world).await;
    let created = projects_of(&world).create(&world.ctx, &case.actor_id(), case.args.member("raw")).await;
    assert!(created.unwrap_err().same(&failure));
    assert_eq!(world.source.made(), case.source.len(), "the provider was asked");
    assert_eq!(held(&world).await, before);
}

/// The provider is asked at the origin that was compared with the installation's, not at the text the caller sent, which
/// another parser may read as another host.
#[tokio::test]
async fn a_connection_asks_the_provider_at_the_origin_that_was_checked() {
    let is_github = |case: &&Case| {
        case.call == "create"
            && case.failure.is_none()
            && case.args.member("raw").member("origin").as_js() == Some("https://api.github.com".as_ref())
    };
    let case = CALLS.cases.iter().find(is_github).expect("a connection to GitHub");
    let Some(world) = World::start(&CALLS, case, with_decision_basis).await else { return };
    let input = case.args.object("raw").unwrap().clone();
    let input = input.with("origin", "HTTPS://someone@API.GitHub.com:443/repos?page=1");
    let created = projects_of(&world).create(&world.ctx, &case.actor_id(), &input.into()).await.unwrap();
    assert_eq!(world.source.differences(), Vec::<String>::new());
    assert_eq!(created.value.connection.origin, "https://api.github.com");
}

/// An administrator who loses the role while the provider reads the evidence of the selected profile's workflow selects
/// nothing.
#[tokio::test]
async fn an_activation_checks_the_administrator_again_after_the_source_evidence_was_read() {
    let test = "checks the current administrator again after resolving workflow source evidence";
    let reviewed = CALLS.find(test, "profile", 0);
    // The selection reads the evidence the candidate's review read.
    let case = Case { before: reviewed.after, ..reviewed.clone() };
    let Some(world) = World::start(&CALLS, &case, with_decision_basis).await else { return };
    let world = Arc::new(world);
    let (actor_id, project_id) = (case.actor_id(), case.args.text("projectId"));
    let demoted = Arc::new(OnceLock::new());
    world.source.during("snapshot", {
        let (world, demoted) = (world.clone(), demoted.clone());
        let (actor_id, project_id) = (actor_id.clone(), project_id.clone());
        move || {
            async move {
                let ctx = &world.ctx;
                let admin = world.context.administrator(ctx, &project_id).await.unwrap().expect("an administrator");
                let projects = projects_of(&world);
                let demotion = projects.member(ctx, &admin.id, &project_id, &actor_id, Some(Role::Viewer), None);
                demotion.await.unwrap();
                demoted.set(held(&world).await).unwrap();
            }
            .boxed()
        }
    });
    let (profile_id, expected) = (case.result.member("id").as_js().unwrap(), case.args.number("expected").unwrap());
    let projects = projects_of(&world);
    let activated =
        projects.activate_profile(&world.ctx, &actor_id, &project_id, &profile_id.well_formed(), expected).await;
    assert_eq!(failure(&activated.unwrap_err()), Code::Forbidden.to_string());
    assert_eq!(&held(&world).await, demoted.get().expect("the evidence was read"));
}

/// Of two changes at the same revision one is stored and the other is a conflict: the project moves one revision and one
/// authority epoch.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_changes_admit_one() {
    let case = succeeded("change");
    let Some(world) = World::start(&CALLS, case, with_decision_basis).await else { return };
    let project_id = &case.args.text("projectId");
    let before = project(&world, project_id).await;
    let world = Arc::new(world);
    let changes = (0..2).map(|_| {
        let (world, actor_id, project_id) = (world.clone(), case.actor_id(), project_id.clone());
        let change = case.args.member("raw").clone();
        tokio::spawn(async move { projects_of(&world).change(&world.ctx, &actor_id, &project_id, &change).await })
    });
    let changes = futures::future::try_join_all(changes).await.unwrap();
    let refusals: Vec<String> = changes.iter().filter_map(|change| change.as_ref().err()).map(failure).collect();
    assert_eq!(refusals, [Code::Conflict.to_string()]);
    let after = project(&world, project_id).await;
    assert_eq!((after.revision, after.authority_epoch), (before.revision + 1.0, before.authority_epoch + 1.0));
    let audits = world.store.history(&world.ctx, project_id, 0, 100).await.unwrap();
    assert_eq!(audits.iter().map(|entry| &*entry.action).collect::<Vec<_>>(), ["project.changed"]);
}

const RECONNECTOR: &str = "reconnector";

/// What happens to a reconnection while the provider answers it.
#[derive(Clone, Copy, Debug)]
enum Race {
    AnotherChange,
    MembershipRemoved,
    RoleLowered,
    UserDisabled,
}

/// Lets it happen, as the administrator does it.
async fn happen(race: Race, world: &World, admin_id: &str, project_id: &str) {
    let (ctx, projects) = (&world.ctx, projects_of(world));
    match race {
        Race::AnotherChange => {
            let revision = project(world, project_id).await.revision;
            let change = obj! { "revision" => revision, "ontologyEnabled" => true };
            projects.change(ctx, admin_id, project_id, &change.into()).await.map(drop)
        }
        Race::MembershipRemoved => projects.member(ctx, admin_id, project_id, RECONNECTOR, None, None).await,
        Race::RoleLowered => {
            projects.member(ctx, admin_id, project_id, RECONNECTOR, Some(Role::Contributor), None).await
        }
        Race::UserDisabled => {
            let store = &world.store;
            let disabled = atomic(&**store, ctx, |ctx| async move {
                let user = required::<User>(&ctx, &**store, RECONNECTOR).await?;
                let disabled = user.object().clone().with("enabled", false);
                put::<User>(&ctx, &**store, disabled, user.value.revision).await
            });
            disabled.await.map(drop)
        }
    }
    .unwrap();
}

/// Adds another administrator, who is no installation operator, to the project.
async fn add_reconnector(world: &World, admin_id: &str, project_id: &str) {
    let store = &world.store;
    let admin = required::<User>(&world.ctx, &**store, admin_id).await.unwrap();
    let user: &Object = &admin
        .object()
        .clone()
        .with("id", RECONNECTOR)
        .with("revision", 0)
        .with("name", RECONNECTOR)
        .with("operator", false);
    let added =
        atomic(&**store, &world.ctx, |ctx| async move { put::<User>(&ctx, &**store, user.clone(), 0.0).await });
    added.await.unwrap();
    let projects = projects_of(world);
    projects.member(&world.ctx, admin_id, project_id, RECONNECTOR, Some(Role::Admin), None).await.unwrap();
}

/// A reconnection stores nothing, neither a connection nor a replacement credential or an audit entry, when the project
/// changed or its administrator lost the role or was disabled while the provider answered.
#[tokio::test]
async fn a_pending_reconnection_keeps_what_won_meanwhile() {
    let test = "does not overwrite a newer connection with the failed result of an older probe";
    let case = CALLS.find(test, "reconnect", 0);
    let (admin_id, project_id) = (&case.actor_id(), &case.args.text("projectId"));
    for (race, refusal) in [
        (Race::AnotherChange, Code::Conflict),
        (Race::MembershipRemoved, Code::Forbidden),
        (Race::RoleLowered, Code::Forbidden),
        (Race::UserDisabled, Code::Unauthenticated),
    ] {
        let Some(world) = World::start(&CALLS, case, with_decision_basis).await else { return };
        let world = Arc::new(world);
        add_reconnector(&world, admin_id, project_id).await;
        let revision = project(&world, project_id).await.revision;
        let won = Arc::new(OnceLock::new());
        world.source.during("probe", {
            let (world, won) = (world.clone(), won.clone());
            let (admin_id, project_id) = (admin_id.clone(), project_id.clone());
            move || {
                async move {
                    happen(race, &world, &admin_id, &project_id).await;
                    won.set(held(&world).await).unwrap();
                }
                .boxed()
            }
        });
        let input: Value = case.args.object("raw").unwrap().clone().with("revision", revision).into();
        let reconnected = projects_of(&world).reconnect(&world.ctx, RECONNECTOR, project_id, &input).await;
        assert_eq!(failure(&reconnected.unwrap_err()), refusal.to_string(), "{race:?}");
        assert_eq!(&held(&world).await, won.get().expect("the provider was asked"), "{race:?}");
    }
}
