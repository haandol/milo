//! The pure rules of the work Milo takes in:
//!
//! - [`scope`]: the business scope and business model an analysis or a baseline states, and the evidence they cite;
//! - [`baseline`]: how two source trees differ, which documents a baseline's reviewer sees, and the measurement of
//!   review tiers on the product evaluation;
//! - [`ticket`]: which tickets a profile selects, and the review Milo writes on a ticket and reads back.
//!
//! Nothing here does I/O.

pub mod baseline;
pub mod scope;
pub mod ticket;

mod repeats;
mod text;
