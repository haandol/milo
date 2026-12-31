//! The bounds one render keeps to.

use std::cell::Cell;

use crate::value::RenderError;

/// How long a render may take, by its caller's clock. It is checked before each node, operand and filter, and before each
/// element whose members and each bound a filter reads, so one of these may overrun it. None takes long: see [`MEMORY`].
const TIME: i64 = 1000;

/// The memory a render may claim, in code units of text and elements of lists: so much for what its filters and ranges
/// make, and as much again for what its tags write and loop over. No single value may hold more either.
pub const MEMORY: usize = 20_000_000;

/// What is left to a render, shared by everything it evaluates.
pub struct Limits<'r> {
    clock: &'r dyn Fn() -> i64,
    deadline: i64,
    claimed: Cell<f64>,
    claimed_by_tags: Cell<f64>,
    random: Cell<u64>,
}

impl<'r> Limits<'r> {
    pub fn new(clock: &'r dyn Fn() -> i64) -> Limits<'r> {
        let start = clock();
        Limits {
            clock,
            deadline: start.saturating_add(TIME),
            claimed: Cell::new(0.0),
            claimed_by_tags: Cell::new(0.0),
            random: Cell::new(start as u64),
        }
    }

    /// The milliseconds since the epoch.
    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    pub fn check_time(&self) -> Result<(), RenderError> {
        if self.now() > self.deadline { Err(RenderError) } else { Ok(()) }
    }

    pub fn claim(&self, count: usize) -> Result<(), RenderError> {
        self.claim_number(count as f64)
    }

    /// Claims a number of units a body computed: nothing for one that is not above 0.
    pub fn claim_number(&self, count: f64) -> Result<(), RenderError> {
        if count > 0.0 { claim(&self.claimed, count) } else { Ok(()) }
    }

    /// Claims what a tag writes, or the elements it loops over.
    pub fn claim_for_tag(&self, count: usize) -> Result<(), RenderError> {
        claim(&self.claimed_by_tags, count as f64)
    }

    /// A number below `bound`, which must not be 0, for a filter that shuffles. SplitMix64 seeded with the time the
    /// render started: a render needs no other source of randomness, and nothing may rely on this one being hard to
    /// guess.
    pub fn random_below(&self, bound: usize) -> usize {
        let state = self.random.get().wrapping_add(0x9E37_79B9_7F4A_7C15);
        self.random.set(state);
        let mixed = (state ^ state >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let mixed = (mixed ^ mixed >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((mixed ^ mixed >> 31) % bound as u64) as usize
    }
}

fn claim(claimed: &Cell<f64>, count: f64) -> Result<(), RenderError> {
    let sum = claimed.get() + count;
    if sum > MEMORY as f64 {
        return Err(RenderError);
    }
    claimed.set(sum);
    Ok(())
}
