use std::collections::hash_map::RandomState;
use std::collections::VecDeque;
use std::hash::{BuildHasher, Hasher};
use std::io::{Cursor, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use digest_auth::{AuthContext, HttpMethod, WwwAuthenticateHeader};
use hmac::{Hmac, Mac};
use image::{DynamicImage, ImageReader, Limits};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::Sha1;

use crate::discover;

/// Well-known JointSpace pairing secret (same on all Philips Android TVs).
const PAIR_SECRET_B64: &str =
    "ZmVay1EQVFOaZhwQ4Kv81ypLAZNczV9sG4KkseXWn1NEk6cXmPKO/MCa9sryslvLCFMnNe4Z4CPXztoowvhHvA==";

/// Resource limits & backpressure caps.
const MAX_PENDING_CMDS: usize = 16;
const MAX_HTTP_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_ICON_FILE_BYTES: usize = 512 * 1024;
const MAX_ICON_CACHE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ICONS_QUEUED: usize = 128;
const MAX_ICON_DIM: u32 = 192;
const MAX_ICON_DECODE_DIM: u32 = 2048;
const MAX_ICON_DECODE_ALLOC: u64 = 16 * 1024 * 1024;
const STALE_INTERACTIVE_CMD: Duration = Duration::from_millis(2500);

fn default_port() -> u16 {
    1926
}

fn default_secure() -> bool {
    true
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// `true` = HTTPS + digest auth (JointSpace Android TV, :1926).
    /// `false` = plain HTTP, no auth (JointSpace Smart TV, :1925).
    #[serde(default = "default_secure")]
    pub secure: bool,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub mac: String,
}

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

#[cfg(target_os = "android")]
/// Android passes its private files dir; desktop falls back to ~/.config/tvremote.
pub fn set_data_dir(p: PathBuf) {
    let _ = DATA_DIR.set(p);
}

pub(crate) fn app_data_dir() -> PathBuf {
    data_dir()
}

fn data_dir() -> PathBuf {
    DATA_DIR.get().cloned().unwrap_or_else(|| {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".config"))
            })
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("tvremote")
    })
}

fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

fn favorites_path() -> PathBuf {
    data_dir().join("favorites.json")
}

/// User-selected Top 3 Quick Apps, persisted in `favorites.json`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Favorites {
    /// Ordered list of pinned app IDs (or labels).
    pub apps: Vec<String>,
}

const DEFAULT_FAVS: &[&str] = &[
    "Netflix",
    "YouTube",
    "Prime Video",
    "VLC",
    "Nova Video Player",
    "Media",
];

impl Favorites {
    pub fn load() -> Option<Self> {
        serde_json::from_str(&std::fs::read_to_string(favorites_path()).ok()?).ok()
    }

    pub fn save(&self) -> Result<(), String> {
        let dir = data_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let s = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let path = dir.join("favorites.json");
        let tmp = dir.join("favorites.json.tmp");
        write_private(&tmp, s.as_bytes()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })
    }
}

/// Resolves the up-to-`limit` Quick Apps shown on the Main tab.
/// Uses the user's saved picks if present; otherwise falls back to common defaults + installed apps.
pub fn resolve_quick_apps(apps: &[App], saved: Option<&Favorites>, limit: usize) -> Vec<App> {
    if let Some(favs) = saved {
        return favs
            .apps
            .iter()
            .filter_map(|key| {
                apps.iter()
                    .find(|a| {
                        (!a.id.is_empty() && a.id == *key) || a.label.eq_ignore_ascii_case(key)
                    })
                    .cloned()
            })
            .take(limit)
            .collect();
    }
    let mut out: Vec<App> = DEFAULT_FAVS
        .iter()
        .filter_map(|name| {
            apps.iter()
                .find(|a| a.label.eq_ignore_ascii_case(name))
                .cloned()
        })
        .take(limit)
        .collect();
    for a in apps {
        if out.len() >= limit {
            break;
        }
        if !out.iter().any(|x| x.id == a.id && x.label == a.label) {
            out.push(a.clone());
        }
    }
    out
}

impl Config {
    pub fn load() -> Option<Self> {
        serde_json::from_str(&std::fs::read_to_string(config_path()).ok()?).ok()
    }

    /// Writes config atomically (write temp + rename) with `0600` permissions on Unix.
    pub fn save(&self) -> Result<(), String> {
        let dir = data_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let s = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let path = dir.join("config.json");
        let tmp = dir.join("config.json.tmp");
        write_private(&tmp, s.as_bytes()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })
    }
}

#[cfg(unix)]
fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

#[cfg(not(unix))]
fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, data)
}

/// Validates a user-entered IPv4 address or hostname before interpolating into URLs.
pub fn validate_host(host: &str) -> Result<String, String> {
    let h = host.trim();
    if h.is_empty() {
        return Err("TV address is empty".into());
    }
    if h.len() > 253
        || h.starts_with('.')
        || h.ends_with('.')
        || h.contains("..")
        || !h
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err(format!("invalid TV address: {h}"));
    }
    Ok(h.to_owned())
}

fn percent_encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn random_id() -> String {
    // 16 hex chars from std's randomly-seeded hasher (paired with OS entropy)
    let a = RandomState::new().build_hasher().finish();
    let b = RandomState::new().build_hasher().finish();
    format!("{:08x}{:08x}", a as u32, b as u32)
}

#[derive(Clone)]
pub struct PairSession {
    host: String,
    port: u16,
    device: Value,
    device_id: String,
    auth_key: String,
    timestamp: u64,
}

fn tv_http() -> Result<Client, String> {
    Client::builder()
        .danger_accept_invalid_certs(true)
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| format!("http client: {e}"))
}

/// Reads at most `limit` bytes from `reader`, returning an error if the payload exceeds `limit`.
pub(crate) fn read_bounded<R: Read>(reader: R, limit: usize) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    let mut limited = reader.take((limit as u64).saturating_add(1));
    limited
        .read_to_end(&mut buf)
        .map_err(|e| format!("read failed: {e}"))?;
    if buf.len() > limit {
        return Err(format!("response exceeded {limit} byte limit"));
    }
    Ok(buf)
}

/// Decodes an image from memory while enforcing header dimension and allocation limits
/// **before** the decoder allocates a full pixel buffer.
pub(crate) fn decode_bounded_image(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
    max_alloc: u64,
) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("image format error: {e}"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_width);
    limits.max_image_height = Some(max_height);
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|e| format!("image decode rejected: {e}"))
}

/// Evicts oldest cached icon files under `root` when total disk usage exceeds `max_bytes`.
/// Trims down to 75% of `max_bytes` so eviction does not thrash on every write.
pub(crate) fn prune_icon_cache(root: &Path, max_bytes: u64) {
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    let Ok(hosts) = std::fs::read_dir(root) else {
        return;
    };
    for host_entry in hosts.flatten() {
        let p = host_entry.path();
        if p.is_dir() {
            if let Ok(files) = std::fs::read_dir(&p) {
                for f in files.flatten() {
                    if let Ok(meta) = f.metadata() {
                        if meta.is_file() {
                            let len = meta.len();
                            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                            total = total.saturating_add(len);
                            entries.push((f.path(), len, mtime));
                        }
                    }
                }
            }
        } else if let Ok(meta) = host_entry.metadata() {
            if meta.is_file() {
                let len = meta.len();
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                total = total.saturating_add(len);
                entries.push((p, len, mtime));
            }
        }
    }
    if total <= max_bytes {
        return;
    }
    let target = (max_bytes * 3) / 4;
    entries.sort_by_key(|(_, _, mtime)| *mtime);
    for (path, len, _) in entries {
        if total <= target {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

fn pair_signature(timestamp: u64, pin: &str) -> Result<String, String> {
    let secret = base64::engine::general_purpose::STANDARD
        .decode(PAIR_SECRET_B64)
        .map_err(|e| e.to_string())?;
    let mut mac_h = Hmac::<Sha1>::new_from_slice(&secret).map_err(|e| e.to_string())?;
    mac_h.update(format!("{timestamp}{pin}").as_bytes());
    Ok(base64::engine::general_purpose::STANDARD.encode(mac_h.finalize().into_bytes()))
}

/// Step 1 (secure TVs, :1926): make the TV display a PIN.
pub fn pair_request(host: &str, port: u16) -> Result<PairSession, String> {
    let host = validate_host(host)?;
    let device_id = random_id();
    let device = json!({
        "device_name": "tvremote", "device_os": "Android", "app_name": "TvRemote",
        "type": "native", "app_id": "app.id", "id": device_id,
    });
    let resp: Value = tv_http()?
        .post(format!("https://{host}:{port}/6/pair/request"))
        .json(&json!({ "scope": ["read", "write", "control"], "device": device }))
        .send()
        .map_err(|e| {
            if e.is_timeout() || e.is_connect() {
                "Can't reach TV (is it on and on this Wi-Fi?)".to_owned()
            } else {
                format!("can't reach TV: {e}")
            }
        })?
        .json()
        .map_err(|e| format!("unexpected reply: {e}"))?;
    let auth_key = resp["auth_key"]
        .as_str()
        .ok_or_else(|| format!("no auth_key in {resp}"))?
        .to_owned();
    let timestamp = resp["timestamp"].as_u64().ok_or("no timestamp")?;
    Ok(PairSession {
        host,
        port,
        device,
        device_id,
        auth_key,
        timestamp,
    })
}

/// Step 2 (secure TVs): confirm with the PIN (must happen within ~60s of step 1).
pub fn pair_grant(s: &PairSession, pin: &str, fallback_mac: &str) -> Result<Config, String> {
    let signature = pair_signature(s.timestamp, pin)?;
    let mut api = Api::new(&s.host, s.port, true, &s.device_id, &s.auth_key)?;
    let (code, body) = api
        .post(
            "pair/grant",
            json!({
                "auth": { "auth_AppId": "1", "pin": pin, "auth_timestamp": s.timestamp, "auth_signature": signature },
                "device": s.device,
            }),
        )
        .map_err(|e| e.into_message())?;
    if code == 200 && body.contains("Pairing completed") {
        let mac = fetch_mac(&mut api).unwrap_or_else(|| fallback_mac.to_owned());
        Ok(Config {
            host: s.host.clone(),
            port: s.port,
            secure: true,
            user: s.device_id.clone(),
            password: s.auth_key.clone(),
            mac,
        })
    } else {
        Err(format!("pairing failed ({code}): wrong PIN or expired?"))
    }
}

/// Connects directly to a plain-HTTP JointSpace TV (:1925, no PIN pairing needed).
pub fn connect_plain(host: &str, port: u16, fallback_mac: &str) -> Result<Config, String> {
    let host = validate_host(host)?;
    let mut api = Api::new(&host, port, false, "", "")?;
    let (code, _) = api.get("system").map_err(|e| e.into_message())?;
    if code != 200 {
        return Err(format!("TV returned HTTP {code} on port {port}"));
    }
    let mac = fetch_mac(&mut api).unwrap_or_else(|| fallback_mac.to_owned());
    Ok(Config {
        host,
        port,
        secure: false,
        user: String::new(),
        password: String::new(),
        mac,
    })
}

/// The TV reports its own adapters; prefer one with Wake-on-LAN enabled.
fn fetch_mac(api: &mut Api) -> Option<String> {
    let (200, body) = api.get("network/devices").ok()? else {
        return None;
    };
    let v: Value = serde_json::from_str(&body).ok()?;
    let devs = v.as_array()?;
    let pick = devs
        .iter()
        .find(|d| d["wake-on-lan"] == "Enabled")
        .or_else(|| devs.first())?;
    pick["mac"].as_str().map(str::to_owned)
}

pub enum Cmd {
    Key(String),
    Wake,
    /// "OFF", "FOLLOW_VIDEO", "FOLLOW_AUDIO", or "FOLLOW_COLOR"
    AmbiStyle(&'static str),
    LoadAmbiStyle,
    LoadScreenState,
    SetScreen(bool),
    LoadApps {
        refresh_icons: bool,
    },
    Launch(Value),
    LoadVolume,
    SetVolume(u32),
    SetMuted(bool),
}

#[derive(Clone)]
pub struct App {
    pub label: String,
    pub id: String,
    pub intent: Value,
    pub icon: Option<egui::TextureHandle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeState {
    pub current: u32,
    pub min: u32,
    pub max: u32,
    pub muted: bool,
}

pub struct Shared {
    /// Human-readable status of the last action (shown in the UI!)
    pub status: String,
    /// Whether the last action succeeded
    pub status_ok: bool,
    /// Network reachability of the TV: `None` until first network call completes
    pub connected: Option<bool>,
    pub apps: Vec<App>,
    /// Incremented whenever `apps` or an icon changes so the UI can avoid per-frame clones
    pub apps_ver: u64,
    /// `false` if TV returned 403/404 for `/6/applications` (e.g. non-Android Smart TVs)
    pub apps_supported: bool,
    /// `false` if TV returned 404 for Ambilight configuration
    pub ambilight_supported: bool,
    /// Current Ambilight styleName reported by TV ("OFF", "FOLLOW_VIDEO", "FOLLOW_AUDIO", "FOLLOW_COLOR")
    pub ambi_style: Option<String>,
    /// `false` if TV returned 404 for `/6/screenstate`
    pub screen_supported: bool,
    /// `Some(true)` = screen on, `Some(false)` = screen off (audio-only mode)
    pub screen_on: Option<bool>,
    pub volume: Option<VolumeState>,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            status: String::new(),
            status_ok: true,
            connected: None,
            apps: Vec::new(),
            apps_ver: 0,
            apps_supported: true,
            ambilight_supported: true,
            ambi_style: None,
            screen_supported: true,
            screen_on: None,
            volume: None,
        }
    }
}

enum ApiError {
    Unreachable(String),
    Auth(String),
    Other(String),
}

impl ApiError {
    fn is_disconnect(&self) -> bool {
        matches!(self, ApiError::Unreachable(_) | ApiError::Auth(_))
    }

    fn into_message(self) -> String {
        match self {
            ApiError::Unreachable(s) | ApiError::Auth(s) | ApiError::Other(s) => s,
        }
    }
}

/// JointSpace v6 client: supports both HTTPS+digest (:1926) and plain HTTP (:1925).
struct Api {
    http: Client,
    base: String,
    secure: bool,
    user: String,
    pass: String,
    prompt: Option<WwwAuthenticateHeader>,
}

impl Api {
    fn new(host: &str, port: u16, secure: bool, user: &str, pass: &str) -> Result<Self, String> {
        let scheme = if secure { "https" } else { "http" };
        Ok(Self {
            http: tv_http()?,
            base: format!("{scheme}://{host}:{port}"),
            secure,
            user: user.to_owned(),
            pass: pass.to_owned(),
            prompt: None,
        })
    }

    fn get(&mut self, path: &str) -> Result<(u16, String), ApiError> {
        self.call(false, path, None)
            .map(|(c, b)| (c, String::from_utf8_lossy(&b).into_owned()))
    }

    fn get_bytes(&mut self, path: &str) -> Result<(u16, Vec<u8>), ApiError> {
        self.call(false, path, None)
    }

    fn post(&mut self, path: &str, body: Value) -> Result<(u16, String), ApiError> {
        self.call(true, path, Some(body))
            .map(|(c, b)| (c, String::from_utf8_lossy(&b).into_owned()))
    }

    /// Reuses the last digest challenge (nonce count increments); on a 401
    /// it grabs the fresh challenge and retries once. Plain-HTTP TVs skip auth entirely.
    fn call(
        &mut self,
        post: bool,
        path: &str,
        body: Option<Value>,
    ) -> Result<(u16, Vec<u8>), ApiError> {
        let uri = format!("/6/{path}");
        let url = format!("{}{}", self.base, uri);
        let attempts = if self.secure { 2 } else { 1 };
        for _ in 0..attempts {
            let mut rb = if post {
                self.http.post(&url)
            } else {
                self.http.get(&url)
            };
            if let Some(b) = &body {
                rb = rb.json(b);
            }
            if self.secure {
                if let Some(p) = &mut self.prompt {
                    let method = if post {
                        HttpMethod::POST
                    } else {
                        HttpMethod::GET
                    };
                    let ctx = AuthContext::new_with_method(
                        &self.user,
                        &self.pass,
                        &uri,
                        None::<&[u8]>,
                        method,
                    );
                    let hdr = p.respond(&ctx).map_err(|e| {
                        self.prompt = None;
                        ApiError::Other(e.to_string())
                    })?;
                    rb = rb.header("Authorization", hdr.to_string());
                }
            }
            let resp = rb.send().map_err(|e| {
                if e.is_timeout() || e.is_connect() {
                    ApiError::Unreachable("TV not responding (is it on?)".into())
                } else {
                    ApiError::Other(e.to_string())
                }
            })?;
            let status = resp.status().as_u16();
            if status == 401 && self.secure {
                let challenge = resp
                    .headers()
                    .get("www-authenticate")
                    .and_then(|h| h.to_str().ok())
                    .map(str::to_owned);
                match challenge {
                    Some(c) => match digest_auth::parse(&c) {
                        Ok(parsed) => {
                            self.prompt = Some(parsed);
                            continue;
                        }
                        Err(e) => {
                            self.prompt = None;
                            return Err(ApiError::Auth(format!("bad auth challenge: {e}")));
                        }
                    },
                    None => {
                        self.prompt = None;
                        return Err(ApiError::Auth(
                            "401 Unauthorized (missing challenge)".into(),
                        ));
                    }
                }
            }
            let body = read_bounded(resp, MAX_HTTP_BODY_BYTES).map_err(ApiError::Other)?;
            return Ok((status, body));
        }
        self.prompt = None;
        Err(ApiError::Auth("401 Unauthorized (bad credentials?)".into()))
    }
}

/// Builds a 102-byte Wake-on-LAN magic packet (6×0xFF + 16×MAC).
fn build_wol_packet(mac: &str) -> Result<[u8; 102], String> {
    if mac.trim().is_empty() {
        return Err("no MAC saved (re-pair TV while it is on to detect it)".into());
    }
    let hex: String = mac.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 12 {
        return Err(format!("bad MAC: {mac}"));
    }
    let mut mac_bytes = [0u8; 6];
    for i in 0..6 {
        mac_bytes[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|e| e.to_string())?;
    }
    let mut packet = [0u8; 102];
    packet[..6].fill(0xFF);
    for i in 0..16 {
        let start = 6 + i * 6;
        packet[start..start + 6].copy_from_slice(&mac_bytes);
    }
    Ok(packet)
}

fn wake(mac: &str) -> Result<(), String> {
    let packet = build_wol_packet(mac)?;
    let lan = discover::local_ip();
    let bind = lan
        .map(|ip| format!("{ip}:0"))
        .unwrap_or_else(|| "0.0.0.0:0".into());
    let sock = UdpSocket::bind(&bind)
        .or_else(|_| UdpSocket::bind("0.0.0.0:0"))
        .map_err(|e| e.to_string())?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;

    let mut targets = vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), 9)];
    if let Some(ip) = lan {
        targets.push(SocketAddr::new(
            IpAddr::V4(discover::subnet_broadcast(ip)),
            9,
        ));
    }

    let mut sent_any = false;
    let mut last_err = None;
    for _ in 0..3 {
        for &dest in &targets {
            match sock.send_to(&packet, dest) {
                Ok(_) => sent_any = true,
                Err(e) => last_err = Some(e),
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    if sent_any {
        Ok(())
    } else {
        Err(last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "failed to send wake packet".into()))
    }
}

struct Outcome {
    msg: String,
    ok: bool,
    /// `Some(true)` = TV responded; `Some(false)` = network/auth failure; `None` = local-only command
    connection: Option<bool>,
}

fn report(label: &str, r: Result<(u16, String), ApiError>) -> Outcome {
    match r {
        Ok((code, _)) if code < 400 => Outcome {
            msg: label.to_owned(),
            ok: true,
            connection: Some(true),
        },
        Ok((code, _)) => Outcome {
            msg: format!("{label}: HTTP {code}"),
            ok: false,
            // TV actually replied with an HTTP status, so the connection itself is alive.
            connection: Some(true),
        },
        Err(e) => {
            let conn = if e.is_disconnect() { Some(false) } else { None };
            Outcome {
                msg: format!("{label}: {}", e.into_message()),
                ok: false,
                connection: conn,
            }
        }
    }
}

/// Sets the Ambilight style and reads it back, retrying: the TV can lag behind
/// or ignore the first request, which used to need several taps to turn off.
fn set_ambi_style(api: &mut Api, style: &str, shared: &Mutex<Shared>) -> Outcome {
    let body = match style {
        "OFF" => json!({ "styleName": "OFF", "isExpert": false }),
        "FOLLOW_AUDIO" => json!({
            "styleName": "FOLLOW_AUDIO",
            "isExpert": false,
            "menuSetting": "ENERGY_ADAPTIVE_BRIGHTNESS"
        }),
        "Lounge light" => json!({
            "styleName": "Lounge light",
            "isExpert": true,
            "algorithm": "MANUAL_HUE",
            "colorSettings": {
                "color": { "hue": 20, "saturation": 200, "brightness": 255 },
                "colorDelta": { "hue": 0, "saturation": 0, "brightness": 0 },
                "speed": 128
            }
        }),
        _ => json!({ "styleName": style, "isExpert": false, "menuSetting": "STANDARD" }),
    };
    let nice_name = match style {
        "OFF" => "Ambilight off",
        "FOLLOW_VIDEO" => "Ambilight video",
        "FOLLOW_AUDIO" => "Ambilight audio",
        "Lounge light" => "Ambilight lounge",
        _ => "Ambilight",
    };
    for attempt in 0..4 {
        match api.post("ambilight/currentconfiguration", body.clone()) {
            Ok((c, _)) if c < 400 => {}
            Ok((404, _)) => {
                lock(shared).ambilight_supported = false;
                return Outcome {
                    msg: "Ambilight not supported on this TV".into(),
                    ok: false,
                    connection: Some(true),
                };
            }
            other => return report("Ambilight", other),
        }
        thread::sleep(Duration::from_millis(if attempt == 0 { 400 } else { 700 }));
        if let Ok((200, b)) = api.get("ambilight/currentconfiguration") {
            let v: Value = serde_json::from_str(&b).unwrap_or(Value::Null);
            if v["styleName"] == style {
                lock(shared).ambi_style = Some(style.to_owned());
                return Outcome {
                    msg: nice_name.into(),
                    ok: true,
                    connection: Some(true),
                };
            }
        }
    }
    Outcome {
        msg: "Ambilight: TV didn't switch".into(),
        ok: false,
        connection: Some(true),
    }
}

fn sanitize_fs(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn host_icons_dir(host: &str) -> PathBuf {
    let p = data_dir().join("icons").join(sanitize_fs(host));
    let _ = std::fs::create_dir_all(&p);
    p
}

/// Icons are cached per-TV as original PNG bytes so relaunching shows them instantly.
fn icon_cache_path(host: &str, id: &str) -> PathBuf {
    host_icons_dir(host).join(format!("{}.png", sanitize_fs(id)))
}

/// Sentinel for apps whose icon endpoint returned 404/500 (e.g. sideloaded apps),
/// so we don't stall the single-threaded TV re-requesting them every launch.
fn icon_missing_path(host: &str, id: &str) -> PathBuf {
    host_icons_dir(host).join(format!("{}.missing", sanitize_fs(id)))
}

fn clear_missing_icon_cache(host: &str) {
    let dir = host_icons_dir(host);
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            if e.path().extension().and_then(|s| s.to_str()) == Some("missing") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

fn set_icon(ctx: &egui::Context, shared: &Mutex<Shared>, id: &str, bytes: &[u8]) -> bool {
    if bytes.len() > MAX_ICON_FILE_BYTES {
        return false;
    }
    let Ok(img) = decode_bounded_image(
        bytes,
        MAX_ICON_DECODE_DIM,
        MAX_ICON_DECODE_DIM,
        MAX_ICON_DECODE_ALLOC,
    ) else {
        return false;
    };
    let resized = if img.width().max(img.height()) > MAX_ICON_DIM {
        img.resize(
            MAX_ICON_DIM,
            MAX_ICON_DIM,
            image::imageops::FilterType::Triangle,
        )
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let ci = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    let tex = ctx.load_texture(format!("app-icon-{id}"), ci, egui::TextureOptions::LINEAR);
    {
        let mut s = lock(shared);
        if let Some(a) = s.apps.iter_mut().find(|a| a.id == id) {
            a.icon = Some(tex);
            s.apps_ver = s.apps_ver.wrapping_add(1);
        }
    }
    ctx.request_repaint();
    true
}

/// One icon from the TV; runs only while no command is waiting.
fn fetch_icon(api: &mut Api, host: &str, ctx: &egui::Context, shared: &Mutex<Shared>, id: &str) {
    let enc = percent_encode_segment(id);
    match api.get_bytes(&format!("applications/{enc}/icon")) {
        Ok((200, bytes)) => {
            if bytes.len() <= MAX_ICON_FILE_BYTES && set_icon(ctx, shared, id, &bytes) {
                let _ = std::fs::write(icon_cache_path(host, id), &bytes);
            }
        }
        Ok((404 | 500, _)) => {
            // Known missing icon (sideloaded app) — cache negative result until explicit Reload.
            let _ = std::fs::write(icon_missing_path(host, id), b"");
        }
        _ => {}
    }
}

fn handle(
    api: &mut Api,
    cfg: &Config,
    cmd: Cmd,
    shared: &Mutex<Shared>,
    ctx: &egui::Context,
    icons: &mut VecDeque<String>,
) -> Outcome {
    match cmd {
        Cmd::Key(k) => report(&k, api.post("input/key", json!({ "key": k }))),
        Cmd::AmbiStyle(style) => set_ambi_style(api, style, shared),
        Cmd::LoadAmbiStyle => match api.get("ambilight/currentconfiguration") {
            Ok((200, body)) => {
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                if let Some(style) = v["styleName"].as_str() {
                    let mut s = lock(shared);
                    s.ambilight_supported = true;
                    s.ambi_style = Some(style.to_owned());
                }
                Outcome {
                    msg: String::new(),
                    ok: true,
                    connection: Some(true),
                }
            }
            Ok((404, _)) => {
                lock(shared).ambilight_supported = false;
                Outcome {
                    msg: String::new(),
                    ok: true,
                    connection: Some(true),
                }
            }
            other => report("Ambilight", other),
        },
        Cmd::LoadScreenState => match api.get("screenstate") {
            Ok((200, body)) => {
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                if let Some(st) = v["screenstate"].as_str() {
                    let mut s = lock(shared);
                    s.screen_supported = true;
                    s.screen_on = Some(!st.eq_ignore_ascii_case("Off"));
                }
                Outcome {
                    msg: String::new(),
                    ok: true,
                    connection: Some(true),
                }
            }
            Ok((404 | 403, _)) => {
                lock(shared).screen_supported = false;
                Outcome {
                    msg: String::new(),
                    ok: true,
                    connection: Some(true),
                }
            }
            other => report("Screen", other),
        },
        Cmd::SetScreen(on) => {
            let state = if on { "On" } else { "Off" };
            match api.post("screenstate", json!({ "screenstate": state })) {
                Ok((c, _)) if c < 400 => {
                    lock(shared).screen_on = Some(on);
                    Outcome {
                        msg: if on {
                            "Screen on".into()
                        } else {
                            "Screen off (audio only)".into()
                        },
                        ok: true,
                        connection: Some(true),
                    }
                }
                Ok((404 | 403, _)) => {
                    lock(shared).screen_supported = false;
                    Outcome {
                        msg: "Screen off not supported on this TV".into(),
                        ok: false,
                        connection: Some(true),
                    }
                }
                other => report("Screen", other),
            }
        }
        Cmd::Launch(intent) => report(
            "Launch",
            api.post("activities/launch", json!({ "intent": intent })),
        ),
        Cmd::LoadVolume => match api.get("audio/volume") {
            Ok((200, body)) => {
                let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                if let (Some(cur), Some(max)) = (v["current"].as_u64(), v["max"].as_u64()) {
                    let min = v["min"].as_u64().unwrap_or(0) as u32;
                    let muted = v["muted"].as_bool().unwrap_or(false);
                    lock(shared).volume = Some(VolumeState {
                        current: cur as u32,
                        min,
                        max: max as u32,
                        muted,
                    });
                    ctx.request_repaint();
                }
                Outcome {
                    msg: "Volume synced".into(),
                    ok: true,
                    connection: Some(true),
                }
            }
            other => report("Volume", other),
        },
        Cmd::SetVolume(n) => {
            let r = api.post("audio/volume", json!({ "current": n, "muted": false }));
            if matches!(r, Ok((c, _)) if c < 400) {
                if let Some(v) = lock(shared).volume.as_mut() {
                    v.current = n;
                    v.muted = false;
                }
            }
            report(&format!("Volume {n}"), r)
        }
        Cmd::SetMuted(muted) => {
            let r = api.post("audio/volume", json!({ "muted": muted }));
            if matches!(r, Ok((c, _)) if c < 400) {
                if let Some(v) = lock(shared).volume.as_mut() {
                    v.muted = muted;
                }
            }
            report(if muted { "Muted" } else { "Unmuted" }, r)
        }
        Cmd::Wake => match wake(&cfg.mac) {
            // Wake is a blind UDP broadcast — never claim the TV is already Connected.
            Ok(()) => Outcome {
                msg: "Wake signal sent".into(),
                ok: true,
                connection: None,
            },
            Err(e) => Outcome {
                msg: format!("Wake: {e}"),
                ok: false,
                connection: None,
            },
        },
        Cmd::LoadApps { refresh_icons } => {
            if refresh_icons {
                clear_missing_icon_cache(&cfg.host);
            }
            match api.get("applications") {
                Ok((200, body)) => {
                    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let apps: Vec<App> = v["applications"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| {
                                    Some(App {
                                        label: x["label"].as_str()?.to_owned(),
                                        id: x["id"].as_str().unwrap_or_default().to_owned(),
                                        intent: x["intent"].clone(),
                                        icon: None,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let n = apps.len();
                    let ids: Vec<String> = apps
                        .iter()
                        .map(|a| a.id.clone())
                        .filter(|id| !id.is_empty())
                        .collect();
                    {
                        let mut s = lock(shared);
                        s.apps = apps;
                        s.apps_supported = true;
                        s.apps_ver = s.apps_ver.wrapping_add(1);
                    }
                    ctx.request_repaint(); // buttons show now; icons pop in as they load
                    prune_icon_cache(&app_data_dir().join("icons"), MAX_ICON_CACHE_BYTES);
                    icons.clear();
                    for id in ids {
                        let cache_path = icon_cache_path(&cfg.host, &id);
                        if let Ok(meta) = std::fs::metadata(&cache_path) {
                            if meta.len() <= MAX_ICON_FILE_BYTES as u64 {
                                if let Ok(bytes) = std::fs::read(&cache_path) {
                                    if set_icon(ctx, shared, &id, &bytes) {
                                        continue;
                                    }
                                }
                            }
                        }
                        if icons.len() < MAX_ICONS_QUEUED
                            && !icon_missing_path(&cfg.host, &id).exists()
                        {
                            icons.push_back(id);
                        }
                    }
                    Outcome {
                        msg: format!("{n} apps loaded"),
                        ok: true,
                        connection: Some(true),
                    }
                }
                Ok((403 | 404, _)) => {
                    let mut s = lock(shared);
                    s.apps.clear();
                    s.apps_supported = false;
                    s.apps_ver = s.apps_ver.wrapping_add(1);
                    Outcome {
                        msg: "App list not supported on this TV".into(),
                        ok: true,
                        connection: Some(true),
                    }
                }
                other => report("Apps", other),
            }
        }
    }
}

struct QueuedCmd {
    cmd: Cmd,
    enqueued_at: Instant,
}

impl Cmd {
    /// Interactive commands expire quickly so buffered taps never fire unexpectedly after a stall.
    fn is_interactive(&self) -> bool {
        matches!(
            self,
            Cmd::Key(_) | Cmd::SetVolume(_) | Cmd::AmbiStyle(_) | Cmd::SetScreen(_)
        )
    }

    /// Returns true if `self` supersedes an already-queued command `other`.
    fn supersedes(&self, other: &Cmd) -> bool {
        matches!(
            (self, other),
            (Cmd::SetVolume(_), Cmd::SetVolume(_))
                | (Cmd::AmbiStyle(_), Cmd::AmbiStyle(_))
                | (Cmd::SetScreen(_), Cmd::SetScreen(_))
                | (Cmd::LoadVolume, Cmd::LoadVolume)
                | (Cmd::LoadAmbiStyle, Cmd::LoadAmbiStyle)
                | (Cmd::LoadScreenState, Cmd::LoadScreenState)
        )
    }
}

struct CmdQueueState {
    items: VecDeque<QueuedCmd>,
    cap: usize,
    suspended: bool,
    closed: bool,
}

impl CmdQueueState {
    fn new(cap: usize) -> Self {
        Self {
            items: VecDeque::with_capacity(cap),
            cap,
            suspended: false,
            closed: false,
        }
    }

    /// Enqueues `cmd` with coalescing and bounded capacity.
    /// Returns `Ok(added_new)` (`false` when coalesced in place), or `Err(())` when saturated.
    fn push(&mut self, cmd: Cmd, now: Instant) -> Result<bool, ()> {
        if self.closed {
            return Err(());
        }
        if let Some(slot) = self.items.iter_mut().rev().find(|q| cmd.supersedes(&q.cmd)) {
            slot.cmd = cmd;
            slot.enqueued_at = now;
            return Ok(false);
        }
        if self.items.len() >= self.cap {
            return Err(());
        }
        self.items.push_back(QueuedCmd {
            cmd,
            enqueued_at: now,
        });
        Ok(true)
    }

    /// Pops the next non-stale command, discarding expired interactive commands.
    /// Returns `(Option<Cmd>, dropped_stale_count)`.
    fn pop_fresh(&mut self, now: Instant) -> (Option<Cmd>, usize) {
        let mut stale = 0;
        while let Some(q) = self.items.pop_front() {
            if q.cmd.is_interactive()
                && now.saturating_duration_since(q.enqueued_at) > STALE_INTERACTIVE_CMD
            {
                stale += 1;
                continue;
            }
            return (Some(q.cmd), stale);
        }
        (None, stale)
    }

    fn drain_all(&mut self) -> usize {
        let n = self.items.len();
        self.items.clear();
        n
    }
}

struct CmdQueue {
    state: Mutex<CmdQueueState>,
    cvar: Condvar,
}

pub struct Tv {
    queue: Arc<CmdQueue>,
    pub shared: Arc<Mutex<Shared>>,
    pending: Arc<AtomicUsize>,
}

impl Drop for Tv {
    fn drop(&mut self) {
        let mut q = lock(&self.queue.state);
        q.closed = true;
        q.items.clear();
        self.queue.cvar.notify_all();
    }
}

impl Tv {
    /// One worker thread owns the connection: the TV chokes on parallel
    /// requests, and the UI thread must never block on the network.
    pub fn spawn(cfg: Config, ctx: egui::Context) -> Self {
        let queue = Arc::new(CmdQueue {
            state: Mutex::new(CmdQueueState::new(MAX_PENDING_CMDS)),
            cvar: Condvar::new(),
        });
        let shared = Arc::new(Mutex::new(Shared::default()));
        let sh = shared.clone();
        let pending = Arc::new(AtomicUsize::new(0));
        let pend = pending.clone();
        let q_worker = queue.clone();
        thread::spawn(move || {
            let mut cfg = cfg;
            let mut api = match Api::new(&cfg.host, cfg.port, cfg.secure, &cfg.user, &cfg.password)
            {
                Ok(a) => a,
                Err(e) => {
                    let mut s = lock(&sh);
                    s.status = e;
                    s.status_ok = false;
                    s.connected = Some(false);
                    ctx.request_repaint();
                    return;
                }
            };
            if cfg.mac.is_empty() {
                // Configs saved before MAC auto-detect: learn it once for Wake
                if let Some(m) = fetch_mac(&mut api) {
                    cfg.mac = m;
                    let _ = cfg.save();
                }
            }
            let mut icons: VecDeque<String> = VecDeque::new();
            loop {
                // Wait while suspended (app backgrounded) or completely idle.
                let next_cmd = {
                    let mut q = lock(&q_worker.state);
                    loop {
                        if q.closed {
                            return;
                        }
                        if q.suspended {
                            q = q_worker.cvar.wait(q).unwrap_or_else(|e| e.into_inner());
                            continue;
                        }
                        let (cmd, stale) = q.pop_fresh(Instant::now());
                        if stale > 0 {
                            pend.fetch_sub(stale, Ordering::SeqCst);
                        }
                        if let Some(c) = cmd {
                            break Some(c);
                        }
                        if !icons.is_empty() {
                            break None;
                        }
                        q = q_worker.cvar.wait(q).unwrap_or_else(|e| e.into_inner());
                    }
                };

                let Some(cmd) = next_cmd else {
                    if let Some(id) = icons.pop_front() {
                        fetch_icon(&mut api, &cfg.host, &ctx, &sh, &id);
                    }
                    continue;
                };

                let outcome = handle(&mut api, &cfg, cmd, &sh, &ctx, &mut icons);
                {
                    let mut s = lock(&sh);
                    if !outcome.msg.is_empty() {
                        s.status = outcome.msg;
                        s.status_ok = outcome.ok;
                    }
                    if let Some(c) = outcome.connection {
                        s.connected = Some(c);
                    }
                }
                pend.fetch_sub(1, Ordering::SeqCst);
                if outcome.connection == Some(false) {
                    // Only drain queued commands when the TV is genuinely unreachable/auth-broken,
                    // NOT on local errors (like missing MAC) or single-feature failures (like Ambilight).
                    icons.clear();
                    let dropped = lock(&q_worker.state).drain_all();
                    if dropped > 0 {
                        pend.fetch_sub(dropped, Ordering::SeqCst);
                    }
                }
                ctx.request_repaint();
            }
        });
        Self {
            queue,
            shared,
            pending,
        }
    }

    pub fn send(&self, cmd: Cmd) {
        let mut q = lock(&self.queue.state);
        match q.push(cmd, Instant::now()) {
            Ok(true) => {
                self.pending.fetch_add(1, Ordering::SeqCst);
                self.queue.cvar.notify_one();
            }
            Ok(false) => {
                // Coalesced into an existing queued command; wake worker if idle.
                self.queue.cvar.notify_one();
            }
            Err(()) => {
                // Queue saturated: drop gracefully without blocking UI or crashing.
                let mut s = lock(&self.shared);
                s.status = "TV busy — command dropped".into();
                s.status_ok = false;
            }
        }
    }

    /// Suspends or resumes the background worker when the app enters/exits the background.
    pub fn set_suspended(&self, suspended: bool) {
        let mut q = lock(&self.queue.state);
        if q.suspended == suspended {
            return;
        }
        q.suspended = suspended;
        if suspended {
            // Drop any stale queued interactive commands while backgrounded.
            let dropped = q.drain_all();
            if dropped > 0 {
                self.pending.fetch_sub(dropped, Ordering::SeqCst);
            }
        } else {
            self.queue.cvar.notify_all();
        }
    }

    /// Commands queued or in flight; used to throttle hold-to-repeat.
    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wol_packet_valid_and_invalid() {
        let pkt = build_wol_packet("aa:bb:cc:dd:ee:ff").unwrap();
        assert_eq!(&pkt[..6], &[0xFF; 6]);
        let expected = [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
        for i in 0..16 {
            assert_eq!(&pkt[6 + i * 6..12 + i * 6], &expected);
        }
        // Dashed and raw formats also accepted
        assert_eq!(build_wol_packet("AA-BB-CC-DD-EE-FF").unwrap(), pkt);
        assert_eq!(build_wol_packet("aabbccddeeff").unwrap(), pkt);

        assert!(build_wol_packet("").is_err());
        assert!(build_wol_packet("aa:bb:cc").is_err());
        assert!(build_wol_packet("aa:bb:cc:dd:ee:ff:00").is_err());
    }

    #[test]
    fn validate_host_accepts_good_and_rejects_bad() {
        assert_eq!(validate_host(" 192.0.2.10 ").unwrap(), "192.0.2.10");
        assert_eq!(
            validate_host("philips-tv.local").unwrap(),
            "philips-tv.local"
        );
        assert!(validate_host("").is_err());
        assert!(validate_host("192.0.2..10").is_err());
        assert!(validate_host("192.0.2.10/evil").is_err());
        assert!(validate_host("user@192.0.2.10").is_err());
        assert!(validate_host("192.0.2.10:1926").is_err());
        assert!(validate_host(".192.0.2.1").is_err());
    }

    #[test]
    fn percent_encode_escapes_special_chars() {
        assert_eq!(
            percent_encode_segment("com.netflix.ninja-1_2~3"),
            "com.netflix.ninja-1_2~3"
        );
        assert_eq!(percent_encode_segment("a/b?c#d e"), "a%2Fb%3Fc%23d%20e");
    }

    #[test]
    fn pair_signature_is_deterministic() {
        let sig = pair_signature(1234567890, "1234").unwrap();
        assert_eq!(sig, pair_signature(1234567890, "1234").unwrap());
        assert_ne!(sig, pair_signature(1234567890, "1235").unwrap());
        assert!(!sig.is_empty());
    }

    #[test]
    fn config_backwards_compat_defaults_to_secure_1926() {
        let legacy = r#"{"host":"192.0.2.10","user":"abc","password":"xyz"}"#;
        let cfg: Config = serde_json::from_str(legacy).unwrap();
        assert_eq!(cfg.host, "192.0.2.10");
        assert_eq!(cfg.port, 1926);
        assert!(cfg.secure);
        assert_eq!(cfg.mac, "");
    }

    #[test]
    fn resolve_quick_apps_uses_custom_order_and_defaults() {
        let mk = |id: &str, label: &str| App {
            id: id.into(),
            label: label.into(),
            intent: Value::Null,
            icon: None,
        };
        let apps = vec![
            mk("id.vlc", "VLC"),
            mk("id.yt", "YouTube"),
            mk("id.nf", "Netflix"),
            mk("id.plex", "Plex"),
        ];
        // No saved favorites: uses default order (Netflix, YouTube, VLC)
        let def = resolve_quick_apps(&apps, None, 3);
        let def_labels: Vec<_> = def.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(def_labels, vec!["Netflix", "YouTube", "VLC"]);

        // Custom user picks preserve exact order and match by id or label
        let saved = Favorites {
            apps: vec!["id.plex".into(), "vlc".into()],
        };
        let custom = resolve_quick_apps(&apps, Some(&saved), 3);
        let custom_labels: Vec<_> = custom.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(custom_labels, vec!["Plex", "VLC"]);
    }

    #[test]
    fn read_bounded_enforces_limit_and_accepts_valid() {
        let ok = read_bounded(&b"hello"[..], 5).unwrap();
        assert_eq!(ok, b"hello");
        let err = read_bounded(&b"hello!"[..], 5);
        assert!(err.is_err());
    }

    #[test]
    fn decode_bounded_image_rejects_malformed_and_oversized_before_alloc() {
        // Malformed / garbage payload must return Err without panicking
        assert!(decode_bounded_image(b"not an image at all", 1024, 1024, 1024 * 1024).is_err());

        // Minimal PNG header declaring 10000x10000 (would be ~400 MB RGBA if allocated).
        // ImageReader::limits must reject it from IHDR before allocating pixel buffers.
        let mut big_png = Vec::new();
        big_png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]); // PNG signature
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&10_000u32.to_be_bytes());
        ihdr.extend_from_slice(&10_000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        big_png.extend_from_slice(&(13u32).to_be_bytes());
        big_png.extend_from_slice(&ihdr);
        big_png.extend_from_slice(&[0, 0, 0, 0]);
        assert!(decode_bounded_image(&big_png, 2048, 2048, 16 * 1024 * 1024).is_err());

        // Valid tiny 1x1 PNG must succeed
        let mut valid_png = Vec::new();
        let tiny = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
        tiny.write_to(&mut Cursor::new(&mut valid_png), image::ImageFormat::Png)
            .unwrap();
        let decoded = decode_bounded_image(&valid_png, 192, 192, 1024 * 1024).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1, 1));
    }

    #[test]
    fn prune_icon_cache_evicts_oldest_when_over_budget() {
        let dir = std::env::temp_dir().join(format!("remotex-cache-test-{}", std::process::id()));
        let host_dir = dir.join("192_0_2_10");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&host_dir).unwrap();

        let f1 = host_dir.join("oldest.bin");
        let f2 = host_dir.join("middle.bin");
        let f3 = host_dir.join("newest.bin");
        std::fs::write(&f1, vec![1u8; 400]).unwrap();
        thread::sleep(Duration::from_millis(20));
        std::fs::write(&f2, vec![2u8; 400]).unwrap();
        thread::sleep(Duration::from_millis(20));
        std::fs::write(&f3, vec![3u8; 400]).unwrap();

        // Total = 1200 bytes, cap = 900 -> trims to <= 675 bytes (evicts oldest + middle, keeps newest)
        prune_icon_cache(&dir, 900);
        assert!(!f1.exists(), "oldest file should be evicted");
        assert!(f3.exists(), "newest file should be retained");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cmd_queue_coalesces_saturates_expires_stale_and_recovers() {
        let t0 = Instant::now();
        let mut q = CmdQueueState::new(3);

        // Coalescing: repeated SetVolume overwrites in place instead of growing queue
        assert_eq!(q.push(Cmd::SetVolume(10), t0), Ok(true));
        assert_eq!(q.push(Cmd::SetVolume(15), t0), Ok(false));
        assert_eq!(q.push(Cmd::SetVolume(20), t0), Ok(false));
        assert_eq!(q.items.len(), 1);

        // Fill remaining capacity and verify explicit saturation
        assert_eq!(q.push(Cmd::Key("CursorUp".into()), t0), Ok(true));
        assert_eq!(q.push(Cmd::Wake, t0), Ok(true));
        assert_eq!(q.push(Cmd::Key("CursorDown".into()), t0), Err(()));

        // Stale expiry: after >2.5s, interactive SetVolume & Key expire, Wake remains
        let later = t0 + STALE_INTERACTIVE_CMD + Duration::from_millis(100);
        let (cmd, stale) = q.pop_fresh(later);
        assert_eq!(stale, 2);
        assert!(matches!(cmd, Some(Cmd::Wake)));

        // Recovery after disconnect drain
        assert_eq!(q.push(Cmd::Key("Home".into()), later), Ok(true));
        assert_eq!(q.drain_all(), 1);
        assert_eq!(q.push(Cmd::Key("Back".into()), later), Ok(true));
        let (fresh, stale2) = q.pop_fresh(later);
        assert_eq!(stale2, 0);
        assert!(matches!(fresh, Some(Cmd::Key(k)) if k == "Back"));
    }

    /// Live test against the real TV: `cargo test -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_tv() {
        let cfg = Config::load().expect("no saved config: pair first via the app");
        let mut api = Api::new(&cfg.host, cfg.port, cfg.secure, &cfg.user, &cfg.password).unwrap();
        let (code, body) = api.get("powerstate").map_err(|e| e.into_message()).unwrap();
        println!("powerstate {code} {body}");
        assert_eq!(code, 200);
        let (code, body) = api
            .get("applications")
            .map_err(|e| e.into_message())
            .unwrap();
        println!("applications {code} {} bytes", body.len());
        assert!(code == 200 || code == 403);
        let (code, _) = api.get("powerstate").map_err(|e| e.into_message()).unwrap();
        assert_eq!(code, 200);
    }
}
