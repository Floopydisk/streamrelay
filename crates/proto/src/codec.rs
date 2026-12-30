use bytes::{BufMut, Bytes, BytesMut};
use thiserror::Error;

use crate::header::{HEADER_LEN, MAGIC, PROTOCOL_VERSION, PacketFlags, PacketHeader, TrafficTier};

/// Maximum UDP payload carried inside a single framed data packet (keeps under common 1500 MTU).
pub const MAX_PAYLOAD_LEN: usize = 1400;

/// Maximum payload carried inside a framed `CONTROL` / admin RPC datagram.
pub const MAX_CONTROL_PAYLOAD_LEN: usize = 8192;

/// Serialized size of [`ProbePayload`].
pub const PROBE_PAYLOAD_LEN: usize = 32;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProtoError {
    #[error("packet too short: got {actual} bytes, need at least {expected}")]
    Truncated { expected: usize, actual: usize },

    #[error("invalid packet magic: {0:?}")]
    InvalidMagic([u8; 4]),

    #[error("unsupported protocol version: {0}")]
    UnsupportedVersion(u8),

    #[error("invalid traffic tier byte: {0}")]
    InvalidTier(u8),

    #[error("payload length {0} exceeds maximum allowed")]
    PayloadTooLarge(usize),

    #[error("packet length mismatch: header declares {declared} payload bytes, buffer has {actual}")]
    LengthMismatch { declared: usize, actual: usize },

    #[error("checksum or auth tag mismatch: expected 0x{expected:08x}, computed 0x{computed:08x}")]
    ChecksumMismatch { expected: u32, computed: u32 },
}

/// Complete decoded tunnel packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub header: PacketHeader,
    pub payload: Bytes,
}

/// Binary payload carried by `PROBE` and `PROBE_ACK` control packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbePayload {
    pub probe_id: u64,
    pub client_tx_us: u64,
    pub relay_rx_us: u64,
    pub relay_tx_us: u64,
}

pub fn encode_probe_payload(probe: &ProbePayload) -> Bytes {
    let mut buf = BytesMut::with_capacity(PROBE_PAYLOAD_LEN);
    buf.put_u64(probe.probe_id);
    buf.put_u64(probe.client_tx_us);
    buf.put_u64(probe.relay_rx_us);
    buf.put_u64(probe.relay_tx_us);
    buf.freeze()
}

pub fn decode_probe_payload(buf: &[u8]) -> Result<ProbePayload, ProtoError> {
    if buf.len() < PROBE_PAYLOAD_LEN {
        return Err(ProtoError::Truncated {
            expected: PROBE_PAYLOAD_LEN,
            actual: buf.len(),
        });
    }
    Ok(ProbePayload {
        probe_id: u64::from_be_bytes(buf[0..8].try_into().unwrap()),
        client_tx_us: u64::from_be_bytes(buf[8..16].try_into().unwrap()),
        relay_rx_us: u64::from_be_bytes(buf[16..24].try_into().unwrap()),
        relay_tx_us: u64::from_be_bytes(buf[24..32].try_into().unwrap()),
    })
}

fn compute_integrity_tag(header_without_crc: &[u8], payload: &[u8], auth_key: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    if !auth_key.is_empty() {
        hasher.update(auth_key);
    }
    hasher.update(header_without_crc);
    hasher.update(payload);
    if !auth_key.is_empty() {
        hasher.update(auth_key);
    }
    hasher.finalize()
}

fn max_len_for_flags(flags: PacketFlags) -> usize {
    if flags.contains(PacketFlags::CONTROL) && !flags.contains(PacketFlags::DATA) {
        MAX_CONTROL_PAYLOAD_LEN
    } else {
        MAX_PAYLOAD_LEN
    }
}

/// Encodes a header and payload with standard unauthenticated CRC32 integrity check.
pub fn encode_packet(header: &PacketHeader, payload: &[u8]) -> Result<Bytes, ProtoError> {
    encode_packet_auth(header, payload, &[])
}

/// Encodes a header and payload with optional pre-shared key integrity authentication.
pub fn encode_packet_auth(
    header: &PacketHeader,
    payload: &[u8],
    auth_key: &[u8],
) -> Result<Bytes, ProtoError> {
    let mut out = BytesMut::with_capacity(HEADER_LEN + payload.len());
    encode_packet_into_auth(header, payload, auth_key, &mut out)?;
    Ok(out.freeze())
}

/// Bounds-checked encoding into a reusable [`BytesMut`] buffer (unauthenticated).
pub fn encode_packet_into(
    header: &PacketHeader,
    payload: &[u8],
    out: &mut BytesMut,
) -> Result<(), ProtoError> {
    encode_packet_into_auth(header, payload, &[], out)
}

/// Bounds-checked encoding into a reusable [`BytesMut`] buffer with optional shared key.
pub fn encode_packet_into_auth(
    header: &PacketHeader,
    payload: &[u8],
    auth_key: &[u8],
    out: &mut BytesMut,
) -> Result<(), ProtoError> {
    let limit = max_len_for_flags(header.flags);
    if payload.len() > limit {
        return Err(ProtoError::PayloadTooLarge(payload.len()));
    }
    let payload_len = payload.len() as u16;
    let start = out.len();
    out.reserve(HEADER_LEN + payload.len());

    out.put_slice(&MAGIC);
    out.put_u8(PROTOCOL_VERSION);
    out.put_u8(header.flags.bits());
    out.put_u8(header.tier as u8);
    out.put_u8(0); // reserved
    out.put_u32(header.stream_id);
    out.put_u16(header.wan_id);
    out.put_u16(payload_len);
    out.put_u64(header.seq_no);
    out.put_u64(header.ts_us);

    let tag = compute_integrity_tag(&out[start..start + HEADER_LEN - 4], payload, auth_key);
    out.put_u32(tag);
    out.put_slice(payload);
    Ok(())
}

/// Bounds-checked decoding with magic, version, length, and CRC32 verification.
pub fn decode_packet(buf: &[u8]) -> Result<Packet, ProtoError> {
    decode_packet_auth(buf, &[])
}

/// Bounds-checked decoding with optional pre-shared key integrity verification.
pub fn decode_packet_auth(buf: &[u8], auth_key: &[u8]) -> Result<Packet, ProtoError> {
    if buf.len() < HEADER_LEN {
        return Err(ProtoError::Truncated {
            expected: HEADER_LEN,
            actual: buf.len(),
        });
    }

    let magic: [u8; 4] = buf[0..4].try_into().unwrap();
    if magic != MAGIC {
        return Err(ProtoError::InvalidMagic(magic));
    }

    let version = buf[4];
    if version != PROTOCOL_VERSION {
        return Err(ProtoError::UnsupportedVersion(version));
    }

    let flags = PacketFlags::new(buf[5]);
    let tier = TrafficTier::from_u8(buf[6]).ok_or(ProtoError::InvalidTier(buf[6]))?;
    let stream_id = u32::from_be_bytes(buf[8..12].try_into().unwrap());
    let wan_id = u16::from_be_bytes(buf[12..14].try_into().unwrap());
    let payload_len = u16::from_be_bytes(buf[14..16].try_into().unwrap()) as usize;

    let limit = max_len_for_flags(flags);
    if payload_len > limit {
        return Err(ProtoError::PayloadTooLarge(payload_len));
    }

    let actual_payload = buf.len() - HEADER_LEN;
    if actual_payload != payload_len {
        return Err(ProtoError::LengthMismatch {
            declared: payload_len,
            actual: actual_payload,
        });
    }

    let seq_no = u64::from_be_bytes(buf[16..24].try_into().unwrap());
    let ts_us = u64::from_be_bytes(buf[24..32].try_into().unwrap());
    let expected_crc = u32::from_be_bytes(buf[32..36].try_into().unwrap());

    let payload_slice = &buf[HEADER_LEN..];
    let computed_crc = compute_integrity_tag(&buf[0..HEADER_LEN - 4], payload_slice, auth_key);
    if expected_crc != computed_crc {
        return Err(ProtoError::ChecksumMismatch {
            expected: expected_crc,
            computed: computed_crc,
        });
    }

    Ok(Packet {
        header: PacketHeader {
            magic,
            version,
            flags,
            tier,
            stream_id,
            wan_id,
            payload_len: payload_len as u16,
            seq_no,
            ts_us,
            checksum: expected_crc,
        },
        payload: Bytes::copy_from_slice(payload_slice),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_data_packet() {
        let payload = b"broadcast-video-chunk-h264-idr";
        let hdr = PacketHeader::new(
            PacketFlags::new(PacketFlags::DATA | PacketFlags::KEYFRAME_HINT),
            TrafficTier::Tier1Broadcast,
            42,
            1,
            9001,
            1_700_000_000_123_456,
            payload.len() as u16,
        );
        let wire = encode_packet(&hdr, payload).expect("encode");
        let decoded = decode_packet(&wire).expect("decode");
        assert_eq!(decoded.header.stream_id, 42);
        assert_eq!(decoded.header.wan_id, 1);
        assert_eq!(decoded.header.seq_no, 9001);
        assert_eq!(decoded.header.tier, TrafficTier::Tier1Broadcast);
        assert!(decoded.header.flags.contains(PacketFlags::KEYFRAME_HINT));
        assert_eq!(decoded.payload.as_ref(), payload);
    }

    #[test]
    fn rejects_wrong_auth_key_and_corrupted_payload() {
        let hdr = PacketHeader::new(
            PacketFlags::new(PacketFlags::DATA),
            TrafficTier::Tier1Broadcast,
            1,
            1,
            1,
            100,
            5,
        );
        let wire = encode_packet_auth(&hdr, b"hello", b"studio-secret").unwrap();
        assert!(decode_packet_auth(&wire, b"studio-secret").is_ok());
        assert!(matches!(
            decode_packet_auth(&wire, b"wrong-secret"),
            Err(ProtoError::ChecksumMismatch { .. })
        ));

        let mut corrupted = wire.to_vec();
        corrupted[HEADER_LEN + 2] ^= 0xFF;
        assert!(matches!(
            decode_packet_auth(&corrupted, b"studio-secret"),
            Err(ProtoError::ChecksumMismatch { .. })
        ));
    }

    #[test]
    fn roundtrip_probe_payload() {
        let probe = ProbePayload {
            probe_id: 77,
            client_tx_us: 1000,
            relay_rx_us: 2000,
            relay_tx_us: 2050,
        };
        let bytes = encode_probe_payload(&probe);
        assert_eq!(decode_probe_payload(&bytes).unwrap(), probe);
    }
}
