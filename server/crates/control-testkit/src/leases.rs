use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::{Error, Result};
use control::{CONTROLLER_LEASE, LeaseStore};
use ctx::Ctx;
use store::{Guard, Lease};

use crate::TestClock;

/// The lease store of a test's passes. Taking the controller lease costs its latency, and how often it was taken and
/// refused is counted. Whether a lease still holds goes by the test's clock.
pub struct FakeLeases {
    clock: Arc<TestClock>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    latency_ms: i64,
    leases: HashMap<String, Lease>,
    taken: usize,
    refused: usize,
    guard: Option<Guard>,
}

impl FakeLeases {
    pub fn new(clock: Arc<TestClock>, latency_ms: i64) -> FakeLeases {
        FakeLeases { clock, state: Mutex::new(State { latency_ms, ..State::default() }) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How long taking the controller lease takes from now on.
    pub fn set_latency(&self, latency_ms: i64) {
        self.state().latency_ms = latency_ms;
    }

    /// Lets someone else hold the lease until `until`, whoever held it.
    pub fn give(&self, name: &str, owner: &str, until: i64) {
        let mut state = self.state();
        let generation = state.next_generation(name);
        let lease = Lease { name: name.to_owned(), owner: owner.to_owned(), generation, expires_at: until };
        state.leases.insert(name.to_owned(), lease);
    }

    /// The lease while someone holds it.
    pub fn held(&self, name: &str) -> Option<Lease> {
        let now = self.clock.now();
        self.state().leases.get(name).filter(|lease| lease.expires_at > now).cloned()
    }

    /// How often the controller lease was taken.
    pub fn taken(&self) -> usize {
        self.state().taken
    }

    /// How often the controller lease was refused, because another tick held it.
    pub fn refused(&self) -> usize {
        self.state().refused
    }

    pub fn has_guard(&self) -> bool {
        self.state().guard.is_some()
    }

    /// What admits a write of the pass now.
    pub fn guard(&self) -> Option<Guard> {
        self.state().guard.clone()
    }
}

impl State {
    fn next_generation(&self, name: &str) -> i64 {
        self.leases.get(name).map_or(1, |lease| lease.generation + 1)
    }

    /// The lease that `lease` still is.
    fn current(&mut self, lease: &Lease) -> Option<&mut Lease> {
        self.leases.get_mut(&lease.name).filter(|held| held.generation == lease.generation)
    }
}

#[async_trait]
impl LeaseStore for FakeLeases {
    async fn acquire_lease(
        &self,
        _: &Ctx,
        name: &str,
        owner: &str,
        now: i64,
        duration: i64,
    ) -> Result<Option<Lease>> {
        let is_controller = name == CONTROLLER_LEASE;
        if is_controller {
            let latency_ms = self.state().latency_ms;
            self.clock.pass(latency_ms).await;
        }
        let mut state = self.state();
        let held = state.leases.get(name);
        if held.is_some_and(|held| held.expires_at > now && held.owner != owner) {
            state.refused += usize::from(is_controller);
            return Ok(None);
        }
        state.taken += usize::from(is_controller);
        let generation = state.next_generation(name);
        let lease =
            Lease { name: name.to_owned(), owner: owner.to_owned(), generation, expires_at: now + duration };
        state.leases.insert(name.to_owned(), lease.clone());
        Ok(Some(lease))
    }

    async fn renew_lease(&self, _: &Ctx, lease: &Lease, now: i64, duration: i64) -> Result<Option<Lease>> {
        let mut state = self.state();
        let Some(held) = state.current(lease).filter(|held| held.expires_at > now) else { return Ok(None) };
        held.expires_at = now + duration;
        Ok(Some(held.clone()))
    }

    async fn release_lease(&self, _: &Ctx, lease: &Lease) -> Result<()> {
        if let Some(held) = self.state().current(lease) {
            held.expires_at = 0;
        }
        Ok(())
    }

    async fn assert_lease(&self, _: &Ctx, lease: &Lease, now: i64) -> Result<()> {
        let mut state = self.state();
        match state.current(lease) {
            Some(held) if held.expires_at > now => Ok(()),
            _ => Err(Error::msg("the lease is lost")),
        }
    }

    fn set_lease_guard(&self, guard: Option<Guard>) {
        self.state().guard = guard;
    }
}
