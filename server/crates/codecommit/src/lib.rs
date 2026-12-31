//! The AWS CodeCommit adapter of the source port.
//!
//! The server assumes the role a connection names anew for each operation; no long-lived key is stored. The SDK repeats
//! no call, so a write whose answer does not say whether it happened is only read back. CodeCommit has neither pull
//! request labels nor commit statuses: review tiers are shown as comments, and CI is the result of the CodeBuild
//! projects an administrator registered, for exactly the source commit.

mod approval_rules;
mod builds;
mod calls;
mod delegation;
mod landing;
mod probe;
mod publication;
mod pulls;
mod reviewers;
mod reviews;
mod session;
mod snapshot;
mod source;

pub use source::Source;
