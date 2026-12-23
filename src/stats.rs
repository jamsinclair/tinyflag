use std::{cell::Cell, fmt::Write};

/// What we count. Holds nothing about who it happened to, as knowing an ID is
/// enough to message its peer.
#[derive(Clone, Copy)]
pub enum Event {
    Joined,
    /// For any reason, including the drops below and reconnecting.
    Left,
    Relayed,
    Expired,
    RefusedFull,
    RefusedTaken,
    RefusedKey,
    DroppedSilent,
    DroppedStalled,
    DroppedSlow,
    DroppedBudget,
    DroppedTooBig,
    DroppedProtocol,
    HandshakeAborted,
    AcceptFailed,
}

/// In the same order as `Event`.
const NAMES: [&str; Event::AcceptFailed as usize + 1] = [
    "joined",
    "left",
    "relayed",
    "expired",
    "refused-full",
    "refused-taken",
    "refused-key",
    "dropped-silent",
    "dropped-stalled",
    "dropped-slow",
    "dropped-budget",
    "dropped-too-big",
    "dropped-protocol",
    "handshake-aborted",
    "accept-failed",
];

/// Shown even when zero. The rest hint at a problem, so they should stand out.
const ALWAYS_SHOWN: usize = Event::Relayed as usize + 1;

#[derive(Default)]
pub struct Stats([Cell<u64>; NAMES.len()]);

impl Stats {
    pub fn count(&self, event: Event) {
        self.0[event as usize].update(|count| count + 1);
    }

    /// Sums up and resets the counts. None if nothing happened.
    pub fn take_summary(&self, clients: usize) -> Option<String> {
        if self.0.iter().all(|count| count.get() == 0) {
            return None;
        }
        let mut line = format!("clients={clients}");
        for (index, (name, count)) in NAMES.iter().zip(&self.0).enumerate() {
            let count = count.take();
            if count > 0 || index < ALWAYS_SHOWN {
                let _ = write!(line, " {name}={count}");
            }
        }
        line.push('\n');
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_up_what_happened_since_the_last_time() {
        let stats = Stats::default();
        assert_eq!(stats.take_summary(3), None);

        stats.count(Event::Joined);
        stats.count(Event::Joined);
        stats.count(Event::AcceptFailed);
        assert_eq!(
            stats.take_summary(2).as_deref(),
            Some("clients=2 joined=2 left=0 relayed=0 accept-failed=1\n")
        );
        assert_eq!(stats.take_summary(2), None);
    }
}
