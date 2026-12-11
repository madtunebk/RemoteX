//! Minimal mDNS scan + subnet fallback for Philips JointSpace TVs (no extra dependencies).
//! Sends PTR queries with the unicast-response bit set, so replies come back
//! to our ephemeral port and no multicast group join is needed.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use reqwest::blocking::Client;

const SECURE: &str = "_philipstv_s_rpc._tcp.local";
const PLAIN: &str = "_philipstv_rpc._tcp.local";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub ip: String,
    pub port: u16,
    /// `_philipstv_s_rpc` (HTTPS :1926 + digest auth) vs `_philipstv_rpc` (HTTP :1925, no auth).
    pub secure: bool,
    /// mDNS instance label or model name, e.g. `6_50PUS7304/12`
    pub model: String,
    /// TV's own name from `/6/system` (best effort)
    pub name: String,
}

impl Found {
    /// Both secure (HTTPS :1926 + digest) and plain (HTTP :1925, no auth) JointSpace v6 TVs are supported.
    pub fn compatible(&self) -> bool {
        true
    }
}

fn question(name: &str) -> Vec<u8> {
    let mut q = Vec::new();
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&12u16.to_be_bytes()); // PTR
    q.extend_from_slice(&0x8001u16.to_be_bytes()); // IN + unicast-response (QU)
    q
}

fn query_packet() -> Vec<u8> {
    let mut p = vec![0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0];
    p.extend(question(SECURE));
    p.extend(question(PLAIN));
    p
}

fn u16_at(b: &[u8], i: usize) -> Option<usize> {
    Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]) as usize)
}

/// Reads a possibly compressed DNS name; returns it with the offset just past it.
/// Rejects reserved/invalid label types (0x40, 0x80) and pointer loops.
fn read_name(b: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut end = None;
    for _ in 0..32 {
        let len = *b.get(pos)? as usize;
        if len == 0 {
            return Some((out, end.unwrap_or(pos + 1)));
        }
        match len & 0xC0 {
            0xC0 => {
                let lo = *b.get(pos + 1)? as usize;
                let ptr = ((len & 0x3F) << 8) | lo;
                if ptr >= b.len() {
                    return None;
                }
                end.get_or_insert(pos + 2);
                pos = ptr;
            }
            0x00 => {
                let label = b.get(pos + 1..pos + 1 + len)?;
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(&String::from_utf8_lossy(label));
                pos += 1 + len;
            }
            // Reserved DNS label types (0x40 / 0x80) are invalid here
            _ => return None,
        }
    }
    None
}

/// Strips `._philipstv_s_rpc._tcp.local` or `._philipstv_rpc._tcp.local` case-insensitively.
/// Returns `Some((secure, instance_label))` only if the name actually belongs to a Philips service.
fn strip_service_suffix(name: &str) -> Option<(bool, String)> {
    let lower = name.to_ascii_lowercase();
    for (suffix, secure) in [(format!(".{SECURE}"), true), (format!(".{PLAIN}"), false)] {
        if lower.ends_with(&suffix) {
            let cut = name.len() - suffix.len();
            let label = &name[..cut];
            if !label.is_empty() {
                return Some((secure, label.to_owned()));
            }
        }
    }
    None
}

#[derive(Default, Debug, PartialEq, Eq)]
struct ParsedPacket {
    /// (secure, instance_label)
    ptrs: Vec<(bool, String)>,
    /// (secure, instance_label, port, target_host_lower)
    srvs: Vec<(bool, String, u16, String)>,
    /// (host_lower, ipv4)
    a_records: Vec<(String, Ipv4Addr)>,
}

/// Parses Philips PTR, Philips SRV, and A records from an mDNS response packet.
fn parse(b: &[u8]) -> ParsedPacket {
    let mut pkt = ParsedPacket::default();
    let (Some(qd), Some(an), Some(ns), Some(ar)) =
        (u16_at(b, 4), u16_at(b, 6), u16_at(b, 8), u16_at(b, 10))
    else {
        return pkt;
    };
    let mut pos = 12;
    for _ in 0..qd {
        let Some((_, p)) = read_name(b, pos) else {
            return pkt;
        };
        pos = p.saturating_add(4);
    }
    for _ in 0..an + ns + ar {
        let Some((owner, p)) = read_name(b, pos) else {
            break;
        };
        let (Some(rtype), Some(rdlen)) = (u16_at(b, p), u16_at(b, p + 8)) else {
            break;
        };
        let data = p + 10;
        if data.saturating_add(rdlen) > b.len() {
            break;
        }
        match rtype {
            // PTR
            12 => {
                let secure_owner = owner.eq_ignore_ascii_case(SECURE);
                let plain_owner = owner.eq_ignore_ascii_case(PLAIN);
                if secure_owner || plain_owner {
                    if let Some((target, _)) = read_name(b, data) {
                        let label = strip_service_suffix(&target)
                            .map(|(_, l)| l)
                            .unwrap_or(target);
                        if !label.is_empty() {
                            pkt.ptrs.push((secure_owner, label));
                        }
                    }
                }
            }
            // SRV (only Philips service instances; ignore unrelated LAN SRVs)
            33 if rdlen >= 6 => {
                if let Some((secure, label)) = strip_service_suffix(&owner) {
                    if let (Some(port), Some((target_host, _))) =
                        (u16_at(b, data + 4), read_name(b, data + 6))
                    {
                        pkt.srvs.push((
                            secure,
                            label,
                            port as u16,
                            target_host.to_ascii_lowercase(),
                        ));
                    }
                }
            }
            // A
            1 if rdlen == 4 => {
                let ip = Ipv4Addr::new(b[data], b[data + 1], b[data + 2], b[data + 3]);
                pkt.a_records.push((owner.to_ascii_lowercase(), ip));
            }
            _ => {}
        }
        pos = data + rdlen;
    }
    pkt
}

#[derive(Default)]
struct MdnsCollector {
    /// (secure, instance_label, sender_ip)
    ptrs: Vec<(bool, String, Ipv4Addr)>,
    /// (secure, label_lower) -> (port, target_host_lower)
    srvs: HashMap<(bool, String), (u16, String)>,
    /// host_lower -> ipv4
    a_records: HashMap<String, Ipv4Addr>,
}

impl MdnsCollector {
    fn ingest(&mut self, pkt: ParsedPacket, from: Ipv4Addr) {
        for (secure, label) in pkt.ptrs {
            self.ptrs.push((secure, label, from));
        }
        for (secure, label, port, target) in pkt.srvs {
            self.srvs
                .insert((secure, label.to_ascii_lowercase()), (port, target));
        }
        for (host, ip) in pkt.a_records {
            self.a_records.insert(host, ip);
        }
    }

    fn resolve(&self) -> Vec<Found> {
        let mut out: Vec<Found> = Vec::new();
        for (secure, model, from_ip) in &self.ptrs {
            let key = (*secure, model.to_ascii_lowercase());
            let (port, ip) = match self.srvs.get(&key) {
                Some((port, target)) => {
                    let ip = self.a_records.get(target).copied().unwrap_or(*from_ip);
                    (*port, ip)
                }
                None => (if *secure { 1926 } else { 1925 }, *from_ip),
            };
            let ip_str = ip.to_string();
            if out.iter().any(|f| f.ip == ip_str && f.secure == *secure) {
                continue;
            }
            out.push(Found {
                ip: ip_str,
                port,
                secure: *secure,
                model: model.clone(),
                name: String::new(),
            });
        }
        // If the same IP advertised both secure and plain, prefer secure (avoid duplicate entries).
        let secure_ips: Vec<String> = out
            .iter()
            .filter(|f| f.secure)
            .map(|f| f.ip.clone())
            .collect();
        out.retain(|f| f.secure || !secure_ips.contains(&f.ip));
        out
    }
}

fn probe_client() -> Option<Client> {
    Client::builder()
        .danger_accept_invalid_certs(true)
        .timeout(Duration::from_secs(2))
        .build()
        .ok()
}

/// Queries `/6/system` using a shared HTTP client.
/// Returns `Some((name, model))` if the endpoint looks like a JointSpace v6 TV.
fn probe_system(client: &Client, ip: &str, port: u16, secure: bool) -> Option<(String, String)> {
    let scheme = if secure { "https" } else { "http" };
    let resp = client
        .get(format!("{scheme}://{ip}:{port}/6/system"))
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: serde_json::Value = resp.json().ok()?;
    let obj = v.as_object()?;
    // Confirm it looks like a JointSpace system payload rather than an arbitrary HTTP server
    if !obj.contains_key("name") && !obj.contains_key("model") && !obj.contains_key("api_version") {
        return None;
    }
    let name = v["name"].as_str().unwrap_or_default().to_owned();
    let model = v["model"].as_str().unwrap_or_default().to_owned();
    Some((name, model))
}

/// Auto-detects whether a manually entered host is a secure (:1926) or plain (:1925) Philips TV.
pub fn probe_host(host: &str) -> Option<Found> {
    let client = probe_client()?;
    for (port, secure) in [(1926u16, true), (1925u16, false)] {
        if let Some((name, model)) = probe_system(&client, host, port, secure) {
            return Some(Found {
                ip: host.to_owned(),
                port,
                secure,
                model: if model.is_empty() {
                    name.clone()
                } else {
                    model
                },
                name,
            });
        }
    }
    None
}

/// Blocks for up to `wait` (returning early once TVs respond), falling back to a subnet sweep.
/// Call from a worker thread.
pub fn scan(wait: Duration) -> Result<Vec<Found>, String> {
    // Bind to the LAN adapter's address so the query leaves on the right interface.
    let lan_ip = local_ip();
    let bind = lan_ip
        .map(|ip| format!("{ip}:0"))
        .unwrap_or_else(|| "0.0.0.0:0".into());
    let sock = UdpSocket::bind(&bind).map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(Duration::from_millis(200)))
        .map_err(|e| e.to_string())?;
    let _ = sock.set_multicast_ttl_v4(255);
    let dest = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)), 5353);
    let q = query_packet();

    let mut collector = MdnsCollector::default();
    let start = Instant::now();
    let mut first_hit: Option<Instant> = None;
    let mut sent = 0u64;
    let mut buf = [0u8; 4096];

    while start.elapsed() < wait {
        // Return early once we've found at least one TV and waited 600ms for any siblings
        if let Some(t) = first_hit {
            if t.elapsed() >= Duration::from_millis(600) {
                break;
            }
        }
        // Repeat the query: first packets are often lost while Wi-Fi wakes up
        if sent < 3 && start.elapsed() >= Duration::from_millis(sent * 650) {
            sock.send_to(&q, dest)
                .map_err(|e| format!("mDNS send failed: {e}"))?;
            sent += 1;
        }
        let Ok((n, from)) = sock.recv_from(&mut buf) else {
            continue;
        };
        let IpAddr::V4(ip) = from.ip() else { continue };
        let pkt = parse(&buf[..n]);
        if !pkt.ptrs.is_empty() && first_hit.is_none() {
            first_hit = Some(Instant::now());
        }
        collector.ingest(pkt, ip);
    }

    let mut out = collector.resolve();
    if let Some(client) = probe_client() {
        for f in &mut out {
            if let Some((name, model)) = probe_system(&client, &f.ip, f.port, f.secure) {
                f.name = name;
                if f.model.is_empty() {
                    f.model = model;
                }
            }
        }
    }

    if out.is_empty() {
        // Some routers/firewalls drop multicast or responders ignore QU: probe the subnet directly.
        match lan_ip {
            Some(ip) => {
                let o = ip.octets();
                out = sweep([o[0], o[1], o[2]]);
                if out.is_empty() {
                    return Err(format!(
                        "No TV found on {}.{}.{}.x. Is the TV on and on this Wi-Fi?",
                        o[0], o[1], o[2]
                    ));
                }
            }
            None => return Err("No network connection found on this device.".into()),
        }
    }
    Ok(out)
}

/// The address of the interface that routes to the LAN (no packet is sent).
pub(crate) fn local_ip() -> Option<Ipv4Addr> {
    // Prefer RFC1918 LAN targets; only return a private LAN address if available,
    // otherwise fall back to whatever non-loopback address routes to 8.8.8.8.
    let mut fallback = None;
    for probe in [
        "192.168.1.1:80",
        "192.168.0.1:80",
        "10.0.0.1:80",
        "172.16.0.1:80",
        "8.8.8.8:80",
    ] {
        let Ok(s) = UdpSocket::bind("0.0.0.0:0") else {
            continue;
        };
        if s.connect(probe).is_err() {
            continue;
        }
        if let Ok(SocketAddr::V4(a)) = s.local_addr() {
            let ip = *a.ip();
            if ip.is_unspecified() || ip.is_loopback() {
                continue;
            }
            if ip.is_private() {
                return Some(ip);
            }
            fallback.get_or_insert(ip);
        }
    }
    fallback
}

/// Directed broadcast address for a `/24` LAN containing `ip`.
pub(crate) fn subnet_broadcast(ip: Ipv4Addr) -> Ipv4Addr {
    let o = ip.octets();
    Ipv4Addr::new(o[0], o[1], o[2], 255)
}

/// TCP-probe x.x.x.1-254 on the JointSpace ports, then confirm with `/6/system`.
pub fn sweep(prefix: [u8; 3]) -> Vec<Found> {
    let hits: Arc<Mutex<Vec<(String, u16)>>> = Arc::new(Mutex::new(Vec::new()));
    let next = Arc::new(Mutex::new(1u16));
    let workers: Vec<_> = (0..16)
        .map(|_| {
            let (hits, next) = (hits.clone(), next.clone());
            thread::spawn(move || loop {
                let host = {
                    let mut n = next.lock().unwrap_or_else(|e| e.into_inner());
                    if *n > 254 {
                        return;
                    }
                    *n += 1;
                    *n - 1
                };
                let ip = Ipv4Addr::new(prefix[0], prefix[1], prefix[2], host as u8);
                for port in [1926u16, 1925] {
                    if TcpStream::connect_timeout(
                        &SocketAddr::new(IpAddr::V4(ip), port),
                        Duration::from_millis(350),
                    )
                    .is_ok()
                    {
                        hits.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((ip.to_string(), port));
                    }
                }
            })
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }

    let Some(client) = probe_client() else {
        return Vec::new();
    };
    let mut candidates = hits.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // Check 1926 (secure) before 1925 (plain) so we only skip 1925 if 1926 actually confirmed a TV.
    candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut out: Vec<Found> = Vec::new();
    for (ip, port) in candidates {
        let secure = port == 1926;
        if !secure && out.iter().any(|f| f.ip == ip && f.secure) {
            continue;
        }
        if let Some((name, model)) = probe_system(&client, &ip, port, secure) {
            out.push(Found {
                ip,
                port,
                secure,
                model: if model.is_empty() {
                    name.clone()
                } else {
                    model
                },
                name,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_name(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for label in name.split('.') {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out
    }

    fn rr(owner: &str, rtype: u16, rdata: &[u8]) -> Vec<u8> {
        let mut out = encode_name(owner);
        out.extend_from_slice(&rtype.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes()); // IN
        out.extend_from_slice(&120u32.to_be_bytes()); // TTL
        out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        out.extend_from_slice(rdata);
        out
    }

    fn mdns_packet(records: &[Vec<u8>]) -> Vec<u8> {
        let mut pkt = vec![0, 0, 0x84, 0, 0, 0]; // flags=response, qd=0
        pkt.extend_from_slice(&(records.len() as u16).to_be_bytes()); // an
        pkt.extend_from_slice(&[0, 0, 0, 0]); // ns=0, ar=0
        for r in records {
            pkt.extend_from_slice(r);
        }
        pkt
    }

    #[test]
    fn read_name_handles_compression_and_rejects_bad_labels() {
        // Plain + pointer
        let mut buf = encode_name("tv.local");
        let ptr_pos = buf.len();
        buf.extend_from_slice(&[3, b'a', b'p', b'p', 0xC0, 0x00]);
        assert_eq!(
            read_name(&buf, ptr_pos),
            Some(("app.tv.local".into(), ptr_pos + 6))
        );

        // Pointer loop must terminate with None
        let loop_buf = [0xC0, 0x00];
        assert_eq!(read_name(&loop_buf, 0), None);

        // Reserved label type 0x40 / 0x80 must be rejected
        let bad_40 = [0x41, b'a', 0x00];
        let bad_80 = [0x81, b'a', 0x00];
        assert_eq!(read_name(&bad_40, 0), None);
        assert_eq!(read_name(&bad_80, 0), None);
    }

    #[test]
    fn strip_service_suffix_is_case_insensitive_and_strict() {
        assert_eq!(
            strip_service_suffix("6_50PUS7304/12._PHILIPSTV_S_RPC._TCP.LOCAL"),
            Some((true, "6_50PUS7304/12".into()))
        );
        assert_eq!(
            strip_service_suffix("6_43PUS7506._philipstv_rpc._tcp.local"),
            Some((false, "6_43PUS7506".into()))
        );
        assert_eq!(strip_service_suffix("LivingRoom._airplay._tcp.local"), None);
        assert_eq!(strip_service_suffix("._philipstv_rpc._tcp.local"), None);
    }

    #[test]
    fn parse_and_collect_across_packets_ignores_unrelated_srv() {
        // Packet 1: PTR for TV1 (mixed case) + unrelated AirPlay SRV
        let ptr_rdata = encode_name("6_50PUS7304._PHILIPSTV_S_RPC._TCP.LOCAL");
        let mut airplay_srv = vec![0, 0, 0, 0, 0x1B, 0x58]; // port 7000
        airplay_srv.extend(encode_name("appletv.local"));
        let p1 = mdns_packet(&[
            rr("_PHILIPSTV_S_RPC._TCP.LOCAL", 12, &ptr_rdata),
            rr("AppleTV._airplay._tcp.local", 33, &airplay_srv),
        ]);

        // Packet 2: Philips SRV (custom port 1999) + A record pointing to real TV IP
        let mut tv_srv = vec![0, 0, 0, 0];
        tv_srv.extend_from_slice(&1999u16.to_be_bytes());
        tv_srv.extend(encode_name("philips-tv.local"));
        let p2 = mdns_packet(&[
            rr("6_50PUS7304._philipstv_s_rpc._tcp.local", 33, &tv_srv),
            rr("PHILIPS-TV.LOCAL", 1, &[192, 0, 2, 10]),
        ]);

        let parsed1 = parse(&p1);
        assert!(
            parsed1.srvs.is_empty(),
            "unrelated AirPlay SRV must be ignored"
        );
        let parsed2 = parse(&p2);

        let mut col = MdnsCollector::default();
        // Pretend packet came from a proxy IP 192.0.2.1; A record should win!
        col.ingest(parsed1, Ipv4Addr::new(192, 0, 2, 1));
        col.ingest(parsed2, Ipv4Addr::new(192, 0, 2, 1));

        let found = col.resolve();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].ip, "192.0.2.10");
        assert_eq!(found[0].port, 1999);
        assert!(found[0].secure);
        assert_eq!(found[0].model, "6_50PUS7304");
    }

    /// Live scan of the LAN: `cargo test --lib -- --ignored --nocapture scan_lan`
    #[test]
    #[ignore]
    fn sweep_lan() {
        for f in super::sweep([192, 168, 1]) {
            println!("{f:?} compatible={}", f.compatible());
        }
    }

    #[test]
    #[ignore]
    fn scan_lan() {
        let r = super::scan(std::time::Duration::from_secs(4)).unwrap();
        for f in &r {
            println!("{f:?} compatible={}", f.compatible());
        }
    }
}
