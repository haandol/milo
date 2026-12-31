//! The canonical store's settings in a component's environment, and the stores they open.
//!
//! `MILO_ENVIRONMENT` is `production`, `development` or unset (development). Production requires `MILO_TABLE`, the
//! canonical DynamoDB table's name, and reads the data key from the `MILO_DATA_SECRET_ARN` secret, both with the function's
//! credentials. Elsewhere the table is `MILO_TABLE` (`milo-local` by default) of the DynamoDB at `MILO_DYNAMODB_ENDPOINT`
//! (the one `bun run local:up` starts by default), which takes any credentials, and the data key is `MILO_ENCRYPTION_KEY`,
//! the file `MILO_ENCRYPTION_KEY_FILE` names, or `data-key` in the data directory (`MILO_DATA_DIR`, `.milo` under the
//! repository root by default). Missing or invalid settings are `not_ready`.
//!
//! The job artifacts bucket, which also holds the store's large bodies, is `MILO_ARTIFACT_BUCKET` (`milo-local` by
//! default). Production reaches it in the Region with the function's credentials. Elsewhere it is the development object
//! store at `MILO_OBJECT_ENDPOINT` (`http://127.0.0.1:9006`), which the runtime reaches at `MILO_RUNTIME_OBJECT_ENDPOINT`
//! (`http://objects:9000`), with `MILO_OBJECT_ACCESS_KEY` and `MILO_OBJECT_SECRET_KEY`.

mod environment;
mod settings;
mod stores;

pub use environment::{Environment, local_secret, repository_root};
pub use settings::{Artifacts, Deployment, LOCAL_ENDPOINT, LOCAL_TABLE, Settings, load};
pub use stores::{initialize_local, open};

#[cfg(test)]
mod settings_tests;
