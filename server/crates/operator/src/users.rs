use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use access::auth::INSTALLATION;
use base::{Result, bail, err};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ctx::Ctx;
use domain::Code;
use jsjson::obj;
use persistence::Settings;
use platform::random_uuid;
use store::{Kind, Store, atomic};

/// Who the audit log names for what this program does.
const ACTOR: &str = "local-operator";

pub async fn create(ctx: &Ctx, store: &Store, settings: &Settings, name: &str, out: &mut impl Write) -> Result<()> {
    if settings.is_production() {
        bail!("production users must sign in through Cognito; token creation is local only");
    }
    if name.is_empty() {
        bail!("usage: bun run operator create-user <name>");
    }
    let (id, token) = (&random_uuid()?, &random_token()?);
    let directory = settings.data_directory.join("users");
    DirBuilder::new().recursive(true).mode(0o700).create(&directory)?;
    let path = directory.join(format!("{id}.token"));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    writeln!(file, "{token}")?;
    let now = base::system_now();
    let user = &obj! {
        "id" => id,
        "projectId" => INSTALLATION,
        "revision" => 0,
        "createdAt" => now,
        "updatedAt" => now,
        "name" => name,
        "operator" => false,
        "enabled" => true,
    }
    .to_json();
    atomic(store, ctx, |ctx| async move {
        store.put(&ctx, Kind::Users, user.as_str().into(), 0).await?;
        store.add_token(&ctx, token, id, None).await?;
        store.audit(&ctx, INSTALLATION, ACTOR, "user.created", id, now)
    })
    .await?;
    writeln!(out, "User ID: {id}")?;
    writeln!(out, "Private token file: {}", path.display())?;
    writeln!(
        out,
        "An administrator of a project gives the user a role on your management screen \
         (PUT /api/projects/{{projectId}}/members/{{id}})."
    )?;
    Ok(())
}

/// 256 bits from the system's generator.
fn random_token() -> Result<String> {
    let mut secret = [0; 32];
    getrandom::fill(&mut secret).map_err(|_| err!("no random bytes"))?;
    Ok(URL_SAFE_NO_PAD.encode(secret))
}

pub async fn disable(ctx: &Ctx, store: &Store, id: &str, out: &mut impl Write) -> Result<()> {
    if id.is_empty() {
        bail!("usage: bun run operator disable-user <id>");
    }
    atomic(store, ctx, |ctx| async move {
        let user = jsjson::parse_bytes(&store.require(&ctx, Kind::Users, id).await?)?;
        let user = user.as_object().ok_or(Code::InternalError)?;
        let revision = user.number("revision").ok_or(Code::InternalError)? as i64;
        let now = base::system_now();
        let disabled = user.clone().with("enabled", false).with("updatedAt", now);
        store.put(&ctx, Kind::Users, disabled.to_json().into(), revision).await?;
        store.audit(&ctx, INSTALLATION, ACTOR, "user.disabled", id, now)
    })
    .await?;
    writeln!(out, "User disabled. Existing sessions no longer authorize access.")?;
    Ok(())
}

pub async fn check(ctx: &Ctx, store: &Store, settings: &Settings, out: &mut impl Write) -> Result<()> {
    let is_initialized = match std::fs::read_to_string(settings.data_directory.join("admin-token")) {
        Ok(token) => store.authenticate(ctx, token.trim(), base::system_now()).await?.is_some(),
        Err(_) => false,
    };
    let users = store.list(ctx, Kind::Users, Some(INSTALLATION)).await?;
    writeln!(out, "Operator initialized: {is_initialized}")?;
    writeln!(out, "Users: {}", users.len())?;
    Ok(())
}
