//! A development installation for tests of the server's programs.

use std::path::Path;

use ctx::Ctx;
use storetest::Table;
use tempfile::TempDir;
use tokio::process::Command;

use crate::KEY;

/// The operator's token of an [`Installation`].
pub const OPERATOR_TOKEN: &str = "the-token-of-the-development-operator-1";

/// A canonical table and a data directory with the secrets that `bun run setup` makes.
pub struct Installation {
    pub table: Table,
    directory: TempDir,
}

impl Installation {
    /// None skips the test, as [`Table::create`] does.
    pub async fn create() -> Option<Installation> {
        let table = Table::named().await?;
        // The programs reach the database of this client, whatever their environment says.
        let client = table::local_client(&storetest::endpoint(), "us-east-1");
        table::create(&Ctx::background(), &client, &table.name).await.expect("the installation's table");
        let directory = tempfile::tempdir().expect("a data directory");
        for (name, secret) in [
            ("data-key", KEY),
            ("runtime-token", "the-control-token-of-the-development-runtime"),
            ("admin-token", OPERATOR_TOKEN),
        ] {
            std::fs::write(directory.path().join(name), format!("{secret}\n")).expect("a secret");
        }
        Some(Installation { table, directory })
    }

    pub fn data_directory(&self) -> &Path {
        self.directory.path()
    }

    /// The program at this path on the installation, with nothing of this process's environment.
    pub fn program(&self, path: &str) -> Command {
        let mut program = Command::new(path);
        program
            .env_clear()
            .env("MILO_DATA_DIR", self.data_directory())
            .env("MILO_DYNAMODB_ENDPOINT", storetest::endpoint())
            .env("MILO_TABLE", &self.table.name);
        program
    }
}
