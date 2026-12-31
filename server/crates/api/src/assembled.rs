use std::path::PathBuf;
use std::sync::Arc;

use access::auth::{self, Agent, Identity};
use base::Result;
use config::Platform;
use ctx::Ctx;
use httpapp::App;
use persistence::Environment;
use runtime_client::{change_announcer, recorded_setting};
use telemetry::Component;

use crate::operator::record_operator;

/// Where a development server serves the screen from.
const DEVELOPMENT_ORIGINS: [&str; 2] = ["http://127.0.0.1:4311", "http://localhost:4311"];

/// The API of an environment.
pub struct Assembled {
    pub app: Arc<App>,
    pub platform: Platform,
}

impl Assembled {
    /// Assembles the API's platform and the application over it. In development it also records the operator's token.
    pub async fn load(ctx: &Ctx, environment: &Environment) -> Result<Assembled> {
        let platform = config::load(ctx, environment, config::Options::new(Component::Api)).await?;
        match app(ctx, environment, &platform).await {
            Ok(app) => Ok(Assembled { app: Arc::new(app), platform }),
            Err(error) => {
                let _ = platform.close(&ctx.without_cancel()).await;
                Err(error)
            }
        }
    }
}

pub(crate) async fn app(ctx: &Ctx, environment: &Environment, platform: &Platform) -> Result<App> {
    let services = platform.services.clone();
    let mut http =
        httpapp::Options { web_origins: vec![platform.public_url.clone()], ..httpapp::Options::default() };
    let context = services.context.clone();
    let mut access = access::Options {
        public_url: platform.public_url.clone(),
        now: Arc::new(move || context.now()),
        ..access::Options::new(platform.store.clone())
    };
    if let Some(aws) = platform.settings.aws() {
        access.identity = Some(identity(ctx, environment, platform).await?);
        access.local_login_disabled = true;
        access.secure_cookies = true;
        // A lost announcement loses nothing: the change is committed and the scheduled pass finds it. It names this
        // installation, whose change rule alone delivers it.
        http.wake = Some(change_announcer(aws, &services.context.namespace));
    } else {
        let file = environment.get("MILO_OPERATOR_TOKEN_FILE").map(PathBuf::from);
        let file = file.unwrap_or_else(|| platform.settings.data_directory.join("admin-token"));
        record_operator(ctx, &platform.store, std::fs::read_to_string(file)?.trim()).await?;
        http.web_origins.extend(DEVELOPMENT_ORIGINS.map(str::to_owned));
        http.api_not_found = true;
    }
    let (app, _) = application::new(application::Options { http, access, defers_long_work: true }, services);
    Ok(app)
}

/// The sign-in with Cognito.
async fn identity(ctx: &Ctx, environment: &Environment, platform: &Platform) -> Result<Identity> {
    let setting = |name: &str| environment.or(name, "").to_owned();
    let lookup = |name: &str| environment.get(name).map(str::to_owned);
    // The sign-in client is declared after the API, which reads it from its record.
    let client_id = recorded_setting(ctx, &lookup, "MILO_COGNITO_CLIENT_ID", &*platform.records).await?;
    let subjects = environment.or("MILO_OPERATOR_SUBJECTS", "").split(',');
    // Both are set only when the installation command enabled the installation agent.
    let agent = Agent { client_id: setting("MILO_AGENT_CLIENT_ID"), subject: setting("MILO_AGENT_SUBJECT") };
    Identity::new(auth::Options {
        issuer: setting("MILO_COGNITO_ISSUER"),
        client_id: client_id.unwrap_or_default(),
        domain: setting("MILO_COGNITO_DOMAIN"),
        public_url: platform.public_url.clone(),
        operator_subjects: subjects.filter(|subject| !subject.is_empty()).map(str::to_owned).collect(),
        agent: Some(agent).filter(|agent| !agent.client_id.is_empty() && !agent.subject.is_empty()),
        ..auth::Options::new(platform.store.clone())
    })
}
