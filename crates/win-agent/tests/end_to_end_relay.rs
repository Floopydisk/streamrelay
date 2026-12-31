use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use linux_relay::{
    IngressConfig, RelayConfig, ReorderSection,
    forwarder::{ForwardProtocol, TargetConfig},
    probe_health_endpoint, start_relay,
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
    auth_token: String,
    udp_ingest_port: u16,
    tcp_ingest_port: u16,
    dante_ingest_port: u16,
    proxy_port: u16,
) -> AgentConfig {
    let mut cfg = AgentConfig::default();
    cfg.relay.endpoint = relay_endpoint;
    cfg.relay.auth_token = auth_token;
    cfg.relay.probe_interval_ms = 120;
    cfg.relay.probe_timeout_ms = 500;
    cfg.capture.proxy_listen_addr = format!("127.0.0.1:{proxy_port}");
    cfg.capture.transparent_enabled = false;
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
    cfg.apps = vec![
        win_agent::state::AppRuleConfig {
            display_name: "vMix".into(),
            exe_name: "vMix64.exe".into(),
            tunneled: true,
            category: "Video Production".into(),
        },
        win_agent::state::AppRuleConfig {
            display_name: "Mixlr".into(),
            exe_name: "Mixlr.exe".into(),
            tunneled: true,
            category: "Live Audio".into(),
        },
    ];
    cfg
}

#[tokio::test]
async fn end_to_end_auth_bidirectional_failover_remote_castr_hotload_and_proxy() {
    let shared_secret = "aurora-r16-broadcast-key".to_string();

    // 1. Start mock upstream Castr UDP A & B (to test live remote Castr target hot-swap!) + TCP server
    let castr_udp_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let castr_udp_a_addr = castr_udp_a.local_addr().unwrap();

    let castr_udp_b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let castr_udp_b_addr = castr_udp_b.local_addr().unwrap();

    let castr_tcp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let castr_tcp_addr = castr_tcp_listener.local_addr().unwrap();

    // 2. Start REAL authenticated linux-relay
    let (relay_sd_tx, relay_sd_rx) = watch::channel(false);
    let relay_cfg = RelayConfig {
        ingress: IngressConfig {
            bind_addr: "127.0.0.1:0".into(),
            health_bind_addr: Some("127.0.0.1:0".into()),
            auth_token: shared_secret.clone(),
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
                name: "Mock Castr UDP A".into(),
                protocol: ForwardProtocol::Udp,
                remote_addr: castr_udp_a_addr.to_string(),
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

    // Verify HTTP /health endpoint responds 200 OK with expected telemetry JSON
    let health_addr = running_relay
        .health_addr
        .expect("health server should bind when health_bind_addr is set");
    let health_body = tokio::task::spawn_blocking(move || {
        probe_health_endpoint(&health_addr.to_string())
    })
    .await
    .unwrap()
    .expect("relay HTTP /health probe should return 200 OK");
    assert!(
        health_body.contains("\"status\":\"ok\"") && health_body.contains("\"auth_enabled\":true"),
        "unexpected health response: {health_body}"
    );

    // 3. Start REAL win-agent dataplane connected with matching auth_token
    let udp_ingest_port = free_udp_port().await;
    let tcp_ingest_port = free_tcp_port().await;
    let dante_ingest_port = free_udp_port().await;
    let proxy_port = free_tcp_port().await;

    let tmp_cfg_path = PathBuf::from(format!(
        "{}/stream_bond_e2e_{}.toml",
        std::env::temp_dir().display(),
        udp_ingest_port
    ));
    let agent_cfg = test_agent_config(
        running_relay.local_addr.to_string(),
        shared_secret,
        udp_ingest_port,
        tcp_ingest_port,
        dante_ingest_port,
        proxy_port,
    );
    let state = Arc::new(RuntimeState::new(tmp_cfg_path.clone(), agent_cfg));
    let (cmd_tx, cmd_rx) = mpsc::channel::<ControlCommand>(64);
    let (agent_sd_tx, agent_sd_rx) = watch::channel(false);

    let dp_state = Arc::clone(&state);
    let dp_task = tokio::spawn(async move {
        run_dataplane(dp_state, cmd_rx, agent_sd_rx).await;
    });

    // Wait for authenticated probes over both WANs
    let mut snap_rx = state.subscribe_snapshots();
    let connected = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let s = snap_rx.borrow_and_update().clone();
            let both_acked = s.wans.len() == 2 && s.wans.iter().all(|w| w.probes_acked >= 1);
            if s.relay_connected && both_acked {
                return s;
            }
            snap_rx.changed().await.unwrap();
        }
    })
    .await
    .expect("both WANs should receive authenticated probe ACKs from linux-relay");
    assert_eq!(connected.system_status_label, "System Active");

    // 4. Test A: Bidirectional multi-chunk UDP/SRT streaming to Castr A
    let vmix_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let vmix_ingest = format!("127.0.0.1:{udp_ingest_port}");

    let mut big_frame = vec![0x80u8; 2200];
    big_frame[1..10].copy_from_slice(b"VMIX-LIVE");
    vmix_sock.send_to(&big_frame, &vmix_ingest).await.unwrap();

    let mut received_udp = Vec::new();
    let mut buf = vec![0u8; 4096];
    let mut relay_fwd_addr = None;
    tokio::time::timeout(Duration::from_secs(3), async {
        while received_udp.len() < big_frame.len() {
            let (n, src) = castr_udp_a.recv_from(&mut buf).await.unwrap();
            relay_fwd_addr = Some(src);
            received_udp.extend_from_slice(&buf[..n]);
        }
    })
    .await
    .expect("Castr A should receive full multi-chunk frame");
    assert_eq!(received_udp, big_frame);

    let srt_ack = b"SRT-ACK-OK-42";
    castr_udp_a
        .send_to(srt_ack, relay_fwd_addr.unwrap())
        .await
        .unwrap();
    let (n_ret, _) = tokio::time::timeout(Duration::from_secs(3), vmix_sock.recv_from(&mut buf))
        .await
        .expect("vMix should receive return ACK")
        .unwrap();
    assert_eq!(&buf[..n_ret], srt_ack);

    // 5. Test B: REMOTE LIVE CASTR HOT-LOAD from win-agent -> linux-relay WITHOUT RESTARTING!
    cmd_tx
        .send(ControlCommand::RelayUpsertTarget {
            stream_id: 1,
            name: "Castr Hot-Swapped B".into(),
            protocol: "udp".into(),
            remote_addr: castr_udp_b_addr.to_string(),
        })
        .await
        .unwrap();

    // Wait for Linux relay confirmation over the UDP tunnel
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let s = snap_rx.borrow_and_update().clone();
            let swapped = s.remote_relay.synced
                && s.remote_relay
                    .targets
                    .iter()
                    .any(|t| t.stream_id == 1 && t.remote_addr == castr_udp_b_addr.to_string());
            if swapped {
                break;
            }
            snap_rx.changed().await.unwrap();
        }
    })
    .await
    .expect("Linux relay should confirm hot-loaded Castr B target live");

    // Next frame from vMix MUST immediately arrive on Castr B with zero restart!
    let hot_payload = b"CASTR-B-LIVE-SWITCHED-FRAME";
    vmix_sock.send_to(hot_payload, &vmix_ingest).await.unwrap();
    let (nb, _) = tokio::time::timeout(Duration::from_secs(3), castr_udp_b.recv_from(&mut buf))
        .await
        .expect("Castr B should immediately receive packets after live remote hot-load")
        .unwrap();
    assert_eq!(&buf[..nb], hot_payload);

    // 6. Test C: Bidirectional TCP/RTMP stream + ZERO-RESTART LIVE FAILOVER mid-stream
    let tcp_server_task = tokio::spawn(async move {
        let (mut srv, _) = castr_tcp_listener.accept().await.unwrap();
        let mut part1 = vec![0u8; 16];
        srv.read_exact(&mut part1).await.unwrap();
        assert_eq!(&part1, b"RTMP-HANDSHAKE-1");
        srv.write_all(b"RTMP-SERVER-ACK!").await.unwrap();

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
        .expect("TCP encoder should receive handshake ACK")
        .unwrap();
    assert_eq!(&ack1, b"RTMP-SERVER-ACK!");

    cmd_tx
        .send(ControlCommand::ToggleWanEnabled {
            wan_id: "lifi".into(),
            enabled: false,
        })
        .await
        .unwrap();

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
    .expect("Tier 1 should immediately fail over to Platinum Index");

    mixlr_tcp.write_all(b"POST-FAILOVER-DATA").await.unwrap();
    let mut ack2 = vec![0u8; 18];
    tokio::time::timeout(Duration::from_secs(3), mixlr_tcp.read_exact(&mut ack2))
        .await
        .expect("TCP stream should survive failover bidirectionally")
        .unwrap();
    assert_eq!(&ack2, b"SURVIVED-FAILOVER!");
    tcp_server_task.await.unwrap();

    // 7. Test D: Fail-Open Per-Process Proxy (HTTP CONNECT) leaves non-selected traffic flowing untouched
    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_addr = echo_listener.local_addr().unwrap();
    let echo_srv = tokio::spawn(async move {
        let (mut s, _) = echo_listener.accept().await.unwrap();
        let mut b = [0u8; 8];
        s.read_exact(&mut b).await.unwrap();
        s.write_all(&b).await.unwrap();
    });

    let mut proxy_client = TcpStream::connect(format!("127.0.0.1:{proxy_port}"))
        .await
        .unwrap();
    let connect_req = format!("CONNECT {echo_addr} HTTP/1.1\r\nHost: {echo_addr}\r\n\r\n");
    proxy_client.write_all(connect_req.as_bytes()).await.unwrap();
    let mut resp_buf = vec![0u8; 128];
    let n = proxy_client.read(&mut resp_buf).await.unwrap();
    assert!(
        String::from_utf8_lossy(&resp_buf[..n]).contains("200"),
        "proxy should return 200 Connection Established"
    );
    proxy_client.write_all(b"PING1234").await.unwrap();
    let mut pong = [0u8; 8];
    proxy_client.read_exact(&mut pong).await.unwrap();
    assert_eq!(&pong, b"PING1234");
    echo_srv.await.unwrap();

    // 8. Test E: Dante Hard-Bypass
    let dante_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    dante_sock
        .send_to(b"DANTE-PTP-AUDIO", format!("127.0.0.1:{dante_ingest_port}"))
        .await
        .unwrap();

    let final_snap = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let s = snap_rx.borrow_and_update().clone();
            if s.dante_bypassed_frames >= 1 && s.capture.bypassed_packets >= 1 {
                return s;
            }
            snap_rx.changed().await.unwrap();
        }
    })
    .await
    .expect("Dante bypass and fail-open proxy counters should increment live");
    assert!(final_snap.dante_bypassed_frames >= 1);

    let _ = agent_sd_tx.send(true);
    let _ = relay_sd_tx.send(true);
    let _ = dp_task.await;
    let _ = running_relay.join_handle.await;
    let _ = std::fs::remove_file(&tmp_cfg_path);
}
