//! A bounded, per-process `get_state` probe. Ordinary state requests and late
//! heartbeat replies never count as evidence for recovery.

use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::{CommandBody, Event, PiClient};

pub(crate) const ID_PREFIX: &str = "orbit-state-heartbeat-";
const INTERVAL: Duration = Duration::from_secs(5);
const DEADLINE: Duration = Duration::from_secs(8);
const WAKE_GAP: Duration = Duration::from_secs(4);
const WAKE_GRACE: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) struct StateHeartbeat {
    last_tick: Option<(Instant, SystemTime)>,
    next: Option<Instant>,
    pending: Option<(String, Instant)>,
    missed: u8,
}

#[derive(Default)]
pub struct StatePulse {
    pub resumed: bool,
    pub unresponsive: bool,
    pub snapshot: Option<(Instant, Value)>,
}

impl StateHeartbeat {
    pub(crate) fn tick(
        &mut self,
        client: &PiClient,
        events: &mut Vec<Event>,
        now: Instant,
        wall: SystemTime,
    ) -> StatePulse {
        let mut pulse = StatePulse {
            resumed: self.observe_tick(now, wall),
            ..StatePulse::default()
        };
        if pulse.resumed
            || self
                .pending
                .as_ref()
                .is_some_and(|(_, sent)| now.saturating_duration_since(*sent) >= DEADLINE)
        {
            if let Some((id, _)) = self.pending.take() {
                client.forget_pending(&id);
                if !pulse.resumed {
                    self.missed = self.missed.saturating_add(1);
                }
            }
        }
        events.retain(|event| {
            let Event::Response {
                id,
                command,
                success,
                data,
                ..
            } = event
            else {
                return true;
            };
            if !id.starts_with(ID_PREFIX) {
                return true;
            }
            if command == "get_state"
                && self
                    .pending
                    .as_ref()
                    .is_some_and(|(expected, _)| expected == id)
            {
                if let Some((_, sent)) = self.pending.take() {
                    // An RPC failure still proves the process answered.
                    self.missed = 0;
                    if *success {
                        pulse.snapshot = data.clone().map(|value| (sent, value));
                    }
                }
            }
            false
        });
        if self.pending.is_none() && self.next.is_none_or(|next| now >= next) {
            match client.send_state_heartbeat() {
                Ok(id) => self.pending = Some((id, now)),
                Err(_) => self.missed = self.missed.saturating_add(1),
            }
            self.next = Some(now + INTERVAL);
        }
        pulse.unresponsive = self.missed >= 2;
        pulse
    }

    fn observe_tick(&mut self, now: Instant, wall: SystemTime) -> bool {
        // Some platforms pause the monotonic clock during sleep. A wall-clock
        // jump gets the same conservative reset, including a backwards jump.
        let resumed = self
            .last_tick
            .replace((now, wall))
            .is_some_and(|(last, last_wall)| {
                now.saturating_duration_since(last) >= WAKE_GAP
                    || wall
                        .duration_since(last_wall)
                        .map_or(true, |elapsed| elapsed >= WAKE_GAP)
            });
        if resumed {
            self.missed = 0;
            self.next = Some(now + WAKE_GRACE);
        }
        resumed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_clock_sleep_grants_fresh_probe_grace_even_if_monotonic_time_paused() {
        let now = Instant::now();
        let wall = SystemTime::now();
        let mut heartbeat = StateHeartbeat::default();
        assert!(!heartbeat.observe_tick(now, wall));
        heartbeat.missed = 2;
        let resumed = now + Duration::from_millis(90);
        assert!(heartbeat.observe_tick(resumed, wall + Duration::from_secs(60)));
        assert_eq!(heartbeat.missed, 0);
        assert_eq!(heartbeat.next, Some(resumed + WAKE_GRACE));
    }
}
