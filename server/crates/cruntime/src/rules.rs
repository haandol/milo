//! The contract rules JSON Schema cannot state, by the name the contract documents give them in `x-milo-rules`. Each
//! reports whether a value keeps the rule; a value of another shape is left to the document's other keywords.

use jsjson::Value;
use schemaset::Rule;
use uri::UserInfo;

pub const RULES: &[(&str, Rule)] = &[
    ("observationArtifacts", observation_artifacts),
    ("earlierCalls", earlier_calls),
    ("httpsWithoutCredentials", https_without_credentials),
    ("timeZone", time_zone),
];

/// An observation that binds artifacts names its source digest and binds every input and output, once each and in
/// order.
fn observation_artifacts(value: &Value) -> bool {
    let Some(observation) = value.as_object() else { return true };
    let digest = observation.has("sourceDigest");
    if !digest && !observation.has("inputArtifacts") && !observation.has("outputArtifacts") {
        return true;
    }
    digest
        && [("inputs", "inputArtifacts"), ("outputs", "outputArtifacts")].iter().all(|(ids, bindings)| {
            let ids = observation.array(ids).unwrap_or_default();
            let Some(bindings) = observation.array(bindings) else { return false };
            ids.len() == bindings.len()
                && ids.iter().zip(bindings).enumerate().all(|(index, (id, binding))| {
                    !ids[..index].contains(id)
                        && binding.as_object().and_then(|binding| binding.get("id")) == Some(id)
                })
        })
}

/// A call's earlier messages are in a call before it in the same round.
fn earlier_calls(value: &Value) -> bool {
    let Some(calls) = value.as_array() else { return true };
    calls.iter().enumerate().all(|(index, call)| {
        let earlier = call.as_object().and_then(|call| call.object("earlier"));
        earlier.is_none_or(|earlier| {
            earlier.number("call").is_some_and(|call| call.fract() == 0.0 && call < index as f64)
        })
    })
}

/// A URL that uses HTTPS and carries no user name or password. It is read as RFC 3986 states, so a text only a WHATWG
/// parser would repair is refused.
fn https_without_credentials(value: &Value) -> bool {
    let Some(text) = value.as_js() else { return true };
    uri::parse(&text.well_formed()).is_ok_and(|url| {
        url.scheme() == "https" && !url.host().is_empty() && url.user().is_none_or(UserInfo::is_empty)
    })
}

/// A time zone the server knows: an IANA name as the time zone database writes it, or a UTC offset such as `+05:30`.
fn time_zone(value: &Value) -> bool {
    let Some(zone) = value.as_object().and_then(|schedule| schedule.string("timezone")) else { return true };
    let zone = zone.well_formed();
    is_utc_offset(&zone) || tz::valid(&zone)
}

/// `[+-]HH`, `[+-]HHMM` or `[+-]HH:MM`.
fn is_utc_offset(text: &str) -> bool {
    let Some(rest) = text.strip_prefix(['+', '-']) else { return false };
    let below = |text: &str, bound: u32| {
        text.len() == 2
            && text.bytes().all(|byte| byte.is_ascii_digit())
            && text.parse().is_ok_and(|n: u32| n < bound)
    };
    match rest.split_at_checked(2) {
        Some((hours, minutes)) => {
            below(hours, 24) && (minutes.is_empty() || below(minutes.strip_prefix(':').unwrap_or(minutes), 60))
        }
        None => false,
    }
}
