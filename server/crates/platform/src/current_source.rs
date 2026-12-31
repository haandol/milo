//! What the provider says of a project's repository now, and what the project keeps of it.

use base::Result;
use connectors::source::{self, ProbeResult, Target};
use cstore::{Capabilities, Nullable, Profile, Project, ProjectStatus, Role, SourceConnection};
use ctx::Ctx;
use domain::{Code, Failure, ensure};
use jsjson::{Object, Value, obj};
use store::{Kind, atomic};

use crate::Context;
use crate::state_store::{required, stored_object};

/// Why a connection's capabilities are unknown after a probe failed.
const DENIED: &str = "현재 소스 접근 권한이 거부되었습니다.";
const UNKNOWN: &str = "현재 소스 접근 능력을 확인하지 못했습니다.";

/// A stored credential as the source and tracker ports take it.
pub fn source_credential(credential: store::Credential) -> source::Credential {
    source::Credential { token: credential.token, username: credential.username }
}

/// Capabilities as a record keeps them: read, publish, checks, review (when stated), merge, mergeStrategy, reasons.
pub fn capabilities_object(capabilities: &Capabilities) -> Object {
    let mut object = obj! {
        "read" => Value::or_null(capabilities.read),
        "publish" => Value::or_null(capabilities.publish),
        "checks" => Value::or_null(capabilities.checks),
    };
    match capabilities.review {
        Nullable::Absent => {}
        Nullable::Null => {
            object.set("review", Value::Null);
        }
        Nullable::Value(review) => {
            object.set("review", review);
        }
    }
    object
        .with("merge", Value::or_null(capabilities.merge))
        .with("mergeStrategy", Value::or_null(capabilities.merge_strategy.map(|strategy| strategy.as_str())))
        .with("reasons", &*capabilities.reasons)
}

/// Whether both are connections to the same repository with the same access, whatever they can do.
fn same_connection(a: &SourceConnection, b: &SourceConnection) -> bool {
    let identity = |connection: &SourceConnection| SourceConnection {
        capabilities: Capabilities::default(),
        ..connection.clone()
    };
    identity(a) == identity(b)
}

impl Context {
    /// Observes the provider's current branch version and capabilities for a viewer of the project (`not_ready` while it
    /// is disconnected).
    ///
    /// A failed probe replaces the recorded capabilities with unknown ones, `read` false when the provider denied
    /// access, and fails as the probe did. A repository other than the connected one is a conflict. Once the branch moves
    /// away from the adopted version, the adopted baseline is marked stale, so it is never shown as current preparation.
    pub async fn current_source(&self, ctx: &Ctx, actor_id: &str, project_id: &str) -> Result<ProbeResult> {
        let project = self.project(ctx, actor_id, project_id, Role::Viewer).await?;
        ensure(project.status != ProjectStatus::Disconnected, Code::NotReady)?;
        let found = match self.probe(ctx, &project).await {
            Ok(found) => found,
            Err(error) => {
                let denied = error.find::<Failure>().is_some_and(|failure| failure.code == Code::ProviderDenied);
                let unknown = Capabilities {
                    read: denied.then_some(false),
                    review: Nullable::Null,
                    reasons: vec![if denied { DENIED } else { UNKNOWN }.to_owned()],
                    ..Default::default()
                };
                self.record_capabilities(ctx, &project, &unknown).await?;
                return Err(error);
            }
        };
        self.project(ctx, actor_id, project_id, Role::Viewer).await?;
        ensure(found.repository_id == project.connection.repository_id, Code::Conflict)?;
        self.record_capabilities(ctx, &project, &found.capabilities).await?;
        if let Some(baseline) = project.baseline_id.as_deref().filter(|id| !id.is_empty()) {
            self.mark_stale(ctx, baseline, &found.branch_sha).await?;
        }
        Ok(found)
    }

    async fn probe(&self, ctx: &Ctx, project: &Project) -> Result<ProbeResult> {
        let connection = &project.connection;
        let profile: Profile = required(ctx, &*self.store, &project.profile_id).await?;
        let credential = self.store.secret(ctx, &project.id, &connection.credential_id).await?;
        let source = self.source.as_ref().ok_or(Code::NotReady)?;
        let target = Target { connection, required_ci: &profile.required_ci };
        source.probe(ctx, target, &source_credential(credential)).await
    }

    /// Marks an adopted baseline of another version than the branch's stale.
    async fn mark_stale(&self, ctx: &Ctx, baseline_id: &str, branch_sha: &str) -> Result<()> {
        let transaction = atomic(&*self.store, ctx, |ctx| async move {
            let Some(baseline) = stored_object(&ctx, &*self.store, Kind::Baselines, baseline_id).await? else {
                return Ok(());
            };
            let is_adopted = baseline.string("status").is_some_and(|status| status == "adopted");
            if !is_adopted || baseline.string("adoptedSha").is_some_and(|adopted| adopted == branch_sha) {
                return Ok(());
            }
            let revision = baseline.number("revision").unwrap_or_default() as i64;
            let stale = baseline.with("status", "stale").with("updatedAt", self.now());
            self.store.put(&ctx, Kind::Baselines, stale.to_json().into(), revision).await?;
            Ok(())
        });
        transaction.await
    }

    /// Replaces the project's recorded capabilities with observed ones while its connection is still the observed one.
    /// Explicit pause and disconnection stay; otherwise the project is active exactly when it can be read. Recording
    /// other capabilities or another status moves the project's authority epoch.
    async fn record_capabilities(&self, ctx: &Ctx, observed: &Project, capabilities: &Capabilities) -> Result<()> {
        let transaction = atomic(&*self.store, ctx, |ctx| async move {
            let stored = self.store.require(&ctx, Kind::Projects, &observed.id).await?;
            let current: Project = cstore::decode(&stored)?;
            if !same_connection(&current.connection, &observed.connection) {
                return Ok(());
            }
            let status = match current.status {
                ProjectStatus::Paused | ProjectStatus::Disconnected => current.status,
                _ if capabilities.read == Some(true) => ProjectStatus::Active,
                _ => ProjectStatus::NeedsAttention,
            };
            if current.connection.capabilities == *capabilities && current.status == status {
                return Ok(());
            }
            let mut project = stored.object().ok_or(Code::InternalError)?;
            let connection = project.object_mut("connection").ok_or(Code::InternalError)?;
            connection.set("capabilities", capabilities_object(capabilities));
            let project = project
                .with("status", status.as_str())
                .with("authorityEpoch", current.authority_epoch + 1.0)
                .with("updatedAt", self.now());
            self.store.put(&ctx, Kind::Projects, project.to_json().into(), current.revision as i64).await?;
            Ok(())
        });
        transaction.await
    }
}
