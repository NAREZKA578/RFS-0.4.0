//! One serialized datagram on its way out.

use rfs_core::packet::{PacketHeader, Serializable, HEADER_SIZE};
use std::sync::Arc;
use tracing::warn;

#[derive(Debug, Clone)]
pub struct OutgoingPacket {
    pub header: PacketHeader,
    /// Bug #818: shared payload bytes. Delta-cache hits can reuse the same
    /// serialized payload across clients without cloning the content.
    pub payload: Arc<Vec<u8>>,
}

impl OutgoingPacket {
    /// Bug №8/№9: serialization failure or an over-u16 payload used to be
    /// masked (`unwrap_or_default` + `as u16`) into a corrupt packet the
    /// peer drops in deserialize. Now it refuses loudly instead.
    pub fn new(header: PacketHeader, packet: impl Serializable) -> Option<Self> {
        let payload = match rfs_core::packet::encode(&packet) {
            Ok(bytes) => bytes,
            Err(e) => {
                warn!("OutgoingPacket serialize failed, dropping: {e}");
                return None;
            }
        };
        Self::raw(header, payload)
    }

    pub fn raw(mut header: PacketHeader, payload: impl Into<Arc<Vec<u8>>>) -> Option<Self> {
        let payload = payload.into();
        let len = match u16::try_from(payload.len()) {
            Ok(len) => len,
            Err(_) => {
                warn!(
                    "OutgoingPacket payload {} exceeds u16, dropping",
                    payload.len()
                );
                return None;
            }
        };
        header.payload_size = len;
        Some(Self { header, payload })
    }

    pub fn total_size(&self) -> usize {
        HEADER_SIZE + self.payload.len()
    }
}
