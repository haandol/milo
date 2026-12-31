use std::collections::HashSet;
use std::sync::Arc;

use platform::{
    DEFAULT_CONCURRENCY, DEFAULT_DAILY_TOKEN_LIMIT, DEFAULT_NAMESPACE, Dependencies, InvalidConcurrency,
    InvalidDailyTokenLimit, MAX_CONCURRENCY, MAX_DAILY_TOKEN_LIMIT, concurrency_setting, daily_token_limit_setting,
    hash, hash_text, random_uuid,
};
use regex::Regex;

use crate::support::{Memory, cases, context, recorded};

fn dependencies() -> Dependencies {
    Dependencies { clock: Arc::new(|| 42), ..Dependencies::new(Arc::new(Memory::default())) }
}

/// An installation runs 10 runs at once by default, and accepts only an operator's whole number up to the service
/// maximum.
#[test]
fn concurrency_is_a_whole_number_up_to_the_maximum() {
    assert_eq!(DEFAULT_CONCURRENCY, 10);
    assert_eq!(context(dependencies()).concurrency, DEFAULT_CONCURRENCY);
    for concurrency in [0, MAX_CONCURRENCY + 1] {
        let refused = platform::Context::new(Dependencies { concurrency, ..dependencies() });
        assert!(refused.is_err_and(|error| error.has::<InvalidConcurrency>()), "{concurrency}");
    }
    for (text, chosen) in
        [("", 10), ("1", 1), ("4", 4), ("50", MAX_CONCURRENCY), (" 7 ", 7), ("0x10", 16), ("1e1", 10), ("3.0", 3)]
    {
        assert_eq!(concurrency_setting(text), Ok(chosen), "{text:?}");
    }
    for text in ["0", "-1", "2.5", "ten", "51", "Infinity", "NaN", " ", "0x1p4", "0x+4", "1_0", "é"] {
        assert_eq!(concurrency_setting(text), Err(InvalidConcurrency), "{text:?}");
    }
}

#[test]
fn the_daily_token_limit_is_a_whole_number_up_to_the_maximum() {
    assert_eq!(DEFAULT_DAILY_TOKEN_LIMIT, 400_000_000.0);
    assert_eq!(context(dependencies()).daily_token_limit, DEFAULT_DAILY_TOKEN_LIMIT);
    for daily_token_limit in [MAX_DAILY_TOKEN_LIMIT + 1.0, 0.0, 0.5, 2.5, -3.0, f64::NAN, f64::INFINITY] {
        let refused = platform::Context::new(Dependencies { daily_token_limit, ..dependencies() });
        assert!(refused.is_err_and(|error| error.has::<InvalidDailyTokenLimit>()), "{daily_token_limit}");
    }
    for (text, chosen) in [
        ("", DEFAULT_DAILY_TOKEN_LIMIT),
        ("1", 1.0),
        ("100000000", 100_000_000.0),
        ("1000000000000", MAX_DAILY_TOKEN_LIMIT),
    ] {
        assert_eq!(daily_token_limit_setting(text), Ok(chosen), "{text:?}");
    }
    for text in ["0", "-1", "2.5", "ten", "1000000000001", "Infinity", " "] {
        assert_eq!(daily_token_limit_setting(text), Err(InvalidDailyTokenLimit), "{text:?}");
    }
}

#[test]
fn a_context_without_an_optional_part_says_so() {
    let context =
        context(Dependencies { namespace: String::new(), canary_project: Some(String::new()), ..dependencies() });
    assert_eq!(context.namespace, DEFAULT_NAMESPACE);
    assert_eq!(context.canary_project, None, "an empty name leaves the canary off");
    assert!(!context.telemetry.enabled());
    assert!(context.source.is_none() && context.events.is_none() && context.runner.is_none());
}

#[test]
fn an_entity_starts_a_record() {
    let context = context(dependencies());
    let named = context.entity("p-1", "e-1").object().to_json();
    assert_eq!(named, r#"{"id":"e-1","projectId":"p-1","revision":0,"createdAt":42,"updatedAt":42}"#);
    let (first, second) = (context.new_entity("p-1").unwrap(), context.new_entity("p-1").unwrap());
    assert_eq!(first.id.len(), 36);
    assert_ne!(first.id, second.id);
}

#[test]
fn random_ids_are_version_4_and_distinct() {
    let form = Regex::new("^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$").unwrap();
    let ids: HashSet<String> = (0..32).map(|_| random_uuid().unwrap()).collect();
    assert_eq!(ids.len(), 32);
    assert!(ids.iter().all(|id| form.is_match(id)), "{ids:?}");
}

/// Digests are stored and compared across releases.
#[test]
fn hashes_are_the_recorded_digests() {
    for case in cases(&recorded("typescript-platform.json"), "hashes") {
        let digest = case.text("digest");
        match case.string("text") {
            Some(text) => {
                assert_eq!(hash_text(text), digest, "{text:?}");
                assert_eq!(hash(text), digest, "{text:?}");
            }
            None => {
                let value = jsjson::parse(case.text("json")).unwrap();
                assert_eq!(hash(&value), digest, "{}", value.to_json());
            }
        }
    }
}
