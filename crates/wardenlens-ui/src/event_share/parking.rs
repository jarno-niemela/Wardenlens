//! A lock a dropped leader keeps for the next connection of the same tab (S14).
//!
//! One tab, one page at a time: a page that navigates (Recent to Live) drops its event link and the next page opens its own
//! at once. The browser releases a Web Lock a little after its holder lets go, so the new connection's `ifAvailable` request
//! would find it held by its own tab's previous leader, join a group with no leader and wait out the join timeout. A dropped
//! leader therefore parks its hold here, for [`PARK_MS`](super::PARK_MS); the next connection of the group takes it over (it
//! leads without asking), and when nobody does the hold is let go.

/// What is parked, per group name, with an id that tells one parking from the next.
#[derive(Debug)]
pub struct Parking<T> {
    next: u64,
    held: Vec<(String, u64, T)>,
}

impl<T> Default for Parking<T> {
    fn default() -> Self {
        Self {
            next: 0,
            held: Vec::new(),
        }
    }
}

impl<T> Parking<T> {
    /// An empty store.
    pub const fn new() -> Self {
        Self {
            next: 0,
            held: Vec::new(),
        }
    }

    /// Parks `value` for `group` and returns its id; a value already parked for the group is returned too (it is let go now,
    /// the newest hold is the one the group keeps).
    pub fn park(&mut self, group: &str, value: T) -> (u64, Option<T>) {
        let older = self.adopt(group);
        let id = self.next;
        self.next = self.next.wrapping_add(1);
        self.held.push((group.to_owned(), id, value));
        (id, older)
    }

    /// The next connection of `group` takes over what is parked for it, if anything.
    pub fn adopt(&mut self, group: &str) -> Option<T> {
        let at = self.held.iter().position(|(g, _, _)| g == group)?;
        Some(self.held.remove(at).2)
    }

    /// The parking `id` ran out: what is parked under it, if nobody took it over (a taken or replaced one is gone).
    pub fn expire(&mut self, id: u64) -> Option<T> {
        let at = self.held.iter().position(|(_, i, _)| *i == id)?;
        Some(self.held.remove(at).2)
    }

    /// How many holds are parked.
    pub fn len(&self) -> usize {
        self.held.len()
    }

    /// Whether nothing is parked.
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }
}
