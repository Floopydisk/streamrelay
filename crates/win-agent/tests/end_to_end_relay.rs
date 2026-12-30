use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use linux_relay::{
    IngressConfig, RelayConfig, ReorderSection,
    forwarder::{ForwardProtocol, TargetConfig},
    start_relay,
};
use steering::SteeringMode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, watch};
use win_agent::dataplane::run_dataplane;
use win_agent::state::{AgentConfig, ControlCommand, IngestConfig, RuntimeState, WanConfig};

async fn free_udp_port() -> u16 {
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    s.local_addr().unwrap().port()
}

async fn free_tcp_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    l.local_addr().unwrap().port()
}

fn test_agent_config(
    relay_endpoint: String,
    udp_ingest_port: u16,
    tcp_ingest_port: u16,
    dante_ingest_port: u16,
) -> AgentConfig {
    let mut cfg = AgentConfig::default();
    cfg.relay.endpoint = relay_endpoint;
    cfg.relay.probe_interval_ms = 120;
    cfg.relay.probe_timeout_ms = 500;
    cfg.steering.mode = SteeringMode::PrimarySecondarySplit;
    cfg.wans = vec![
        WanConfig {
            id: "lifi".into(),
            name: "Lifi".into(),
            interface_name: "Loopback-Lifi".into(),
            local_ip: "127.0.0.1".into(),
            enabled: true,
            priority: 1,
        },
        WanConfig {
            id: "platinum-index".into(),
            name: "Platinum Index".into(),
            interface_name: "Loopback-Platinum".into(),
            local_ip: "127.0.0.1".into(),
            enabled: true,
            priority: 2,
        },
    ];
    cfg.ingests = vec![
        IngestConfig {
            stream_id: 1,
            name: "vMix -> Castr (SRT/UDP)".into(),
            protocol: "udp".into(),
            listen_addr: format!("127.0.0.1:{udp_ingest_port}"),
            app_exe: "vMix64.exe".into(),
            tier: "tier1".into(),
        },
        IngestConfig {
            stream_id: 3,
            name: "Mixlr / SAM Audio (TCP)".into(),
            protocol: "tcp".into(),
            listen_addr: format!("127.0.0.1:{tcp_ingest_port}"),
            app_exe: "Mixlr.exe".into(),
            tier: "tier1".into(),
        },
        IngestConfig {
            stream_id: 9,
            name: "Dante Local Audio Probe".into(),
            protocol: "udp".into(),
            listen_addr: format!("127.0.0.1:{dante_ingest_port}"),
            app_exe: "DanteVirtualSoundcard.exe".into(),
            tier: "tier1".into(),
        },
    ];
    cfg
}

#[tokio::test]
async fn end_to_end_bidirectional_udp_tcp_failover_and_dante_isolation() {
    // 1. Start mock upstream Castr UDP (SRT) server & mock upstream TCP (RTMP/Audio) server
    let castr_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let castr_udp_addr = castr_udp.local_addr().unwrap();

    let castr_tcp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let castr_tcp_addr = castr_tcp_listener.local_addr().unwrap();

    // 2. Start REAL linux-relay forwarding stream 1 -> UDP Castr and stream 3 -> TCP Castr
    let (relay_sd_tx, relay_sd_rx) = watch::channel(false);
    let relay_cfg = RelayConfig {
        ingress: IngressConfig {
            bind_addr: "127.0.0.1:0".into(),
            socket_recv_buffer_bytes: 1024 * 1024,
            socket_send_buffer_bytes: 1024 * 1024,
        },
        reorder: ReorderSection {
            max_window: 512,
            max_jitter_delay_ms: 40,
            metrics_interval_secs: 60,
        },
        targets: vec![
            TargetConfig {
                stream_id: 1,
                name: "Mock Castr UDP".into(),
                protocol: ForwardProtocol::Udp,
                remote_addr: castr_udp_addr.to_string(),
                reconnect_backoff_ms: 100,
            },
            TargetConfig {
                stream_id: 3,
                name: "Mock Castr TCP".into(),
                protocol: ForwardProtocol::Tcp,
                remote_addr: castr_tcp_addr.to_string(),
                reconnect_backoff_ms: 100,
            },
        ],
    };
    let running_relay = start_relay(relay_cfg, relay_sd_rx).await.unwrap();

    // 3. Start REAL win-agent dataplane connected to the real linux-relay
    let udp_ingest_port = free_udp_port().await;
    let tcp_ingest_port = free_tcp_port().await;
    let dante_ingest_port = free_udp_port().await;

    let tmp_cfg_path = PathBuf::from(format!(
        "{}/stream_bond_e2e_{}.toml",
        std::env::temp_dir().display(),
        udp_ingest_port
    ));
    let agent_cfg = test_agent_config(
        running_relay.local_addr.to_string(),
        udp_ingest_port,
        tcp_ingest_port,
        dante_ingest_port,
    );
    let state = Arc::new(RuntimeState::new(tmp_cfg_path.clone(), agent_cfg));
    let (cmd_tx, cmd_rx) = mpsc::channel::<ControlCommand>(64);
    let (agent_sd_tx, agent_sd_rx) = watch::channel(false);

    let dp_state = Arc::clone(&state);
    let dp_task = tokio::spawn(async move {
        run_dataplane(dp_state, cmd_rx, agent_sd_rx).await;
    });

    // Wait for live probes to establish Relay Connected + System Active over both WANs
    let mut snap_rx = state.subscribe_snapshots();
    let connected = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let s = snap_rx.borrow_and_update().clone();
            let both_acked = s.wans.len() == 2 && s.wans.iter().all(|w| w.probes_acked >= 1);
            if s.relay_connected && both_acked {
                return s;
            }
            if snap_rx.changed().await.is_err() {
                panic!("snapshot channel closed");
            }
        }
    })
    .await
    .expect("both WANs should receive probe ACKs from linux-relay");

    assert_eq!(connected.system_status_label, "System Active");
    assert_eq!(connected.active_tier1_label, "Lifi");
    assert_eq!(connected.active_tier2_label, "Platinum Index");

    // 4. Test A: Bidirectional UDP/SRT streaming with a multi-chunk >1400B payload!
    let vmix_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let vmix_ingest = format!("127.0.0.1:{udp_ingest_port}");

    // 2200-byte payload forces 2 chunks (1400 + 800) -> verifies unique per-chunk seq_no fix!
    let mut big_frame = vec![0x80u8; 2200]; // MSB 0x80 = SRT control hint
    big_frame[1..10].copy_from_slice(b"VMIX-LIVE");
    vmix_sock.send_to(&big_frame, &vmix_ingest).await.unwrap();

    // Receive both reordered chunks at mock Castr UDP server
    let mut received_udp = Vec::new();
    let mut buf = vec![0u8; 4096];
    let mut relay_forwarder_addr = None;
    tokio::time::timeout(Duration::from_secs(3), async {
        while received_udp.len() < big_frame.len() {
            let (n, src) = castr_udp.recv_from(&mut buf).await.unwrap();
            relay_forwarder_addr = Some(src);
            received_udp.extend_from_slice(&buf[..n]);
        }
    })
    .await
    .expect("Castr UDP should receive full multi-chunk frame without duplicate drop");
    assert_eq!(received_udp, big_frame);

    // Send SRT return ACK from Castr -> linux-relay -> win-agent -> local vMix socket!
    let srt_ack = b"SRT-ACK-OK-42";
    castr_udp
        .send_to(srt_ack, relay_forwarder_addr.unwrap())
        .await
        .unwrap();
    let (n_ret, _) = tokio::time::timeout(Duration::from_secs(3), vmix_sock.recv_from(&mut buf))
        .await
        .expect("vMix local UDP socket should receive bidirectional return ACK")
        .unwrap();
    assert_eq!(&buf[..n_ret], srt_ack);

    // 5. Test B: Bidirectional TCP/RTMP stream + ZERO-RESTART LIVE FAILOVER mid-stream!
    let tcp_server_task = tokio::spawn(async move {
        let (mut srv, _) = castr_tcp_listener.accept().await.unwrap();
        let mut part1 = vec![0u8; 16];
        srv.read_exact(&mut part1).await.unwrap();
        assert_eq!(&part1, b"RTMP-HANDSHAKE-1");
        srv.write_all(b"RTMP-SERVER-ACK!").await.unwrap();

        // After client disables Primary Lifi mid-stream, same TCP session stays alive!
        let mut part2 = vec![0u8; 18];
        srv.read_exact(&mut part2).await.unwrap();
        assert_eq!(&part2, b"POST-FAILOVER-DATA");
        srv.write_all(b"SURVIVED-FAILOVER!").await.unwrap();
    });

    let mut mixlr_tcp = TcpStream::connect(format!("127.0.0.1:{tcp_ingest_port}"))
        .await
        .unwrap();
    mixlr_tcp.write_all(b"RTMP-HANDSHAKE-1").await.unwrap();

    let mut ack1 = vec![0u8; 16];
    tokio::time::timeout(Duration::from_secs(3), mixlr_tcp.read_exact(&mut ack1))
        .await
        .expect("TCP encoder should receive upstream handshake ACK")
        .unwrap();
    assert_eq!(&ack1, b"RTMP-SERVER-ACK!");

    // LIVE ZERO-RESTART FAILOVER: disable Primary Lifi while TCP stream is open!
    cmd_tx
        .send(ControlCommand::ToggleWanEnabled {
            wan_id: "lifi".into(),
            enabled: false,
        })
        .await
        .unwrap();

    // Wait for policy failover snapshot to confirm Tier 1 shifted to Platinum Index
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let s = snap_rx.borrow_and_update().clone();
            if s.active_tier1_label == "Platinum Index" && s.in_failover {
                break;
            }
            snap_rx.changed().await.unwrap();
        }
    })
    .await
    .expect("Tier 1 should immediately fail over to Platinum Index without restart");

    // Continue streaming over the EXACT SAME TCP connection after Primary dropped!
    mixlr_tcp.write_all(b"POST-FAILOVER-DATA").await.unwrap();
    let mut ack2 = vec![0u8; 18];
    tokio::time::timeout(Duration::from_secs(3), mixlr_tcp.read_exact(&mut ack2))
        .await
        .expect("TCP stream should survive live ISP failover bidirectionally")
        .unwrap();
    assert_eq!(&ack2, b"SURVIVED-FAILOVER!");
    tcp_server_task.await.unwrap();

    // 6. Test C: Re-enable Lifi + Live Per-App Toggle (vMix -> Tier 2) + Dante Hard-Bypass
    cmd_tx
        .send(ControlCommand::ToggleWanEnabled {
            wan_id: "lifi".into(),
            enabled: true,
        })
        .await
        .unwrap();
    cmd_tx
        .send(ControlCommand::ToggleAppTunnel {
            exe_name: "vMix64.exe".into(),
            tunneled: false,
        })
        .await
        .unwrap();

    // Send a frame into the Dante-tagged ingest -> MUST be bypassed & counted!
    let dante_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    dante_sock
        .send_to(b"DANTE-PTP-AUDIO", format!("127.0.0.1:{dante_ingest_port}"))
        .await
        .unwrap();

    let final_snap = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let s = snap_rx.borrow_and_update().clone();
            let vmix_is_tier2 = s
                .ingests
                .iter()
                .any(|i| i.stream_id == 1 && !i.is_tier1);
            if vmix_is_tier2 && s.dante_bypassed_frames >= 1 {
                return s;
            }
            snap_rx.changed().await.unwrap();
        }
    })
    .await
    .expect("vMix live toggle to Tier 2 and Dante bypass counter should update live");

    assert!(final_snap.dante_bypassed_frames >= 1);
    assert!(
        final_snap
            .ingests
            .iter()
            .find(|i| i.stream_id == 1)
            .unwrap()
            .tx_packets
            >= 2
    );

    // Clean shutdown
    let _ = agent_sd_tx.send(true);
    let _ = relay_sd_tx.send(true);
    let _ = dp_task.await;
    let _ = running_relay.join_handle.await;
    let _ = std::fs::remove_file(&tmp_cfg_path);
}
