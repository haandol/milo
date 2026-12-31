//! What the operator sets for the whole installation.

use std::sync::LazyLock;

use base::Result;
use connectors::values::{origin, parse_web_url};
use ctx::Ctx;
use domain::{Code, ensure};
use persistence::Environment;
use platform::DEFAULT_NAMESPACE;
use regex::Regex;
use rules::run_cost::{Prices, parse_price};
use runtime_client::{RecordReader, recorded_setting};

/// The provider origins of an installation that names none: GitHub's API and Linear's.
pub const DEFAULT_PROVIDER_ORIGINS: &str = "https://api.github.com,https://api.linear.app";

/// Where a local installation is reached that does not say.
const LOCAL_PUBLIC_URL: &str = "http://127.0.0.1:4310";

static NAMESPACE: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^[a-z][a-z0-9-]{1,29}$"));

/// The provider origins Milo may reach, each reduced to its origin; one that is no absolute URL is `not_ready`.
pub(crate) fn provider_origins(environment: &Environment) -> Result<Vec<String>> {
    let named = environment.or("MILO_PROVIDER_ORIGINS", DEFAULT_PROVIDER_ORIGINS);
    let origins = named.split(',').map(|url| parse_web_url(url.trim()).map(|url| origin(&url)));
    Ok(origins.collect::<Result<_, _>>().map_err(|_| Code::NotReady)?)
}

/// The installation's prices; one that is no non-negative decimal is `not_ready`.
pub(crate) fn prices(environment: &Environment) -> Result<Prices> {
    let price = |name| parse_price(environment.or(name, "").trim()).map_err(|_| Code::NotReady);
    Ok(Prices {
        input_per_million: price("MILO_INPUT_TOKEN_PRICE")?,
        cached_input_per_million: price("MILO_CACHED_INPUT_TOKEN_PRICE")?,
        output_per_million: price("MILO_OUTPUT_TOKEN_PRICE")?,
        runtime_per_hour: price("MILO_RUNTIME_HOUR_PRICE")?,
    })
}

/// The installation's address; one that is no absolute URL, or in production not https, is `not_ready`.
pub(crate) async fn public_url(
    ctx: &Ctx,
    environment: &Environment,
    is_production: bool,
    records: &dyn RecordReader,
) -> Result<String> {
    let lookup = |name: &str| environment.get(name).map(str::to_owned);
    let recorded = recorded_setting(ctx, &lookup, "MILO_PUBLIC_URL", records).await?;
    let url = recorded.unwrap_or_else(|| LOCAL_PUBLIC_URL.to_owned());
    let parsed = uri::parse(&url).map_err(|_| Code::NotReady)?;
    let is_accepted = if is_production { parsed.scheme() == "https" } else { !parsed.scheme().is_empty() };
    ensure(is_accepted, Code::NotReady)?;
    Ok(url)
}

/// The deployment's namespace; the default one when it names none, or none that it could name.
pub(crate) fn namespace(environment: &Environment) -> &str {
    environment.get("MILO_NAMESPACE").filter(|name| NAMESPACE.is_match(name)).unwrap_or(DEFAULT_NAMESPACE)
}
