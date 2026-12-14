//! Tailscale target resolution, peer address helpers, and syslog / panic logging.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};

use holdover_lan::{host_kind, is_tailscale, is_tailscale_ipv6, pin_from_hex, DEFAULT_PORT};
use serde_json::Value;

pub(super) fn spki_pin(spki: &str) -> Result<[u8; 32], String> {
    pin_from_hex(spki).map_err(|_| "unauthorized".into())
}

pub(super) fn missing_tailscale(typed: &str) -> (&'static str, String) {
    if is_tailscale_ipv6(typed) {
        (
            "tailscale-ipv6",
            format!("tried {typed}:43720 ipv6-only tailscale"),
        )
    } else if typed.is_empty() {
        ("need-tailscale", "no tailscale".to_string())
    } else {
        ("no-tailscale", format!("tried {typed}:43720 no tailscale"))
    }
}

pub(super) fn peer_hosts(value: &str) -> Vec<String> {
    let mut hosts: Vec<String> = value
        .split(',')
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect();
    hosts.dedup();
    hosts
}

pub(super) fn pair_detail(hosts: &[String], code: &str) -> String {
    let why = if code == "pair-pin" || code == "unauthorized" {
        "auth failed"
    } else if code == "pair-unreachable" {
        "timeout"
    } else {
        code
    };
    hosts
        .iter()
        .map(|host| format!("tried {host}:{DEFAULT_PORT} {why}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// A typed address wins. Otherwise the saved Tailscale addresses are used.
/// Wi-Fi addresses and port 0 are never dialed. A MagicDNS name is kept only
/// when it resolves inside 100.64.0.0/10.
pub(super) fn sync_addresses(explicit_host: &str, saved: Option<&Value>) -> Vec<SocketAddr> {
    let typed = explicit_host.trim();
    let mut hosts = Vec::new();
    if !typed.is_empty() {
        hosts.extend(tailscale_targets(typed));
    } else if let Some(peer) = saved {
        for host in peer_hosts(peer["host"].as_str().unwrap_or("")) {
            hosts.extend(tailscale_targets(&host));
        }
    }
    let mut out = Vec::new();
    for ip in hosts {
        let addr = SocketAddr::new(ip, DEFAULT_PORT);
        if addr.port() != 0 && !out.contains(&addr) {
            out.push(addr);
        }
    }
    out
}

fn tailscale_targets(host: &str) -> Vec<IpAddr> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return if is_tailscale(host) {
            vec![IpAddr::V4(ip)]
        } else {
            Vec::new()
        };
    }
    let Ok(found) = (host, DEFAULT_PORT).to_socket_addrs() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for addr in found {
        if let IpAddr::V4(ip) = addr.ip() {
            if is_tailscale(&ip.to_string()) && !out.contains(&IpAddr::V4(ip)) {
                out.push(IpAddr::V4(ip));
            }
        }
    }
    out
}

pub(super) fn lan_log(action: &str, result: &str, host: &str, port: u16) {
    let kind = if host.is_empty() {
        "none"
    } else {
        host_kind(host)
    };
    lan_log_detail(action, result, &format!("host={kind} port={port}"));
}

pub(super) fn lan_log_detail(action: &str, result: &str, detail: &str) {
    let detail = detail.replace(['\n', '\r'], " ");
    syslog_line(&format!("lan action={action} result={result} {detail}"));
}

pub(super) fn syslog_line(line: &str) {
    eprintln!("holdover: {line}");
    crate::phone::log_line(line);
    #[cfg(not(target_os = "android"))]
    {
        static OPENLOG: std::sync::Once = std::sync::Once::new();
        static IDENT: &std::ffi::CStr = c"holdover";
        OPENLOG.call_once(|| unsafe {
            libc::openlog(
                IDENT.as_ptr(),
                libc::LOG_PID | libc::LOG_NDELAY,
                libc::LOG_USER,
            );
        });
        let message = std::ffi::CString::new(line)
            .unwrap_or_else(|_| std::ffi::CString::new("holdover lan").unwrap());
        unsafe {
            libc::syslog(libc::LOG_INFO, c"%s".as_ptr(), message.as_ptr());
        }
    }
}

pub(crate) fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    let raw = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown panic");
    let flat = raw.replace(['\n', '\r'], " ");
    let text: String = flat.chars().take(200).collect();
    if text.is_empty() {
        "unknown panic".into()
    } else {
        text
    }
}

pub(crate) fn report_panic_text(text: &str) {
    let flat = text.replace(['\n', '\r'], " ");
    let shown: String = flat.chars().take(200).collect();
    syslog_line(&format!("panic {shown}"));
}
