//! Per-connection admission gates: command dedup, per-type packet budgets,
//! resync quota and map-description resend cooldown.

use super::Connection;
use crate::command::CommandAdmission;
use rfs_core::packet::PacketType;
use std::time::Instant;

impl Connection {
    /// Stage II: decide whether one decoded Command may reach the game layer.
    /// Called only after the session echo and the reliable-arrival verdict
    /// have both passed, so the gate sees only commands from the right peer.
    pub fn admit_command(&self, command_id: u64) -> CommandAdmission {
        self.command_gate.lock().admit(command_id, Instant::now())
    }

    /// Stage I: whether one more packet of this type may enter dispatch.
    ///
    /// Types have independent windows so a heartbeat flood cannot starve game
    /// input, and the caller must have already verified the session echo. The
    /// table is bounded by the fixed `PacketType` domain; unknown wire values
    /// never reach this method because the session gate refuses them first.
    pub fn admit_packet_type(&self, kind: PacketType) -> bool {
        let limit = crate::limits::max_packets_per_second(kind);
        let mut rates = self.packet_rates.lock();
        let window = rates
            .entry(kind as u8)
            .or_insert_with(|| crate::limits::RateWindow::new(Instant::now()));
        window.admit(limit, crate::limits::PACKET_RATE_WINDOW, Instant::now())
    }

    /// Stage I: whether this connection may spend the server's resync work this
    /// second. The gate is checked before the request flag is set.
    pub fn admit_resync(&self) -> bool {
        self.resync_gate.lock().admit(
            crate::limits::MAX_RESYNC_PER_SECOND,
            crate::limits::RESYNC_RATE_WINDOW,
            Instant::now(),
        )
    }

    /// Stage I: whether a retry needs the map again. The first send (no
    /// timestamp yet) always goes; later retries are gated by a cooldown.
    pub fn admit_map_description(&self, now: Instant) -> bool {
        match *self.map_description_sent_at.lock() {
            None => true,
            Some(last) => {
                now.saturating_duration_since(last)
                    >= crate::limits::MAP_DESCRIPTION_RESEND_COOLDOWN
            }
        }
    }

    pub fn note_map_description_sent(&self) {
        *self.map_description_sent_at.lock() = Some(Instant::now());
    }
}
