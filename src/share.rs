//! End-to-end encrypted project sharing:
//! - Federated daemons: each user runs their own local harnesses, subscriptions, and worktrees.
//! - Zero-knowledge E2EE transport (ChaCha20-Poly1305 keyed by the 256-bit room key in the invite
//!   link's `#key` fragment).
//! - One unified protocol powering BOTH:
//!   1. **Direct mode** (embedded hub inside the host's local daemon — zero VPS needed, works over
//!      Tailscale / WireGuard / LAN), and
//!   2. **Relay mode** (`swarmy relay --listen 0.0.0.0:7433` — tiny always-on zero-knowledge hub).
//! - Outbound secret redaction so API keys, tokens, and local usernames never leave your machine.
use crate::store::{PeerThread, Role, ThreadStatus};
use anyhow::{anyhow, bail, Context, Result};
use chacha20poly1305::aead::{Aead, KeyInit, OsRng, Payload};
use chacha20poly1305::{AeadCore, ChaCha20Poly1305, Key, Nonce};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

/// Default TCP port for `swarmy relay` and Direct mode (falls back to OS-assigned if busy).
pub const DEFAULT_PORT: u16 = 7433;
/// Max recent encrypted events replayed to joining/reconnecting peers.
const MAX_ROOM_HISTORY: usize = 300;
/// Max bytes per wire line (prevents memory abuse).
const MAX_LINE_BYTES: usize = 512 * 1024;

/// Parsed invite link `swarm://<endpoint>/r/<room_id>#<key_b64url>`.
#[derive(Clone, PartialEq, Eq)]
pub struct Invite {
    pub endpoint: String,
    pub room_id: String,
    pub room_key: String,
}

/// Live teammate presence tracked in memory by each daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPresence {
    pub peer_id: String,
    pub handle: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub is_self: bool,
    #[serde(default)]
    pub is_host: bool,
    pub online: bool,
    pub last_seen: i64,
}

/// Public sharing state returned to CLI / TUI via IPC.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareStatus {
    pub active: bool,
    /// `"direct"` | `"relay"` | `"joined"` | `""`
    pub mode: String,
    pub room_id: String,
    pub endpoint: String,
    pub invite_link: String,
    pub handle: String,
    pub peer_id: String,
    pub share_activity: bool,
    pub connected: bool,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub git_warning: Option<String>,
    #[serde(default)]
    pub peers: Vec<PeerPresence>,
}

/// Inner plaintext events encrypted with ChaCha20-Poly1305 before crossing the wire.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShareEvent {
    Hello {
        peer_id: String,
        handle: String,
        #[serde(default)]
        git_root: Option<String>,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        head_sha: Option<String>,
        #[serde(default)]
        is_host: bool,
        timestamp: i64,
    },
    ChatMsg {
        msg_id: String,
        author_id: String,
        author_handle: String,
        role: Role,
        body: String,
        created_at: i64,
    },
    ThreadState {
        owner_id: String,
        owner_handle: String,
        number: i64,
        title: String,
        harness: String,
        #[serde(default)]
        model: Option<String>,
        status: ThreadStatus,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        base_sha: Option<String>,
        #[serde(default)]
        changes: Option<String>,
        #[serde(default)]
        last_report: Option<String>,
        #[serde(default)]
        activity: Option<String>,
        updated_at: i64,
    },
    ThreadLine {
        owner_id: String,
        number: i64,
        msg_id: String,
        role: Role,
        body: String,
        created_at: i64,
    },
    MemorySync {
        author_id: String,
        author_handle: String,
        text: String,
        updated_at: i64,
    },
    /// A teammate (re)connected: everyone re-sends chat newer than `since` and their thread
    /// states, so nothing said while it was offline (or asleep) is missed.
    SyncRequest {
        from_id: String,
        #[serde(default)]
        since: i64,
    },
    /// Conflict Radar: ask the owner of thread `number` for its read-only diff.
    DiffRequest {
        owner_id: String,
        number: i64,
        from_id: String,
    },
    /// The read-only diff of the owner's thread `number` (secrets scrubbed, size-capped).
    DiffReply {
        owner_id: String,
        number: i64,
        to_id: String,
        diff: String,
        updated_at: i64,
    },
}

/// Outer unencrypted routing envelope seen by the Direct Host or Relay.
/// The hub NEVER needs the room key to route `Pub` envelopes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WireMsg {
    Hello {
        room: String,
        peer: String,
        handle: String,
        /// Optional encrypted proof of key knowledge (verified by Direct Host; ignored by zero-knowledge Relay).
        #[serde(default)]
        proof_nonce: Option<String>,
        #[serde(default)]
        proof_ct: Option<String>,
    },
    Welcome {
        room: String,
        peers: Vec<(String, String)>,
    },
    Pub {
        room: String,
        id: String,
        from: String,
        nonce: String,
        ct: String,
    },
    PeerLeft {
        room: String,
        peer: String,
    },
    Ping,
    Pong,
    Error {
        message: String,
    },
}

// ---------------------------------------------------------------------------
// Base64url (no padding) + ChaCha20-Poly1305 helpers
// ---------------------------------------------------------------------------

pub fn b64url_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let b0 = c[0] as u32;
        let b1 = c.get(1).copied().unwrap_or(0) as u32;
        let b2 = c.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        if c.len() > 1 {
            out.push(T[((n >> 6) & 63) as usize] as char);
        }
        if c.len() > 2 {
            out.push(T[(n & 63) as usize] as char);
        }
    }
    out
}

pub fn b64url_decode(s: &str) -> Result<Vec<u8>> {
    let s = s.trim().trim_end_matches('=');
    let val = |b: u8| -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some((b - b'A') as u32),
            b'a'..=b'z' => Some((b - b'a' + 26) as u32),
            b'0'..=b'9' => Some((b - b'0' + 52) as u32),
            b'-' | b'+' => Some(62),
            b'_' | b'/' => Some(63),
            _ => None,
        }
    };
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut i = 0;
    while i < bytes.len() {
        let rem = bytes.len() - i;
        if rem == 1 {
            bail!("invalid base64url length");
        }
        let a = val(bytes[i]).ok_or_else(|| anyhow!("invalid base64url char"))?;
        let b = val(bytes[i + 1]).ok_or_else(|| anyhow!("invalid base64url char"))?;
        out.push(((a << 2) | (b >> 4)) as u8);
        if rem >= 3 {
            let c = val(bytes[i + 2]).ok_or_else(|| anyhow!("invalid base64url char"))?;
            out.push((((b & 0xf) << 4) | (c >> 2)) as u8);
            if rem >= 4 {
                let d = val(bytes[i + 3]).ok_or_else(|| anyhow!("invalid base64url char"))?;
                out.push((((c & 0x3) << 6) | d) as u8);
            }
        }
        i += 4;
    }
    Ok(out)
}

fn random_bytes(len: usize) -> Vec<u8> {
    use chacha20poly1305::aead::rand_core::RngCore;
    let mut buf = vec![0u8; len];
    OsRng.fill_bytes(&mut buf);
    buf
}

pub fn generate_hex_id(bytes: usize) -> String {
    random_bytes(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn generate_room_key() -> String {
    b64url_encode(&random_bytes(32))
}

fn cipher_from_key(key_b64: &str) -> Result<ChaCha20Poly1305> {
    let raw = b64url_decode(key_b64).context("decoding room key")?;
    if raw.len() != 32 {
        bail!("room key must be 32 bytes (got {})", raw.len());
    }
    Ok(ChaCha20Poly1305::new(Key::from_slice(&raw)))
}

pub fn encrypt_event(key_b64: &str, room_id: &str, ev: &ShareEvent) -> Result<(String, String)> {
    let cipher = cipher_from_key(key_b64)?;
    let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
    let plain = serde_json::to_vec(ev)?;
    let ct = cipher
        .encrypt(&nonce, Payload { msg: &plain, aad: room_id.as_bytes() })
        .map_err(|_| anyhow!("encryption failed"))?;
    Ok((b64url_encode(nonce.as_slice()), b64url_encode(&ct)))
}

pub fn decrypt_event(key_b64: &str, room_id: &str, nonce_b64: &str, ct_b64: &str) -> Result<ShareEvent> {
    let cipher = cipher_from_key(key_b64)?;
    let nraw = b64url_decode(nonce_b64)?;
    if nraw.len() != 12 {
        bail!("invalid nonce length");
    }
    let ct = b64url_decode(ct_b64)?;
    let plain = cipher
        .decrypt(Nonce::from_slice(&nraw), Payload { msg: &ct, aad: room_id.as_bytes() })
        .map_err(|_| anyhow!("authentication/decryption failed (wrong or revoked room key)"))?;
    serde_json::from_slice(&plain).context("decoding share event")
}

/// Produce a proof token proving knowledge of `key_b64` for `room_id` + `peer_id`.
pub fn make_hello_proof(key_b64: &str, room_id: &str, peer_id: &str) -> Result<(String, String)> {
    let cipher = cipher_from_key(key_b64)?;
    let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
    let msg = format!("swarm-hello:{room_id}:{peer_id}");
    let ct = cipher
        .encrypt(&nonce, Payload { msg: msg.as_bytes(), aad: room_id.as_bytes() })
        .map_err(|_| anyhow!("proof encryption failed"))?;
    Ok((b64url_encode(nonce.as_slice()), b64url_encode(&ct)))
}

pub fn verify_hello_proof(key_b64: &str, room_id: &str, peer_id: &str, nonce_b64: &str, ct_b64: &str) -> bool {
    let Ok(cipher) = cipher_from_key(key_b64) else { return false };
    let Ok(nraw) = b64url_decode(nonce_b64) else { return false };
    if nraw.len() != 12 {
        return false;
    }
    let Ok(ct) = b64url_decode(ct_b64) else { return false };
    let Ok(plain) = cipher.decrypt(Nonce::from_slice(&nraw), Payload { msg: &ct, aad: room_id.as_bytes() }) else {
        return false;
    };
    plain == format!("swarm-hello:{room_id}:{peer_id}").as_bytes()
}

/// Normalize a user-supplied relay endpoint into either a WebSocket URL (`wss://...` / `ws://...`)
/// or a `host:port` TCP address.
pub fn normalize_relay_endpoint(raw: &str) -> String {
    let s = raw.trim().trim_end_matches('/');
    if s.starts_with("wss://") || s.starts_with("ws://") {
        s.to_string()
    } else if let Some(rest) = s.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = s.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if s.contains(':') {
        s.to_string()
    } else {
        format!("{s}:{DEFAULT_PORT}")
    }
}

pub fn format_invite(endpoint: &str, room_id: &str, room_key: &str) -> String {
    if let Some(rest) = endpoint.strip_prefix("wss://") {
        format!("swarm+wss://{}/r/{room_id}#{room_key}", rest.trim_end_matches('/'))
    } else if let Some(rest) = endpoint.strip_prefix("ws://") {
        format!("swarm+ws://{}/r/{room_id}#{room_key}", rest.trim_end_matches('/'))
    } else {
        format!("swarm://{endpoint}/r/{room_id}#{room_key}")
    }
}

pub fn parse_invite(raw: &str) -> Result<Invite> {
    let s = raw.trim();
    let (scheme_prefix, rest) = if let Some(r) = s.strip_prefix("swarm+wss://") {
        (Some("wss://"), r)
    } else if let Some(r) = s.strip_prefix("swarm+ws://") {
        (Some("ws://"), r)
    } else if let Some(r) = s.strip_prefix("wss://") {
        (Some("wss://"), r)
    } else if let Some(r) = s.strip_prefix("ws://") {
        (Some("ws://"), r)
    } else if let Some(r) = s.strip_prefix("swarm://") {
        (None, r)
    } else {
        bail!("invite link must start with `swarm://` or `swarm+wss://`");
    };
    let (before_key, room_key) = rest
        .split_once('#')
        .or_else(|| rest.split_once("?t="))
        .ok_or_else(|| anyhow!("invite link is missing its `#<key>` room secret"))?;
    let room_key = room_key.trim().to_string();
    let decoded = b64url_decode(&room_key).context("invalid room key in invite link")?;
    if decoded.len() != 32 {
        bail!("invalid room key length in invite link");
    }
    let (ep_raw, room_part) =
        before_key.split_once("/r/").ok_or_else(|| anyhow!("invite link must contain `/r/<room_id>`"))?;
    let ep_raw = ep_raw.trim().trim_end_matches('/');
    let room_id = room_part.trim().trim_matches('/').to_string();
    let endpoint = match scheme_prefix {
        Some(prefix) => {
            if ep_raw.is_empty() {
                bail!("invite link endpoint host is empty");
            }
            format!("{prefix}{ep_raw}")
        }
        None => {
            if ep_raw.is_empty() || !ep_raw.contains(':') {
                bail!("invite link endpoint must be `host:port`");
            }
            ep_raw.to_string()
        }
    };
    if room_id.is_empty() || !room_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("invalid room id in invite link");
    }
    Ok(Invite { endpoint, room_id, room_key })
}

// ---------------------------------------------------------------------------
// Outbound secret redactor, peer-ref parser, git fingerprint & overlap radar
// ---------------------------------------------------------------------------

/// Redact high-confidence API keys, tokens, env secret assignments, and local user/project paths
/// BEFORE anything is encrypted and sent to teammates.
pub fn scrub_secrets(text: &str, project_folder: Option<&Path>) -> String {
    let mut s = text.to_string();
    if let Some(pf) = project_folder {
        let pfs = pf.to_string_lossy();
        if pfs.len() > 3 {
            s = s.replace(pfs.as_ref(), "<project>");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if home.len() > 3 {
            s = s.replace(&home, "~");
        }
    }
    let mut out = String::with_capacity(s.len());
    for (li, line) in s.split('\n').enumerate() {
        if li > 0 {
            out.push('\n');
        }
        out.push_str(&scrub_line(line));
    }
    out
}

fn is_tok_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

fn scrub_line(line: &str) -> String {
    // 1. Redact explicit env-style secret assignments: `FOO_API_KEY=secretvalue`
    let mut cur = line.to_string();
    let upper = cur.to_ascii_uppercase();
    for kw in ["API_KEY=", "SECRET_KEY=", "ACCESS_TOKEN=", "AUTH_TOKEN=", "PRIVATE_KEY=", "PASSWORD=", "SECRET="] {
        let mut search_from = 0usize;
        while let Some(rel) = upper[search_from..].find(kw) {
            let val_start = search_from + rel + kw.len();
            let bytes = cur.as_bytes();
            let mut end = val_start;
            while end < bytes.len()
                && !bytes[end].is_ascii_whitespace()
                && !matches!(bytes[end], b'"' | b'\'' | b',' | b';' | b')')
            {
                end += 1;
            }
            if end > val_start + 3 && &cur[val_start..end] != "[REDACTED]" {
                let mut next = String::with_capacity(cur.len());
                next.push_str(&cur[..val_start]);
                next.push_str("[REDACTED]");
                next.push_str(&cur[end..]);
                cur = next;
                break;
            }
            search_from = end.max(val_start + 1);
            if search_from >= upper.len() {
                break;
            }
        }
    }
    // 2. Redact known prefixed tokens anywhere on the line
    const PREFIXES: &[(&str, usize)] = &[
        ("sk-ant-", 20),
        ("sk-proj-", 20),
        ("sk-", 20),
        ("ghp_", 20),
        ("gho_", 20),
        ("ghu_", 20),
        ("ghs_", 20),
        ("ghr_", 20),
        ("github_pat_", 24),
        ("AKIA", 20),
        ("AIza", 28),
        ("xoxb-", 20),
        ("xoxp-", 20),
        ("xoxa-", 20),
        ("xoxr-", 20),
        ("Bearer ", 27),
    ];
    for &(pfx, min_len) in PREFIXES {
        let mut pos = 0usize;
        while let Some(rel) = cur[pos..].find(pfx) {
            let start = pos + rel;
            let body_start = start + pfx.len();
            let bytes = cur.as_bytes();
            let mut end = body_start;
            while end < bytes.len() && is_tok_char(bytes[end]) {
                end += 1;
            }
            let total_len = end - start;
            if total_len >= min_len {
                let rep = if pfx == "Bearer " { "Bearer [REDACTED]" } else { "[REDACTED]" };
                let mut next = String::with_capacity(cur.len());
                next.push_str(&cur[..start]);
                next.push_str(rep);
                next.push_str(&cur[end..]);
                cur = next;
                pos = start + rep.len();
            } else {
                pos = end.max(start + 1);
            }
            if pos >= cur.len() {
                break;
            }
        }
    }
    cur
}

/// Parse a teammate thread reference like `@alex#1`, `@alex #1`, or `alex#1` -> `("alex", 1)`.
pub fn parse_peer_ref(raw: &str) -> Option<(String, i64)> {
    let s = raw.trim().trim_start_matches('@');
    let (handle, num_str) = s.split_once('#')?;
    let handle = handle.trim();
    let num: i64 = num_str.trim().parse().ok()?;
    if handle.is_empty() || num <= 0 {
        return None;
    }
    Some((handle.to_string(), num))
}

/// Extract relative file paths from `threads.changes` (`"path\t+a\t-r\tM\n..."`).
pub fn changed_file_paths(changes: Option<&str>) -> Vec<String> {
    changes
        .unwrap_or("")
        .lines()
        .filter_map(|l| l.split('\t').next())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

/// Find teammate threads touching any of the same file paths as `my_changes`.
/// Returns `Vec<(peer_ref_label, overlapping_file_paths)>`.
pub fn overlapping_peers(my_changes: Option<&str>, peers: &[PeerThread]) -> Vec<(String, Vec<String>)> {
    let mine: HashSet<String> = changed_file_paths(my_changes).into_iter().collect();
    if mine.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for pt in peers {
        let shared: Vec<String> =
            changed_file_paths(pt.changes.as_deref()).into_iter().filter(|p| mine.contains(p)).collect();
        if !shared.is_empty() {
            out.push((pt.ref_label(), shared));
        }
    }
    out
}

/// `(root_commit_sha, branch, head_short_sha)` for a project folder (all `None` if not a git repo).
pub fn git_fingerprint(folder: &Path) -> (Option<String>, Option<String>, Option<String>) {
    let run = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git").arg("-C").arg(folder).args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
    };
    let root = run(&["rev-list", "--max-parents=0", "HEAD"]).and_then(|s| s.lines().next().map(str::to_string));
    let branch = run(&["rev-parse", "--abbrev-ref", "HEAD"]).filter(|b| b != "HEAD");
    let head = run(&["rev-parse", "--short", "HEAD"]);
    (root, branch, head)
}

/// Pick the best reachable local IPv4 address for Direct laptop hosting:
/// prefers Tailscale (`100.64.0.0/10`), then primary LAN IPv4, else `127.0.0.1`.
pub fn detect_direct_host() -> String {
    // 1. Look for a Tailscale CGNAT IPv4 (100.64.0.0 – 100.127.255.255)
    if let Ok(out) = std::process::Command::new("ip").args(["-o", "-4", "addr", "show"]).output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                for tok in line.split_whitespace() {
                    if let Some((ip_s, _)) = tok.split_once('/') {
                        if let Ok(ip) = ip_s.parse::<std::net::Ipv4Addr>() {
                            let [a, b, _, _] = ip.octets();
                            if a == 100 && (64..=127).contains(&b) {
                                return ip.to_string();
                            }
                        }
                    }
                }
            }
        }
    }
    // 2. Outbound LAN IPv4 via non-sending UDP connect
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip();
                if !ip.is_loopback() && !ip.is_unspecified() {
                    return ip.to_string();
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

/// Default local user handle (`$USER` or `"user"`).
pub fn default_handle() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "user".to_string())
}

// ---------------------------------------------------------------------------
// Unified Room Hub (powers BOTH Direct Laptop Host AND standalone `swarmy relay`)
// ---------------------------------------------------------------------------

struct HubClient {
    peer_id: String,
    handle: String,
    tx: mpsc::UnboundedSender<String>,
}

struct RoomState {
    history: VecDeque<WireMsg>,
    seen: HashSet<String>,
    clients: HashMap<u64, HubClient>,
    /// Optional key check (set ONLY in Direct Laptop Host mode; None on zero-knowledge `swarmy relay`).
    verify_key: Option<String>,
}

impl Default for RoomState {
    fn default() -> Self {
        Self { history: VecDeque::new(), seen: HashSet::new(), clients: HashMap::new(), verify_key: None }
    }
}

#[derive(Default)]
pub struct RoomHub {
    rooms: Mutex<HashMap<String, RoomState>>,
    /// When `Some`, ONLY this room id is accepted (Direct mode); `None` allows any room id (Relay mode).
    allowed_room: Option<String>,
    seq: AtomicU64,
}

impl RoomHub {
    /// Zero-knowledge multi-room relay hub (`swarmy relay`).
    pub fn new_relay() -> Arc<Self> {
        Arc::new(Self { rooms: Mutex::new(HashMap::new()), allowed_room: None, seq: AtomicU64::new(1) })
    }

    /// Single-room Direct Laptop Host hub (verifies cryptographic hello proof against `room_key`).
    pub fn new_direct(room_id: String, room_key: String) -> Arc<Self> {
        let mut map = HashMap::new();
        map.insert(
            room_id.clone(),
            RoomState {
                history: VecDeque::new(),
                seen: HashSet::new(),
                clients: HashMap::new(),
                verify_key: Some(room_key),
            },
        );
        Arc::new(Self { rooms: Mutex::new(map), allowed_room: Some(room_id), seq: AtomicU64::new(1) })
    }

    /// Rotate the Direct Host's room key and drop all connected clients (Revoke).
    pub fn rotate_direct_room(&self, room_id: &str, new_key: String) {
        let mut rooms = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = rooms.get_mut(room_id) {
            r.verify_key = Some(new_key);
            r.clients.clear();
            r.history.clear();
            r.seen.clear();
        }
    }
}

pub async fn serve_hub(listener: TcpListener, hub: Arc<RoomHub>, mut shutdown: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            acc = listener.accept() => {
                let Ok((stream, _)) = acc else { continue };
                let hub2 = hub.clone();
                tokio::spawn(handle_hub_conn(stream, hub2));
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }
}

/// Unified client wire connection supporting both raw TCP NDJSON (Direct / Tailscale)
/// and WebSocket (`wss://` / `ws://`, e.g. through Cloudflare Tunnel / Nginx / Caddy).
pub struct WireClient {
    pub tx: mpsc::UnboundedSender<String>,
    pub rx: mpsc::UnboundedReceiver<String>,
}

impl WireClient {
    pub fn send_msg(&self, msg: &WireMsg) -> Result<()> {
        let s = serde_json::to_string(msg)?;
        self.tx.send(s).map_err(|_| anyhow!("room connection closed"))
    }
}

pub async fn connect_wire(addr: &str) -> Result<WireClient> {
    if addr.starts_with("wss://") || addr.starts_with("ws://") {
        let _ = rustls::crypto::ring::default_provider().install_default();
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let (ws, _) =
            tokio_tungstenite::connect_async(addr).await.with_context(|| format!("connecting WebSocket {addr}"))?;
        let (mut sink, mut stream) = ws.split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let (in_tx, in_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(line) = out_rx.recv().await {
                if sink.send(Message::Text(line.trim_end_matches('\n').to_string())).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        tokio::spawn(async move {
            while let Some(item) = stream.next().await {
                match item {
                    Ok(Message::Text(t)) => {
                        if t.len() <= MAX_LINE_BYTES && in_tx.send(t).is_err() {
                            break;
                        }
                    }
                    Ok(Message::Binary(b)) if b.len() <= MAX_LINE_BYTES => {
                        if let Ok(t) = String::from_utf8(b) {
                            if in_tx.send(t).is_err() {
                                break;
                            }
                        }
                    }
                    Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => {}
                    _ => break,
                }
            }
        });
        Ok(WireClient { tx: out_tx, rx: in_rx })
    } else {
        let stream = TcpStream::connect(addr).await.with_context(|| format!("connecting {addr}"))?;
        let (r, mut w) = stream.into_split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let (in_tx, in_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(mut line) = out_rx.recv().await {
                if !line.ends_with('\n') {
                    line.push('\n');
                }
                if w.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.len() <= MAX_LINE_BYTES && in_tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(WireClient { tx: out_tx, rx: in_rx })
    }
}

async fn handle_hub_conn(mut stream: TcpStream, hub: Arc<RoomHub>) {
    // Peek initial bytes (up to 4 KiB to cover Cloudflare / reverse-proxy headers) to auto-detect
    // HTTP WebSocket upgrades vs plain HTTP health checks vs raw TCP NDJSON.
    let mut head = [0u8; 4096];
    let n = match tokio::time::timeout(std::time::Duration::from_secs(10), stream.peek(&mut head)).await {
        Ok(Ok(n)) if n > 0 => n,
        _ => return,
    };

    if head[..n].starts_with(b"GET ") || head[..n].starts_with(b"HEAD ") {
        let preview = String::from_utf8_lossy(&head[..n]).to_ascii_lowercase();
        if !preview.contains("upgrade: websocket") {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 15\r\nConnection: close\r\n\r\nswarm-relay ok\n",
                )
                .await;
            return;
        }
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        let (mut sink, mut ws_stream) = ws.split();
        let (tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let (in_tx, in_rx) = mpsc::unbounded_channel::<String>();
        let writer = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                let text = msg.trim_end_matches('\n').to_string();
                if sink.send(Message::Text(text)).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        let reader = tokio::spawn(async move {
            while let Some(item) = ws_stream.next().await {
                match item {
                    Ok(Message::Text(t)) if t.len() <= MAX_LINE_BYTES => {
                        if in_tx.send(t).is_err() {
                            break;
                        }
                    }
                    Ok(Message::Binary(b)) if b.len() <= MAX_LINE_BYTES => {
                        if let Ok(t) = String::from_utf8(b) {
                            if in_tx.send(t).is_err() {
                                break;
                            }
                        }
                    }
                    Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => {}
                    _ => break,
                }
            }
        });
        drive_hub_session(in_rx, tx, hub).await;
        reader.abort();
        let _ = writer.await;
        return;
    }

    let (r, mut w) = stream.into_split();
    let (tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let (in_tx, in_rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if w.write_all(msg.as_bytes()).await.is_err() {
                break;
            }
        }
    });
    let reader = tokio::spawn(async move {
        let mut lines = BufReader::new(r).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.len() <= MAX_LINE_BYTES && in_tx.send(line).is_err() {
                break;
            }
        }
    });
    drive_hub_session(in_rx, tx, hub).await;
    reader.abort();
    let _ = writer.await;
}

async fn drive_hub_session(
    mut in_rx: mpsc::UnboundedReceiver<String>,
    tx: mpsc::UnboundedSender<String>,
    hub: Arc<RoomHub>,
) {
    // First message MUST be `WireMsg::Hello`.
    let first = match tokio::time::timeout(std::time::Duration::from_secs(10), in_rx.recv()).await {
        Ok(Some(l)) if l.len() <= MAX_LINE_BYTES => l,
        _ => return,
    };
    let Ok(WireMsg::Hello { room, peer, handle, proof_nonce, proof_ct }) = serde_json::from_str::<WireMsg>(&first)
    else {
        let _ = send_wire(&tx, &WireMsg::Error { message: "expected hello".into() });
        return;
    };
    if let Some(allowed) = &hub.allowed_room {
        if &room != allowed {
            let _ = send_wire(&tx, &WireMsg::Error { message: "unknown or revoked room".into() });
            return;
        }
    }

    let conn_id = hub.seq.fetch_add(1, Ordering::Relaxed);
    let join_res: Result<(Vec<(String, String)>, Vec<WireMsg>), String> = {
        let mut rooms = hub.rooms.lock().unwrap_or_else(|e| e.into_inner());
        let state = rooms.entry(room.clone()).or_default();
        if let Some(key) = &state.verify_key {
            let ok = match (proof_nonce.as_deref(), proof_ct.as_deref()) {
                (Some(n), Some(ct)) => verify_hello_proof(key, &room, &peer, n, ct),
                _ => false,
            };
            if !ok {
                Err("invalid or revoked room key".to_string())
            } else {
                let peers = state.clients.values().map(|c| (c.peer_id.clone(), c.handle.clone())).collect();
                let hist: Vec<WireMsg> = state.history.iter().cloned().collect();
                state
                    .clients
                    .insert(conn_id, HubClient { peer_id: peer.clone(), handle: handle.clone(), tx: tx.clone() });
                Ok((peers, hist))
            }
        } else {
            let peers = state.clients.values().map(|c| (c.peer_id.clone(), c.handle.clone())).collect();
            let hist: Vec<WireMsg> = state.history.iter().cloned().collect();
            state.clients.insert(conn_id, HubClient { peer_id: peer.clone(), handle: handle.clone(), tx: tx.clone() });
            Ok((peers, hist))
        }
    };

    let (peers, hist) = match join_res {
        Ok(x) => x,
        Err(msg) => {
            let _ = send_wire(&tx, &WireMsg::Error { message: msg });
            return;
        }
    };
    let _ = send_wire(&tx, &WireMsg::Welcome { room: room.clone(), peers });
    for ev in hist {
        let _ = send_wire(&tx, &ev);
    }

    while let Some(line) = in_rx.recv().await {
        if line.len() > MAX_LINE_BYTES {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<WireMsg>(&line) else { continue };
        match msg {
            WireMsg::Ping => {
                let _ = send_wire(&tx, &WireMsg::Pong);
            }
            WireMsg::Pub { room: r, id, from, nonce, ct } if r == room => {
                let out = WireMsg::Pub { room: r, id: id.clone(), from, nonce, ct };
                let encoded = match serde_json::to_string(&out) {
                    Ok(mut s) => {
                        s.push('\n');
                        s
                    }
                    Err(_) => continue,
                };
                let targets: Vec<mpsc::UnboundedSender<String>> = {
                    let mut rooms = hub.rooms.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(state) = rooms.get_mut(&room) else { continue };
                    if !state.seen.insert(id) {
                        continue;
                    }
                    state.history.push_back(out);
                    while state.history.len() > MAX_ROOM_HISTORY {
                        state.history.pop_front();
                    }
                    state.clients.iter().filter(|(&cid, _)| cid != conn_id).map(|(_, c)| c.tx.clone()).collect()
                };
                for t in targets {
                    let _ = t.send(encoded.clone());
                }
            }
            _ => {}
        }
    }

    // Disconnect cleanup: notify remaining peers so offline status flips immediately.
    let notify: Vec<mpsc::UnboundedSender<String>> = {
        let mut rooms = hub.rooms.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = rooms.get_mut(&room) {
            state.clients.remove(&conn_id);
            // Only broadcast PeerLeft if this peer has no other active socket in the room.
            let still_here = state.clients.values().any(|c| c.peer_id == peer);
            if still_here {
                Vec::new()
            } else {
                state.clients.values().map(|c| c.tx.clone()).collect()
            }
        } else {
            Vec::new()
        }
    };
    if !notify.is_empty() {
        let left = WireMsg::PeerLeft { room, peer };
        for t in notify {
            let _ = send_wire(&t, &left);
        }
    }
}

fn send_wire(tx: &mpsc::UnboundedSender<String>, msg: &WireMsg) -> bool {
    let Ok(mut s) = serde_json::to_string(msg) else { return false };
    s.push('\n');
    tx.send(s).is_ok()
}

/// Standalone zero-knowledge relay server (`swarmy relay --listen 0.0.0.0:7433`).
pub fn run_relay(listen: &str) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        let listener = TcpListener::bind(listen).await.with_context(|| format!("binding relay on {listen}"))?;
        let local = listener.local_addr()?;
        println!("swarmy relay listening on {local} (zero-knowledge E2EE room hub)");
        let hub = RoomHub::new_relay();
        let (tx, rx) = watch::channel(false);
        let srv = tokio::spawn(serve_hub(listener, hub, rx));
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        let _ = tx.send(true);
        let _ = srv.await;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_and_e2ee_roundtrip_and_tamper_rejection() {
        let room_id = generate_hex_id(8);
        let key = generate_room_key();
        let link = format_invite("100.64.0.12:7433", &room_id, &key);
        let parsed = parse_invite(&link).unwrap();
        assert_eq!(parsed.endpoint, "100.64.0.12:7433");
        assert_eq!(parsed.room_id, room_id);
        assert_eq!(parsed.room_key, key);

        let wss_link = format_invite("wss://swarm.gsaab.dev", &room_id, &key);
        assert!(wss_link.starts_with("swarm+wss://swarm.gsaab.dev/r/"));
        let wss_parsed = parse_invite(&wss_link).unwrap();
        assert_eq!(wss_parsed.endpoint, "wss://swarm.gsaab.dev");
        assert_eq!(wss_parsed.room_id, room_id);
        assert_eq!(wss_parsed.room_key, key);

        let ev = ShareEvent::ChatMsg {
            msg_id: "m1".into(),
            author_id: "p1".into(),
            author_handle: "ghadi".into(),
            role: Role::User,
            body: "hello team".into(),
            created_at: 1234,
        };
        let (nonce, ct) = encrypt_event(&key, &room_id, &ev).unwrap();
        let dec = decrypt_event(&key, &room_id, &nonce, &ct).unwrap();
        match dec {
            ShareEvent::ChatMsg { body, author_handle, .. } => {
                assert_eq!(body, "hello team");
                assert_eq!(author_handle, "ghadi");
            }
            _ => panic!("unexpected variant"),
        }
        // Wrong key or wrong room AAD MUST fail authentication!
        let other_key = generate_room_key();
        assert!(decrypt_event(&other_key, &room_id, &nonce, &ct).is_err());
        assert!(decrypt_event(&key, "other-room", &nonce, &ct).is_err());
    }

    #[test]
    fn secret_redactor_scrubs_keys_and_local_paths() {
        let raw = "Opened /home/alice/proj/app.rs with OPENAI_API_KEY=sk-proj-1234567890abcdefghij and ghp_abcdefghijklmnopqrstuvwxyz1234 and Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9";
        let clean = scrub_secrets(raw, Some(Path::new("/home/alice/proj")));
        assert!(clean.contains("<project>/app.rs"), "path not scrubbed: {clean}");
        assert!(!clean.contains("sk-proj-1234567890"), "OpenAI key leaked: {clean}");
        assert!(!clean.contains("ghp_abcdef"), "GitHub token leaked: {clean}");
        assert!(!clean.contains("eyJhbGciOi"), "Bearer token leaked: {clean}");
        assert!(clean.contains("[REDACTED]"));
    }

    #[test]
    fn peer_ref_and_overlap_radar() {
        assert_eq!(parse_peer_ref("@alex#2"), Some(("alex".into(), 2)));
        assert_eq!(parse_peer_ref("ghadi#1"), Some(("ghadi".into(), 1)));
        assert_eq!(parse_peer_ref("12"), None);

        let pt = PeerThread {
            id: 1,
            project_id: 1,
            owner_id: "p2".into(),
            owner_handle: "alex".into(),
            number: 2,
            title: "Rate limit".into(),
            harness: "copilot".into(),
            model: None,
            status: ThreadStatus::Working,
            branch: None,
            base_sha: None,
            changes: Some("src/auth.rs\t+10\t-2\tM\nsrc/rate.rs\t+40\t-0\tA".into()),
            last_report: None,
            activity: None,
            online: true,
            updated_at: 100,
        };
        let overlaps = overlapping_peers(Some("src/auth.rs\t+5\t-0\tM\nsrc/other.rs\t+1\t-0\tM"), &[pt]);
        assert_eq!(overlaps, vec![("@alex#2".to_string(), vec!["src/auth.rs".to_string()])]);
    }
}

impl std::fmt::Debug for Invite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // never print the room key: it is the only secret protecting a shared project
        f.debug_struct("Invite")
            .field("endpoint", &self.endpoint)
            .field("room_id", &self.room_id)
            .field("room_key", &"<redacted>")
            .finish()
    }
}
