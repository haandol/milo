//! The tracker connections an administrator makes.

use base::Result;
use cstore::{EventConnection, EventProvider, Role};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{JsStr, Value};
use platform::{Context, ensure_no_project_secret, random_uuid};
use records::input::{bounded_text, strict_object};
use records::{Entry, put, required};
use store::Credential;
use work_domain::tickets::own_alarm_prefix;

use crate::Intake;
use crate::settings::capabilities;

/// The kinds of events a connection can take in; it takes them all unless it names some.
const EVENT_KINDS: [&str; 5] = ["created", "updated", "closed", "alarm", "recovered"];

const MEMBERS: [&str; 7] = ["provider", "origin", "scope", "token", "username", "filter", "allowedKinds"];

/// A new connection as an administrator sends it.
struct ConnectionInput {
    provider: EventProvider,
    /// The origin of the URL given, as the installation lists it.
    origin: String,
    scope: Value,
    filter: Value,
    allowed_kinds: Value,
    credential: Credential,
}

impl ConnectionInput {
    /// Reads an object of only the members of a connection, `invalid_input` otherwise. It names a tracker whose adapter
    /// declares it creatable, at a URL of an origin the installation allows, with a scope of 1 to 500 characters and a
    /// token of 1 to 8,000; a username and a filter may have up to 1,000 each. There is no webhook secret among the
    /// members: Milo receives no webhook deliveries.
    ///
    /// A CloudWatch connection whose alarm name prefix can match the installation's own alarms is refused: they would
    /// come back as work about their own failures.
    fn read(context: &Context, input: &Value) -> Result<ConnectionInput> {
        let input = strict_object(input, &MEMBERS)?;
        let text = |key: &str, min: usize, max: usize| match input.member(key) {
            Value::Undefined if min == 0 => Ok(JsStr::new("")),
            value => bounded_text(value.as_js(), min, max),
        };
        let provider = input.string("provider").and_then(JsStr::to_str).and_then(EventProvider::parse);
        let provider = provider.filter(|provider| capabilities(context, *provider).creatable);
        let provider = provider.ok_or(Code::InvalidInput)?;
        let origin = bounded_text(input.string("origin"), 0, usize::MAX)?.trim().well_formed();
        let origin = url_origin(&origin.replace(['\t', '\n', '\r'], "")).ok_or(Code::InvalidInput)?;
        let (scope, token) = (text("scope", 1, 500)?, text("token", 1, 8000)?);
        let (username, filter) = (text("username", 0, 1000)?, text("filter", 0, 1000)?);
        let allowed_kinds = match input.member("allowedKinds") {
            Value::Undefined => EVENT_KINDS.into_iter().collect(),
            kinds => kinds.clone(),
        };
        let is_kind =
            |kind: &Value| kind.as_js().is_some_and(|kind| EVENT_KINDS.iter().any(|known| kind == *known));
        ensure(allowed_kinds.as_array().is_some_and(|kinds| kinds.iter().all(is_kind)), Code::InvalidInput)?;
        ensure(context.origins.contains(&origin), Code::InvalidInput)?;
        let is_own =
            provider == EventProvider::Cloudwatch && own_alarm_prefix(&context.namespace, &scope.well_formed());
        ensure(!is_own, Code::InvalidInput)?;
        Ok(ConnectionInput {
            provider,
            origin,
            scope: scope.into(),
            filter: filter.into(),
            allowed_kinds,
            credential: Credential {
                token: token.well_formed().into_owned(),
                username: Some(username.well_formed().into_owned()).filter(|username| !username.is_empty()),
                ..Credential::default()
            },
        })
    }
}

/// The origin of an absolute HTTP(S) URL: its scheme and host in lower case, without the scheme's default port. None for
/// any other text.
fn url_origin(text: &str) -> Option<String> {
    let url = uri::parse(text).ok().filter(|url| !url.host().is_empty() && url.opaque().is_empty())?;
    let scheme = url.scheme().to_lowercase();
    let default_port = match scheme.as_str() {
        "https" => "443",
        "http" => "80",
        _ => return None,
    };
    let mut host = url.hostname().to_lowercase();
    if host.contains(':') {
        host = format!("[{host}]");
    }
    let port = url.port();
    if port.is_empty() || port == default_port {
        return Some(format!("{scheme}://{host}"));
    }
    Some(format!("{scheme}://{host}:{port}"))
}

impl Intake {
    /// Has a project administrator connect a tracker. Its credential is sealed apart from the project's data. A connection
    /// whose record holds one of the project's secrets, the credential it brings included, is refused with
    /// `invalid_input`, and neither it nor its credential is stored.
    pub async fn create(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        input: &Value,
    ) -> Result<Entry<EventConnection>> {
        let (context, store) = (&*self.context, &*self.context.store);
        let input = &ConnectionInput::read(context, input)?;
        let action = "event_connection.created";
        let write = context.write(ctx, actor_id, project_id, action, project_id, |ctx| async move {
            context.project(&ctx, actor_id, project_id, Role::Admin).await?;
            let credential_id = random_uuid()?;
            store.save_secret(&ctx, project_id, &credential_id, &input.credential).await?;
            let connection = context.new_entity(project_id)?.object();
            let connection = connection
                .with("ownerId", actor_id)
                .with("provider", input.provider.as_str())
                .with("origin", &input.origin)
                .with("scope", &input.scope)
                .with("credentialId", credential_id)
                .with("enabled", true)
                .with("allowedKinds", &input.allowed_kinds)
                .with("filter", &input.filter)
                .with("cursor", Value::Null)
                .with("lastPolledAt", Value::Null)
                .with("lastError", Value::Null);
            // A scope or a filter is used as written, so one holding a secret is refused rather than redacted.
            ensure_no_project_secret(&ctx, store, project_id, &(&connection).into()).await?;
            put(&ctx, store, connection, 0.0).await
        });
        write.await
    }

    /// Has a project administrator turn ticket write-back on or off for one of the project's connections, at the revision
    /// read (`conflict` otherwise).
    pub async fn write_back(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        enabled: bool,
        revision: f64,
    ) -> Result<Entry<EventConnection>> {
        let (context, store) = (&*self.context, &*self.context.store);
        let action = "event_connection.write_back";
        let write = context.write(ctx, actor_id, project_id, action, id, |ctx| async move {
            context.project(&ctx, actor_id, project_id, Role::Admin).await?;
            let connection = required::<EventConnection>(&ctx, store, id).await?;
            ensure(connection.value.project_id == project_id, Code::NotFound)?;
            ensure(connection.value.revision == revision, Code::Conflict)?;
            let record = connection.object().clone();
            let record = record.with("writeBack", enabled).with("updatedAt", context.now());
            put(&ctx, store, record, revision).await
        });
        write.await
    }
}
