use base::Result;
use cstore::{Membership, Operation, Role};
use ctx::Ctx;
use delivery::{unsettled_merges, unsettled_writes};
use domain::Code;
use httpapp::{Request, Response};
use jsjson::{Object, Value, obj};
use platform::StateStore;
use profile::factory_draft_id;
use records::{Entry, listed, object, stored_object};
use routes::{Api, project_id};
use store::Kind;

use crate::reads::{VISIBLE_KINDS, visible_rows};

/// The project as a management screen shows it: its record, the actor's role and domain expertise, the records of every
/// kind a member may read, a summary of the factory draft, the writes an administrator may settle, and the members with
/// their names. Its rubrics state the problems their activation would find.
pub(crate) async fn state(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let actor = api.actor(ctx, request).await?;
    let (context, store, project_id) = (api.context(), &*api.context().store, project_id(request));
    context.project(ctx, &actor.id, project_id, Role::Viewer).await?;
    let project = store.require(ctx, Kind::Projects, project_id).await?;
    let role = context.role(ctx, &actor.id, project_id).await?;
    let members = listed::<Membership>(ctx, store, Some(project_id)).await?;
    let member = members.iter().find(|member| member.value.user_id == actor.id);
    let is_expert = member.is_some_and(|member| member.value.domain_expert == Some(true));

    let mut state = obj! { "project" => project, "role" => role.as_str(), "domainExpert" => is_expert };
    for kind in VISIBLE_KINDS {
        let rows = store.list(ctx, kind, Some(project_id)).await?;
        let rows = if kind == Kind::Policies {
            let policies = rows.into_iter().map(Entry::read).collect::<Result<Vec<_>>>()?;
            api.services.automation.views(ctx, project_id, &policies).await?.into()
        } else {
            visible_rows(kind, rows, role)?
        };
        state.set(kind.as_str(), rows);
    }
    state.set("factoryDraft", Value::or_null(draft_summary(ctx, store, project_id).await?));
    state.set("unsettledWrites", unsettled(ctx, store, project_id).await?);
    state.set("members", named_members(ctx, store, &members).await?);
    Ok(state)
}

/// What every member sees of the factory draft: that there is one. Only an administrator reads its text.
async fn draft_summary(ctx: &Ctx, store: &dyn StateStore, project_id: &str) -> Result<Option<Object>> {
    let draft = stored_object(ctx, store, Kind::FactoryDrafts, &factory_draft_id(project_id)).await?;
    let shown = ["revision", "digest", "submittedBy", "updatedAt"];
    Ok(draft.map(|draft| shown.into_iter().map(|key| (key, draft.member(key))).collect()))
}

/// The writes to providers whose outcome an administrator may settle, the merges last.
async fn unsettled(ctx: &Ctx, store: &dyn StateStore, project_id: &str) -> Result<Vec<Object>> {
    let operations = listed::<Operation>(ctx, store, Some(project_id)).await?;
    let operations = operations.iter().map(|operation| &operation.value);
    let mut writes = unsettled_writes(operations.clone());
    writes.extend(unsettled_merges(operations));
    Ok(writes)
}

async fn named_members(ctx: &Ctx, store: &dyn StateStore, members: &[Entry<Membership>]) -> Result<Vec<Object>> {
    let ids = members.iter().map(|member| member.value.user_id.clone()).collect();
    let users = store.get_many(ctx, Kind::Users, ids).await?;
    let named = |member: &Entry<Membership>| {
        let user = object(users.get(&member.value.user_id).ok_or(Code::NotFound)?)?;
        Ok(member.object().clone().with("name", user.member("name")))
    };
    members.iter().map(named).collect()
}
