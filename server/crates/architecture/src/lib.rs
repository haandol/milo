//! The rules between the server's crates that the compiler does not check. This crate has only tests: they read the
//! graph of the crates that `cargo metadata` answers and fail, naming each crate and what to do instead, when one
//! breaks a rule. No release holds it.
//!
//! - Every crate is in one layer and uses only the layers its own may use (`tests/it/layers.rs`).
//! - The rules of the domain do no I/O. The graph shows the libraries they reach; what they call of `std` and which
//!   clock they read is for clippy, by the `clippy.toml` in each of their directories.
//! - No program holds test support.
