//! Dynamic (runtime-registered) event queues.
//!
//! Semantics mirror bevy's `Events<T>`: events survive for the frame they were
//! emitted in plus the next one, and each mod system tracks a cursor so it sees
//! every event exactly once regardless of scheduling position.

use bevy_ecs::prelude::{Res, ResMut, Resource};

use crate::registry::GuestEventId;

#[derive(Debug, Default)]
pub(crate) struct EventQueue {
    size: u32,
    /// Events emitted last frame.
    prev: Vec<u8>,
    /// Events emitted this frame.
    current: Vec<u8>,
    /// Global index of the first event in `prev`.
    prev_start: u64,
}

impl EventQueue {
    fn prev_count(&self) -> u64 {
        (self.prev.len() / self.size.max(1) as usize) as u64
    }

    fn current_count(&self) -> u64 {
        (self.current.len() / self.size.max(1) as usize) as u64
    }

    fn current_start(&self) -> u64 {
        self.prev_start + self.prev_count()
    }

    /// Global index one past the newest event.
    pub(crate) fn end(&self) -> u64 {
        self.current_start() + self.current_count()
    }

    /// Copy every event with global index >= `since` into `out`.
    /// Returns the number of events copied.
    pub(crate) fn read_since(&self, since: u64, out: &mut Vec<u8>) -> u64 {
        let sz = self.size as usize;
        let mut copied = 0u64;
        if since < self.current_start() {
            let skip = since.saturating_sub(self.prev_start) as usize;
            out.extend_from_slice(&self.prev[skip * sz..]);
            copied += self.prev_count() - skip as u64;
        }
        let skip = since.saturating_sub(self.current_start()) as usize;
        if (skip as u64) < self.current_count() {
            out.extend_from_slice(&self.current[skip * sz..]);
            copied += self.current_count() - skip as u64;
        }
        copied
    }
}

/// World resource holding one double-buffered queue per registered event type.
#[derive(Resource, Debug, Default)]
pub struct DynEventQueues {
    queues: Vec<EventQueue>,
}

impl DynEventQueues {
    pub(crate) fn add_type(&mut self, size: u32) {
        self.queues.push(EventQueue { size, ..Default::default() });
    }

    pub(crate) fn queue(&self, id: GuestEventId) -> &EventQueue {
        &self.queues[id.0 as usize]
    }

    pub(crate) fn emit(&mut self, id: GuestEventId, bytes: &[u8]) {
        self.queues[id.0 as usize].current.extend_from_slice(bytes);
    }

    /// End-of-frame rotation: this frame's events become last frame's.
    pub(crate) fn advance(&mut self) {
        for q in &mut self.queues {
            q.prev_start = q.current_start();
            q.prev = std::mem::take(&mut q.current);
        }
    }

    /// Total number of events ever emitted for `id` (cursor upper bound).
    pub(crate) fn end(&self, id: GuestEventId) -> u64 {
        self.queues[id.0 as usize].end()
    }
}

/// Bevy system (added to `Last`): rotates all queues once per frame.
pub(crate) fn advance_events(mut queues: ResMut<DynEventQueues>) {
    queues.advance();
}

/// Debug helper: total buffered bytes across all queues.
#[allow(dead_code)]
pub(crate) fn buffered_bytes(queues: Res<DynEventQueues>) -> usize {
    queues.queues.iter().map(|q| q.prev.len() + q.current.len()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_sees_each_event_once() {
        let mut q = DynEventQueues::default();
        q.add_type(4);
        let id = GuestEventId(0);

        q.emit(id, &[1, 0, 0, 0]);
        let mut out = Vec::new();
        // Reader at cursor 0 sees the event while it is still "current".
        assert_eq!(q.queue(id).read_since(0, &mut out), 1);
        let cursor = q.end(id);

        q.advance(); // event moves to `prev`
        q.emit(id, &[2, 0, 0, 0]);

        // Late reader still at 0 sees both (one old, one new)...
        let mut out = Vec::new();
        assert_eq!(q.queue(id).read_since(0, &mut out), 2);
        assert_eq!(out, vec![1, 0, 0, 0, 2, 0, 0, 0]);

        // ...while the up-to-date reader sees only the new one.
        let mut out = Vec::new();
        assert_eq!(q.queue(id).read_since(cursor, &mut out), 1);
        assert_eq!(out, vec![2, 0, 0, 0]);

        q.advance();
        q.advance(); // event dropped after two frames
        let mut out = Vec::new();
        assert_eq!(q.queue(id).read_since(0, &mut out), 0);
    }
}
