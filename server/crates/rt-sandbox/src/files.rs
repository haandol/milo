//! Directories only the runtime's own user may enter.

use std::fs::{DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

use tempfile::TempDir;

const OWNER: u32 = 0o700;

/// Makes the directory, and those above it, unless it exists.
pub(crate) fn private_directory(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(OWNER).create(path)
}

/// A new directory in `parent` whose name starts with `prefix`; it is removed with everything in it when it is
/// dropped.
pub(crate) fn temporary_directory(parent: &Path, prefix: &str) -> io::Result<TempDir> {
    tempfile::Builder::new().prefix(prefix).permissions(Permissions::from_mode(OWNER)).tempdir_in(parent)
}
