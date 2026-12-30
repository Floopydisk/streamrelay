use bytes::Bytes;
use serde::{Deserialize, Serialize};

/// Reserved `stream_id` carried on remote relay management RPC packets (`PacketFlags::CONTROL`).
pub const ADMIN_STREAM_ID: u32 = 0xFFFF_FFFE;

/// Outbound target specification managed live on the Linux cloud relay (Castr SRT/RTMP, Mixlr, SAM).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayTargetSpec {
    pub stream_id: u32,
    pub name: String,
    /// `"udp"` (SRT/UDP) or `"tcp"` (RTMP/Icecast/Audio)
    pub protocol: String,
    pub remote_addr: String,
    #[serde(default = "default_backoff")]
    pub reconnect_backoff_ms: u64,
}

fn default_backoff() -> u64 {
    500
}

/// Per-stream runtime telemetry reported from the Linux cloud relay to the Windows UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayStreamTelemetry {
    pub stream_id: u32,
    pub active_wan_id: Option<u16>,
    pub packets_emitted: u64,
    pub reordered_packets: u64,
    pub duplicates_dropped: u64,
    pub gaps_skipped: u64,
    pub path_switches: u64,
    pub bytes_forwarded_out: u64,
    pub bytes_returned_in: u64,
}

/// Authenticated remote management commands sent from `win-agent` to `linux-relay` over UDP `41000`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum RelayAdminRequest {
    GetStatus {
        req_id: u64,
    },
    UpsertTarget {
        req_id: u64,
        target: RelayTargetSpec,
    },
    RemoveTarget {
        req_id: u64,
        stream_id: u32,
    },
    UpdateReorder {
        req_id: u64,
        max_window: usize,
        max_jitter_delay_ms: u64,
    },
}

/// Remote management response returned by `linux-relay` over the same UDP tunnel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RelayAdminResponse {
    Status {
        req_id: u64,
        ok: bool,
        message: String,
        uptime_secs: u64,
        config_revision: u64,
        bind_addr: String,
        max_window: usize,
        max_jitter_delay_ms: u64,
        targets: Vec<RelayTargetSpec>,
        streams: Vec<RelayStreamTelemetry>,
    },
}

pub fn encode_admin_request(req: &RelayAdminRequest) -> Result<Bytes, serde_json::Error> {
    serde_json::to_vec(req).map(Bytes::from)
}

pub fn decode_admin_request(buf: &[u8]) -> Result<RelayAdminRequest, serde_json::Error> {
    serde_json::from_slice(buf)
}

pub fn encode_admin_response(resp: &RelayAdminResponse) -> Result<Bytes, serde_json::Error> {
    serde_json::to_vec(resp).map(Bytes::from)
}

pub fn decode_admin_response(buf: &[u8]) -> Result<RelayAdminResponse, serde_json::Error> {
    serde_json::from_slice(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_admin_upsert_target_rpc() {
        let req = RelayAdminRequest::UpsertTarget {
            req_id: 7,
            target: RelayTargetSpec {
                stream_id: 1,
                name: "Castr Primary".into(),
                protocol: "udp".into(),
                remote_addr: "ingest.castr.io:9000".into(),
                reconnect_backoff_ms: 500,
            },
        };
        let encoded = encode_admin_request(&req).unwrap();
        assert_eq!(decode_admin_request(&encoded).unwrap(), req);
    }
}
