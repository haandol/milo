//! Tracker tickets: which ones a profile selects and in what order their work is dispatched, how long infrastructure
//! retries wait, whether a ticket's state is Milo's own write, and the ticket review: its items and verdict, the lines
//! and the section Milo writes on a ticket, and how that section is read back to recover a lost review.
//!
//! The section, its record and the names of states and labels are compared with what a tracker or an earlier version
//! stored, so their bytes are fixed: lengths count UTF-16 code units, and names compare trimmed and in lower case.

mod capabilities;
mod causes;
mod payload;
mod policy;
mod records;
mod review;
mod section;

pub use capabilities::*;
pub use causes::*;
pub use payload::*;
pub use policy::*;
pub use records::*;
pub use review::*;
pub use section::*;
