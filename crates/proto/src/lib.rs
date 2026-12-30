pub mod admin;
pub mod codec;
pub mod header;
pub mod reorder;
pub mod version;

pub use admin::{
    ADMIN_STREAM_ID, RelayAdminRequest, RelayAdminResponse, RelayStreamTelemetry, RelayTargetSpec,
    decode_admin_request, decode_admin_response, encode_admin_request, encode_admin_response,
};
pub use codec::{
    MAX_CONTROL_PAYLOAD_LEN, MAX_PAYLOAD_LEN, Packet, ProbePayload, ProtoError, decode_packet,
    decode_packet_auth, decode_probe_payload, encode_packet, encode_packet_auth,
    encode_packet_into, encode_packet_into_auth, encode_probe_payload,
};
pub use header::{
    HEADER_LEN, MAGIC, PROTOCOL_VERSION, PacketFlags, PacketHeader, TrafficTier,
};
pub use reorder::{ReorderBuffer, ReorderConfig, ReorderMetrics};
pub use version::{
    HandshakeVersionStatus, PROTOCOL_CRATE_VERSION, SemVer, VersionCompatibilityError,
    check_handshake_version, check_handshake_version_against,
};
