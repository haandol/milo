//! The layers of the server and the crates in each. A new crate needs a line here before the gate passes.

use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    /// Values every layer shares: errors, JavaScript's texts and JSON, time zones, URLs, YAML and the contract types.
    Foundation,
    /// What a program does through its host, whatever it is for: cancellation, HTTP, AWS settings, logs, Lambda.
    Host,
    /// Pure rules the server and the Code Runtime share.
    Domain,
    /// Pure rules of the API's features.
    FeatureDomain,
    Store,
    Connectors,
    Runtime,
    Api,
    Control,
    /// Executables that are not part of the Code Runtime, each composed of the layers below.
    Programs,
    /// Doubles, fixtures and test programs.
    TestSupport,
}
use Layer::*;

/// The crates of each layer, without the `milo-` of their names.
const CRATES: &[(Layer, &[&str])] = &[
    (Foundation, &["base", "chttp", "cruntime", "cstore", "js", "jsjson", "schemaset", "tz", "uri", "yaml"]),
    (Host, &["awsconf", "ctx", "httpc", "lambda", "logging", "lookup", "program"]),
    (Domain, &["domain", "factory", "reviewtier", "rules", "workscope"]),
    (
        FeatureDomain,
        &[
            "definition-check",
            "definition-check-wasm",
            "factory-loop-domain",
            "liquid",
            "observability-domain",
            "profile-candidate",
            "profile-domain",
            "review-domain",
            "work-domain",
            "yaml-edit",
        ],
    ),
    (Store, &["store", "table"]),
    (Connectors, &["codecommit", "connectors", "events", "forge", "git", "trackers"]),
    (
        Runtime,
        &[
            "fingerprint",
            "rt-app",
            "rt-browser",
            "rt-codex",
            "rt-egress",
            "rt-evidence",
            "rt-gateway",
            // The API signs the grants the runtime reads and writes a job's objects by.
            "rt-grants",
            "rt-modelcalls",
            "rt-process",
            "rt-prompts",
            "rt-runner",
            "rt-sandbox",
            "rt-task",
            "rt-verify",
            "rt-worker",
            "rt-workspace",
        ],
    ),
    (
        Api,
        &[
            "access",
            "application",
            "artifacts",
            "automation",
            "config",
            // The API composes the control loop with the services; the control service only runs it.
            "control-loop",
            "delivery",
            "httpapp",
            "landing",
            "loop-evolutions",
            "loop-improvements",
            "loop-records",
            "observability",
            "persistence",
            "platform",
            "ports",
            "profile",
            "projects",
            "projects-routes",
            "pull-tasks",
            "records",
            "requests",
            "review",
            "review-routes",
            "routes",
            "runs",
            "runs-results",
            "runs-routes",
            "runtime-client",
            "services",
            "telemetry",
            "tickets",
            "tickets-routes",
        ],
    ),
    (Control, &["control"]),
    (
        Programs,
        &[
            "api",
            "conductor-step",
            "contract-check",
            "deploystep",
            "dispatcher",
            "local-console",
            "operator",
            "worker",
        ],
    ),
    (
        TestSupport,
        &[
            "apitest",
            "apptest",
            "architecture",
            "control-testkit",
            "fixtureserver",
            "replaytest",
            "rt-testkit",
            "shared-features",
            "storetest",
            "testmods",
        ],
    ),
];

/// The libraries a pure crate's manifest may name: none opens a file, a socket or a process, or reads a clock.
pub const PURE_LIBRARIES: &[&str] = &[
    "async-trait",
    "base64",
    "bytes",
    "fancy-regex",
    "hex",
    "icu_collator",
    "indexmap",
    "jiff",
    "jiff-tzdb",
    "regex",
    "serde",
    "sha2",
];
/// What the libraries that do I/O are built on; a `*` stands for the rest of a name.
const IO_LIBRARIES: &[&str] =
    &["aws-*", "hyper*", "mio", "reqwest", "rustix", "socket2", "tokio*", "tracing-subscriber"];

/// What the crates of a layer may use, and what to do instead of using more.
pub struct Rule {
    /// The layers whose crates they may use, with their own where they may use each other.
    pub uses: &'static [Layer],
    /// Libraries none of them reaches, directly or through another crate.
    pub refuses: &'static [&'static str],
    pub instead: &'static str,
}

impl Layer {
    pub fn rule(self) -> Rule {
        match self {
            Foundation => Rule {
                uses: &[Foundation],
                refuses: IO_LIBRARIES,
                instead: "The errors, the contract types, the JavaScript-exact strings and JSON, URLs, YAML and the \
                          time zones are shared by every layer and use no other one. Move the dependent part to the \
                          crate that uses it.",
            },
            Host => Rule {
                uses: &[Foundation, Host],
                refuses: &[],
                instead: "Cancellation, HTTP, AWS settings, logs and the Lambda loop serve every program and know no \
                          rule and no record. Take what differs between callers as an argument.",
            },
            Domain => Rule {
                uses: &[Foundation, Domain],
                refuses: IO_LIBRARIES,
                instead: "The shared domain crates hold pure rules. Keep the I/O in the caller (the API, the control \
                          plane, a connector or the runtime) and pass the rule the values it reads.",
            },
            FeatureDomain => Rule {
                uses: &[Foundation, Domain, FeatureDomain],
                refuses: IO_LIBRARIES,
                instead: "A feature's domain crate holds its rules without I/O, below its services and routes. Put \
                          what reads the store, the platform or a provider in the feature's service crate and pass \
                          the rule values.",
            },
            Store => Rule {
                uses: &[Foundation, Host, Domain, Store],
                refuses: &[],
                instead: "The canonical store sits below the API and the control plane. Keep the rule that needs them \
                          in the caller, or move what the store shares into crates/domain.",
            },
            Connectors => Rule {
                uses: &[Foundation, Host, Domain, Connectors],
                refuses: &["aws-sdk-dynamodb"],
                instead: "A connector adapts one provider and returns what it answered; the API decides and records. \
                          Take the values the adapter needs as arguments, or define the trait it needs in the \
                          connector.",
            },
            Runtime => Rule {
                uses: &[Foundation, Host, Domain, Runtime],
                // The canonical table, the bucket, the source, the providers' credentials and the conductors.
                refuses: &[
                    "aws-sdk-codecommit",
                    "aws-sdk-dynamodb",
                    "aws-sdk-eventbridge",
                    "aws-sdk-s3",
                    "aws-sdk-secretsmanager",
                    "aws-sdk-sfn",
                ],
                instead: "The Code Runtime returns candidates and evidence and holds no authority or provider \
                          credentials. Return what the API must record through the runtime contract \
                          (crates/cruntime).",
            },
            Api => Rule {
                uses: &[Foundation, Host, Domain, FeatureDomain, Store, Connectors, Runtime, Api],
                refuses: &[],
                instead: "The control plane runs the API's services, and a program composes them. Give the service a \
                          port or a hook that its caller fills.",
            },
            Control => Rule {
                uses: &[Foundation, Host, Domain, FeatureDomain, Store, Connectors, Runtime, Api, Control],
                refuses: &[],
                instead: "A program composes the control plane. Take what the program decides as an argument.",
            },
            Programs => Rule {
                uses: &[Foundation, Host, Domain, FeatureDomain, Store, Connectors, Runtime, Api, Control],
                refuses: &[],
                instead: "Test doubles and fixtures never reach a program, and no program is part of another. Move \
                          what several need into a crate of the layer it belongs to.",
            },
            TestSupport => Rule {
                uses: &[
                    Foundation,
                    Host,
                    Domain,
                    FeatureDomain,
                    Store,
                    Connectors,
                    Runtime,
                    Api,
                    Control,
                    Programs,
                    TestSupport,
                ],
                refuses: &[],
                instead: "Test support may use every layer.",
            },
        }
    }

    /// Whether the layer's crates do no I/O, so that their manifests name only `PURE_LIBRARIES`.
    pub fn is_pure(self) -> bool {
        matches!(self, Foundation | Domain | FeatureDomain)
    }

    /// Whether the layer's crates are the rules of the domain, which have a `clippy.toml` of their own.
    pub fn is_domain(self) -> bool {
        matches!(self, Domain | FeatureDomain)
    }
}

/// The layer of each crate by its package name.
pub type Layers = BTreeMap<String, Layer>;

/// The table, and the crates it names more than once.
pub fn layers() -> (Layers, Vec<String>) {
    let mut layers = Layers::new();
    let mut twice = Vec::new();
    for (layer, crates) in CRATES {
        for name in *crates {
            let package = format!("milo-{name}");
            if layers.insert(package.clone(), *layer).is_some() {
                twice.push(package);
            }
        }
    }
    (layers, twice)
}
