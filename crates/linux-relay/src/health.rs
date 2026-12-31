use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream as AsyncTcpStream};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::LiveRelayController;

/// Read-only health snapshot serialized to JSON for HTTP `/health`, `/healthz`, and `/readyz`.
#[derive(Debug, Clone)]
pub struct HealthSnapshot {
    pub uptime_secs: u64,
    pub config_revision: u64,
    pub bind_addr: String,
    pub auth_enabled: bool,
    pub target_count: usize,
    pub active_streams: usize,
    pub max_window: usize,
    pub max_jitter_delay_ms: u64,
}

impl HealthSnapshot {
    pub fn to_json(&self) -> String {
        let escaped_bind = escape_json_str(&self.bind_addr);
        let version = env!("CARGO_PKG_VERSION");
        format!(
            concat!(
                "{{\"status\":\"ok\",",
                "\"service\":\"stream-bond-relay\",",
                "\"version\":\"{version}\",",
                "\"uptime_secs\":{uptime},",
                "\"config_revision\":{rev},",
                "\"bind_addr\":\"{bind}\",",
                "\"auth_enabled\":{auth},",
                "\"targets\":{targets},",
                "\"active_streams\":{streams},",
                "\"max_window\":{win},",
                "\"max_jitter_delay_ms\":{jitter}}}\n"
            ),
            version = version,
            uptime = self.uptime_secs,
            rev = self.config_revision,
            bind = escaped_bind,
            auth = self.auth_enabled,
            targets = self.target_count,
            streams = self.active_streams,
            win = self.max_window,
            jitter = self.max_jitter_delay_ms,
        )
    }
}

fn escape_json_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(&mut out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Binds and spawns a lightweight, zero-dependency HTTP/1.1 health check server
/// suitable for Docker, Coolify, Kubernetes, and cloud load balancer probes.
pub async fn spawn_health_server(
    bind_addr: &str,
    controller: Arc<LiveRelayController>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("failed to bind relay health endpoint on {bind_addr}"))?;
    let local_addr = listener.local_addr()?;

    info!(health_addr = %local_addr, "relay HTTP health endpoint listening on /health");

    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, peer)) => {
                            let ctrl = Arc::clone(&controller);
                            tokio::spawn(async move {
                                if let Err(err) = handle_health_conn(stream, &ctrl).await {
                                    debug!(%peer, "health check connection closed: {err}");
                                }
                            });
                        }
                        Err(err) => {
                            warn!("health endpoint accept error: {err}");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
    });

    Ok((local_addr, handle))
}

async fn handle_health_conn(
    mut stream: AsyncTcpStream,
    controller: &LiveRelayController,
) -> Result<()> {
    let mut buf = [0u8; 2048];
    let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
        .await
        .context("health request read timed out")?
        .context("failed to read health request")?;
    if n == 0 {
        return Ok(());
    }

    let req_line = std::str::from_utf8(&buf[..n])
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");
    let path = raw_target.split('?').next().unwrap_or("/");

    let (status_line, body, send_body) = match method {
        "GET" | "HEAD" => {
            let is_head = method == "HEAD";
            match path {
                "/" | "/health" | "/healthz" | "/readyz" | "/livez" => {
                    let body = controller.health_snapshot().to_json();
                    ("200 OK", body, !is_head)
                }
                _ => ("404 Not Found", "{\"status\":\"not_found\"}\n".to_string(), !is_head),
            }
        }
        _ => (
            "405 Method Not Allowed",
            "{\"status\":\"method_not_allowed\"}\n".to_string(),
            true,
        ),
    };

    let header = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );

    stream.write_all(header.as_bytes()).await?;
    if send_body {
        stream.write_all(body.as_bytes()).await?;
    }
    let _ = stream.shutdown().await;
    Ok(())
}

/// Converts wildcard bind addresses (`0.0.0.0:41001`, `[::]:41001`) into a loopback
/// target suitable for local container `HEALTHCHECK` probes.
pub fn normalize_probe_addr(addr: &str) -> String {
    let trimmed = addr.trim();
    if let Some(port) = trimmed.strip_prefix("0.0.0.0:") {
        return format!("127.0.0.1:{port}");
    }
    if let Some(port) = trimmed.strip_prefix("[::]:") {
        return format!("[::1]:{port}");
    }
    if let Some(port) = trimmed.strip_prefix("::") {
        if let Some(p) = port.strip_prefix(':') {
            return format!("[::1]:{p}");
        }
    }
    trimmed.to_string()
}

/// Synchronous HTTP probe used by `stream-bond-relay --healthcheck` inside distroless
/// Docker containers (where `curl` / `wget` are not installed).
pub fn probe_health_endpoint(addr: &str) -> Result<String> {
    let target = normalize_probe_addr(addr);
    let timeout = Duration::from_secs(2);
    let sock_addr: SocketAddr = target
        .parse()
        .with_context(|| format!("invalid health probe address '{target}'"))?;
    let mut stream = TcpStream::connect_timeout(&sock_addr, timeout)
        .with_context(|| format!("could not connect to relay health endpoint at {target}"))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    stream.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    stream.flush()?;

    let mut resp = String::new();
    stream.read_to_string(&mut resp)?;
    let status_line = resp.lines().next().unwrap_or("");
    if status_line.starts_with("HTTP/1.1 200") || status_line.starts_with("HTTP/1.0 200") {
        let body = resp
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.trim().to_string())
            .unwrap_or_default();
        Ok(body)
    } else {
        bail!("unhealthy response from {target}: {status_line}");
    }
}
