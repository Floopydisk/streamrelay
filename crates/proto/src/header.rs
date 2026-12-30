use serde::{Deserialize, Serialize};

/// 4-byte wire magic identifying `stream-bond` framed UDP packets.
pub const MAGIC: [u8; 4] = *b"SBND";

/// Current wire protocol version.
pub const PROTOCOL_VERSION: u8 = 1;

/// Fixed serialized byte length of [`PacketHeader`]:
/// 4 (magic) + 1 (version) + 1 (flags) + 1 (tier) + 1 (reserved)
/// + 4 (stream_id) + 2 (wan_id) + 2 (payload_len)
/// + 8 (seq_no) + 8 (ts_us) + 4 (checksum) = 36 bytes.
pub const HEADER_LEN: usize = 36;

/// Bitflags carried on each framed packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PacketFlags(pub u8);

impl PacketFlags {
    pub const DATA: u8 = 0b0000_0001;
    pub const PROBE: u8 = 0b0000_0010;
    pub const PROBE_ACK: u8 = 0b0000_0100;
    pub const DUPLICATE: u8 = 0b0000_1000;
    pub const CONTROL: u8 = 0b0001_0000;
    pub const KEYFRAME_HINT: u8 = 0b0010_0000;
    /// Packet flows from cloud relay back to Windows agent (e.g. SRT ACK/handshake, RTMP server response).
    pub const RETURN_PATH: u8 = 0b0100_0000;
    /// Signals a new encoder session on this `stream_id` so the receiver resets sequence tracking.
    pub const STREAM_RESET: u8 = 0b1000_0000;

    pub const fn new(bits: u8) -> Self {
        Self(bits)
    }

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn contains(self, flag: u8) -> bool {
        (self.0 & flag) != 0
    }

    pub const fn with(self, flag: u8) -> Self {
        Self(self.0 | flag)
    }
}

/// Broadcast priority tier carried on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TrafficTier {
    /// Protected live broadcast applications (vMix, OBS, Mixlr, SAM Broadcaster).
    Tier1Broadcast = 1,
    /// Standard / background / non-broadcast traffic.
    Tier2Standard = 2,
}

impl TrafficTier {
    pub fn from_u8(val: u8) -> Option<Self> {
        match val {
            1 => Some(Self::Tier1Broadcast),
            2 => Some(Self::Tier2Standard),
            _ => None,
        }
    }
}

/// Fixed-width binary wire header for multi-path tunnel packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub magic: [u8; 4],
    pub version: u8,
    pub flags: PacketFlags,
    pub tier: TrafficTier,
    pub stream_id: u32,
    pub wan_id: u16,
    pub payload_len: u16,
    pub seq_no: u64,
    pub ts_us: u64,
    pub checksum: u32,
}

impl PacketHeader {
    pub fn new(
        flags: PacketFlags,
        tier: TrafficTier,
        stream_id: u32,
        wan_id: u16,
        seq_no: u64,
        ts_us: u64,
        payload_len: u16,
    ) -> Self {
        Self {
            magic: MAGIC,
            version: PROTOCOL_VERSION,
            flags,
            tier,
            stream_id,
            wan_id,
            payload_len,
            seq_no,
            ts_us,
            checksum: 0,
        }
    }
}
