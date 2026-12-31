//! What the connectors of every source provider and tracker share.
//!
//! [`source`] is the port the server reads and writes repositories through, with the types it takes and answers and the
//! rules each provider applies to them. [`providerhttp`] sends the requests of the providers that answer JSON over
//! HTTP, and [`values`] reads those answers and the links and identifiers in them. [`linediff`] makes the patch of a
//! file for a provider that answers only its two versions.

pub mod linediff;
pub mod providerhttp;
pub mod source;
pub mod values;
