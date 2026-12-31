use std::collections::{BTreeMap, HashMap};

/// A map that keeps the entries set last, up to a number of them.
pub struct Recent<V> {
    capacity: usize,
    /// Each entry with its turn.
    entries: HashMap<String, (u64, V)>,
    /// The keys by the turn they were set in.
    turns: BTreeMap<u64, String>,
    next_turn: u64,
}

impl<V> Recent<V> {
    pub fn new(capacity: usize) -> Recent<V> {
        Recent { capacity, entries: HashMap::new(), turns: BTreeMap::new(), next_turn: 0 }
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        self.entries.get(key).map(|(_, value)| value)
    }

    /// Sets an entry, as the latest one, and forgets the one set longest ago when there are too many.
    pub fn set(&mut self, key: String, value: V) {
        let turn = self.next_turn;
        self.next_turn += 1;
        if let Some((earlier, _)) = self.entries.insert(key.clone(), (turn, value)) {
            self.turns.remove(&earlier);
        }
        self.turns.insert(turn, key);
        if self.entries.len() > self.capacity
            && let Some((_, oldest)) = self.turns.pop_first()
        {
            self.entries.remove(&oldest);
        }
    }
}
