//! Manages the users of a local installation, for `bun run operator`. The settings are the canonical store's (see
//! [`persistence`]), and for `runtime-check` the platform's (see [`config`]).
//!
//! - `create-user <name>` records an enabled user who is no operator, whose new token it writes into a private file under the
//!   data directory. Production users sign in with Cognito, so it creates none there.
//! - `disable-user <id>` disables a user, whose sessions then no longer authorize access.
//! - `check` reports whether the development operator's token is recorded and how many users there are.
//! - `runtime-check` asks the Code Runtime's probe once, as the API does, which records the readiness a management screen
//!   shows. It reports each tool's and fails when any is not ready. The probe runs no model and writes nothing but that
//!   record.

mod runtime;
mod users;

use std::io::Write;

use base::{Result, bail};
use ctx::Ctx;
use persistence::Environment;

const USAGE: &str = "Usage: bun run operator <create-user|disable-user|check|runtime-check> [arguments]";

/// Runs a command, which reports to `out` and fails with what its user reads.
pub async fn run(ctx: &Ctx, arguments: &[String], environment: &Environment, out: &mut impl Write) -> Result<()> {
    let Some((command, arguments)) = arguments.split_first() else { bail!("{USAGE}") };
    if command == "runtime-check" {
        return runtime::check(&runtime::probe(ctx, environment).await?, out);
    }
    let settings = persistence::load(ctx, environment).await?;
    let (store, _) = persistence::open(ctx, &settings).await?;
    match command.as_str() {
        "create-user" => users::create(ctx, &store, &settings, arguments.join(" ").trim(), out).await,
        "disable-user" => users::disable(ctx, &store, arguments.first().map_or("", String::as_str), out).await,
        "check" => users::check(ctx, &store, &settings, out).await,
        _ => bail!("{USAGE}"),
    }
}

#[cfg(test)]
mod runtime_tests;
