use crate::crypto::{
    atomic_write, decrypt_aead, derive_kek, encrypt_aead, ensure_private_dir, random_bytes,
    CHUNK_SIZE,
};
use crate::models::{ChecklistItem, StickyNote, VaultManifest};
use crate::vault::{apply_vault_fs_protection, classify_mime, sanitize_filename, VaultManager};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use uuid::Uuid;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

pub const P2P_DEFAULT_PORT: u16 = 47382;
pub const P2P_DISCOVERY_PORT: u16 = 47383;
const P2P_MAX_FRAME_LEN: usize = 4 * 1024 * 1024;
const WEBRTC_CHUNK_SIZE: usize = 32 * 1024;
const P2P_MAX_INCOMING_BYTES: u64 = 512 * 1024 * 1024;
const P2P_MAX_DISCOVERED_PEERS: usize = 64;
const P2P_MAX_CHAT_TEXT_BYTES: usize = 64 * 1024;
const P2P_MAX_NOTE_TITLE_BYTES: usize = 1024;
const P2P_MAX_NOTE_CONTENT_BYTES: usize = 512 * 1024;
const P2P_MAX_NOTE_CHECKLIST_ITEMS: usize = 500;
const P2P_MAX_NOTE_CHECKLIST_ITEM_BYTES: usize = 4 * 1024;
const P2P_MAX_NOTE_ATTACHMENTS: usize = 32;
const P2P_MAX_SESSION_MESSAGES: usize = 1000;
const P2P_MAX_SESSION_TRANSFERS: usize = 200;
const P2P_MAX_SAVED_CONVERSATIONS: usize = 100;
const P2P_IDLE_TIMEOUT_ERR: &str = "__LP2P_IDLE_TIMEOUT__";
const PIN_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

const FRAME_AUTH_VERIFY: u8 = 0x01;
const FRAME_CHAT_MSG: u8 = 0x02;
const FRAME_NOTE_OFFER: u8 = 0x03;
const FRAME_FILE_OFFER: u8 = 0x04;
const FRAME_FILE_CHUNK: u8 = 0x05;
const FRAME_FILE_END: u8 = 0x06;
const FRAME_DISCONNECT: u8 = 0x07;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P2pChatMessage {
    pub id: String,
    pub sender: String,
    pub from_self: bool,
    pub text: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P2pAttachmentInfo {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub kind: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P2pTransferItem {
    pub id: String,
    pub direction: String, // "in" | "out"
    pub kind: String,      // "note" | "file"
    pub title: String,
    pub note_content: String,
    pub color: String,
    pub is_checklist: bool,
    pub checklist: Vec<ChecklistItem>,
    pub attachments: Vec<P2pAttachmentInfo>,
    pub size_bytes: u64,
    pub bytes_transferred: u64,
    pub done: bool,
    pub source_is_vault: bool,
    pub saved_to: Option<String>, // "public" | "vault" | "exported"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredPeer {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub port: u16,
    #[serde(skip)]
    pub last_seen: Option<Instant>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedP2pConversation {
    pub id: String,
    pub peer_name: String,
    pub last_room_code: String,
    pub mode: String,
    pub created_at: String,
    pub updated_at: String,
    pub messages: Vec<P2pChatMessage>,
    pub transfers: Vec<P2pTransferItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P2pSnapshot {
    pub status: String, // "idle" | "hosting" | "connecting" | "reconnecting" | "connected"
    pub mode: String,   // "online" | "lan"
    pub device_name: String,
    pub port: u16,
    pub local_ips: Vec<String>,
    pub pairing_code: String,
    pub peer_name: Option<String>,
    pub sas_code: Option<String>,
    pub error: Option<String>,
    pub reconnect_prompt_room: Option<String>,
    pub reconnect_prompt_is_host: bool,
    pub discovered_peers: Vec<DiscoveredPeer>,
    pub messages: Vec<P2pChatMessage>,
    pub transfers: Vec<P2pTransferItem>,
    pub conversations: Vec<SavedP2pConversation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalPollResult {
    pub id: String,
    pub role: String,
    pub payload_json: String,
}

#[derive(Serialize, Deserialize)]
struct SignalEnvelope {
    role: String,
    payload_json: String,
}

struct WebrtcCryptoSession {
    i_am_host: bool,
    my_name: String,
    room_code: String,
    my_secret: StaticSecret,
    my_pub: [u8; 32],
    my_salt: [u8; 16],
    peer_name: Option<String>,
    tx_key: Option<Zeroizing<[u8; 32]>>,
    rx_key: Option<Zeroizing<[u8; 32]>>,
    tx_seq: u64,
    rx_seq: u64,
    sas: Option<String>,
    auth_verified: bool,
}

struct IncomingBlob {
    note_transfer_id: String,
    name: String,
    mime_type: String,
    size_bytes: u64,
    source_is_vault: bool,
    completed: bool,
    data: Zeroizing<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub enum OutAttachmentSource {
    PublicFile(PathBuf),
    VaultBlob { file_id: String },
}

#[derive(Debug, Clone)]
pub struct OutAttachmentSpec {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub kind: String,
    pub size_bytes: u64,
    pub source: OutAttachmentSource,
}

enum OutCommand {
    Chat {
        id: String,
        text: String,
        timestamp: String,
    },
    Note {
        transfer_id: String,
        title: String,
        content: String,
        color: String,
        is_checklist: bool,
        checklist: Vec<ChecklistItem>,
        source_is_vault: bool,
        attachments: Vec<OutAttachmentSpec>,
    },
    StandaloneFile {
        transfer_id: String,
        att: OutAttachmentSpec,
        source_is_vault: bool,
    },
    Disconnect,
}

#[derive(Serialize, Deserialize)]
struct WireChatPayload {
    id: String,
    text: String,
    timestamp: String,
}

#[derive(Serialize, Deserialize)]
struct WireNoteOfferPayload {
    id: String,
    title: String,
    content: String,
    color: String,
    is_checklist: bool,
    checklist: Vec<ChecklistItem>,
    attachments: Vec<P2pAttachmentInfo>,
    source_is_vault: bool,
}

#[derive(Serialize, Deserialize)]
struct WireFileOfferPayload {
    id: String,
    note_transfer_id: String,
    name: String,
    mime_type: String,
    kind: String,
    size_bytes: u64,
    source_is_vault: bool,
}

#[derive(Serialize, Deserialize)]
struct WireFileEndPayload {
    id: String,
}

#[derive(Serialize, Deserialize)]
struct LanBeacon {
    app: String,
    id: String,
    name: String,
    port: u16,
}

struct P2pInner {
    instance_id: String,
    status: String,
    mode: String,
    device_name: String,
    port: u16,
    local_ips: Vec<String>,
    pairing_code: String,
    peer_name: Option<String>,
    sas_code: Option<String>,
    error: Option<String>,
    reconnect_prompt_room: Option<String>,
    reconnect_prompt_is_host: bool,
    failed_auth_attempts: u32,
    discovered: HashMap<String, DiscoveredPeer>,
    messages: Vec<P2pChatMessage>,
    transfers: Vec<P2pTransferItem>,
    incoming_blobs: HashMap<String, IncomingBlob>,
    conversations: Vec<SavedP2pConversation>,
    current_conv_id: Option<String>,
    hist_dir: PathBuf,
    hist_key: Option<Zeroizing<[u8; 32]>>,
    session_stop: Option<Arc<AtomicBool>>,
    out_tx: Option<Sender<OutCommand>>,
    discovery_stop: Option<Arc<AtomicBool>>,
    app_handle: Option<AppHandle>,
    webrtc_session: Option<WebrtcCryptoSession>,
}

pub struct P2pManager {
    vault: Arc<VaultManager>,
    inner: Mutex<P2pInner>,
}

pub fn generate_pairing_code() -> String {
    let bytes = random_bytes::<8>();
    let mut s = String::with_capacity(8);
    for b in bytes {
        let idx = (b as usize) % PIN_ALPHABET.len();
        s.push(PIN_ALPHABET[idx] as char);
    }
    s
}

pub fn normalize_pairing_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn detect_local_ips() -> Vec<String> {
    let mut ips: Vec<String> = Vec::new();
    let probes = [
        "192.168.1.1:80",
        "10.0.0.1:80",
        "100.64.0.1:80", // Tailscale
        "26.0.0.1:80",   // Radmin VPN
        "25.0.0.1:80",   // Hamachi
        "8.8.8.8:80",
    ];
    for target in probes {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(target).is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    let ip = addr.ip().to_string();
                    if ip != "0.0.0.0" && !ips.contains(&ip) {
                        ips.push(ip);
                    }
                }
            }
        }
    }
    if ips.is_empty() {
        ips.push("127.0.0.1".to_string());
    }
    ips
}

fn default_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "LockPad-PC".to_string())
}

type SessionKeys = (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>, String);

#[allow(clippy::too_many_arguments)]
fn derive_session_keys(
    my_secret: &StaticSecret,
    my_pub: &[u8; 32],
    peer_pub_bytes: &[u8; 32],
    host_salt: &[u8; 16],
    guest_salt: &[u8; 16],
    host_name: &str,
    guest_name: &str,
    pairing_code: &str,
    i_am_host: bool,
) -> Result<SessionKeys, String> {
    let norm_pin = normalize_pairing_code(pairing_code);
    if norm_pin.len() < 6 {
        return Err("Código de pareamento inválido (mínimo 6 caracteres).".to_string());
    }

    let peer_pub = PublicKey::from(*peer_pub_bytes);
    let shared = my_secret.diffie_hellman(&peer_pub);

    let (host_pub, guest_pub) = if i_am_host {
        (my_pub, peer_pub_bytes)
    } else {
        (peer_pub_bytes, my_pub)
    };

    // Harden PSK with Argon2id salted by both session ephemeral salts to resist offline MITM PIN cracking
    let mut kdf_salt = [0u8; 32];
    kdf_salt[..16].copy_from_slice(host_salt);
    kdf_salt[16..].copy_from_slice(guest_salt);
    let mut psk_input = Zeroizing::new(format!("lockpad-p2p-psk-v2|{norm_pin}"));
    let auth_psk = derive_kek(&psk_input, &kdf_salt)?;
    let _ = &mut psk_input;

    let mut tr_h = Sha256::new();
    tr_h.update(b"LP2P-TRANSCRIPT-V2|");
    tr_h.update(host_pub);
    tr_h.update(guest_pub);
    tr_h.update(host_salt);
    tr_h.update(guest_salt);
    tr_h.update(host_name.as_bytes());
    tr_h.update(b"|");
    tr_h.update(guest_name.as_bytes());
    let transcript = tr_h.finalize();

    let mut h2g_h = Sha256::new();
    h2g_h.update(b"LP2P-H2G-KEY-V2|");
    h2g_h.update(shared.as_bytes());
    h2g_h.update(auth_psk.as_ref());
    h2g_h.update(transcript);
    let h2g_arr: [u8; 32] = h2g_h.finalize().into();

    let mut g2h_h = Sha256::new();
    g2h_h.update(b"LP2P-G2H-KEY-V2|");
    g2h_h.update(shared.as_bytes());
    g2h_h.update(auth_psk.as_ref());
    g2h_h.update(transcript);
    let g2h_arr: [u8; 32] = g2h_h.finalize().into();

    let mut sas_h = Sha256::new();
    sas_h.update(b"LP2P-SAS-V2|");
    sas_h.update(shared.as_bytes());
    sas_h.update(auth_psk.as_ref());
    sas_h.update(transcript);
    let sas_bytes = sas_h.finalize();
    let num = u32::from_be_bytes([sas_bytes[0], sas_bytes[1], sas_bytes[2], sas_bytes[3]])
        % 1_000_000;
    let sas = format!("{:03} {:03}", num / 1000, num % 1000);

    if i_am_host {
        Ok((Zeroizing::new(h2g_arr), Zeroizing::new(g2h_arr), sas))
    } else {
        Ok((Zeroizing::new(g2h_arr), Zeroizing::new(h2g_arr), sas))
    }
}

fn generate_online_room_code() -> String {
    let bytes = random_bytes::<12>();
    let mut p1 = String::with_capacity(4);
    let mut p2 = String::with_capacity(4);
    let mut p3 = String::with_capacity(4);
    for (i, b) in bytes.iter().enumerate() {
        let ch = PIN_ALPHABET[(*b as usize) % PIN_ALPHABET.len()] as char;
        if i < 4 {
            p1.push(ch);
        } else if i < 8 {
            p2.push(ch);
        } else {
            p3.push(ch);
        }
    }
    format!("LP-{p1}-{p2}-{p3}")
}

type SignalKeyCache = Mutex<Option<(String, String, Zeroizing<[u8; 32]>)>>;

fn signal_topic_and_key(room_code: &str) -> Result<(String, Zeroizing<[u8; 32]>), String> {
    let norm = normalize_pairing_code(room_code);
    if norm.len() < 6 {
        return Err("Código da sala inválido.".to_string());
    }
    static SIG_CACHE: OnceLock<SignalKeyCache> = OnceLock::new();
    let cache = SIG_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((cached_norm, cached_topic, cached_key)) = guard.as_ref() {
            if *cached_norm == norm {
                return Ok((cached_topic.clone(), cached_key.clone()));
            }
        }
    }

    let mut t_hasher = Sha256::new();
    t_hasher.update(b"LP2P-TOPIC-V2|");
    t_hasher.update(norm.as_bytes());
    let t_digest = t_hasher.finalize();
    let hex_prefix: String = t_digest[..12].iter().map(|b| format!("{b:02x}")).collect();
    let topic = format!("lp2p-{hex_prefix}");

    let mut salt_hasher = Sha256::new();
    salt_hasher.update(b"LP2P-SIG-SALT-V2|");
    salt_hasher.update(topic.as_bytes());
    let kdf_salt: [u8; 32] = salt_hasher.finalize().into();

    let sig_secret = Zeroizing::new(format!("LP2P-SIG-V2|{norm}"));
    let derived_key = derive_kek(&sig_secret, &kdf_salt)?;

    if let Ok(mut guard) = cache.lock() {
        *guard = Some((norm, topic.clone(), derived_key.clone()));
    }
    Ok((topic, derived_key))
}

fn signal_encrypt(room_code: &str, role: &str, payload_json: &str) -> Result<(String, String), String> {
    let (topic, key) = signal_topic_and_key(room_code)?;
    let env = SignalEnvelope {
        role: role.to_string(),
        payload_json: payload_json.to_string(),
    };
    let pt = serde_json::to_vec(&env).map_err(|e| e.to_string())?;
    let nonce = random_bytes::<24>();
    let ct = encrypt_aead(&key, &nonce, &pt, topic.as_bytes())?;
    let mut combined = Vec::with_capacity(24 + ct.len());
    combined.extend_from_slice(&nonce);
    combined.extend_from_slice(&ct);
    Ok((topic, format!("LP2PSIG1:{}", B64.encode(combined))))
}

fn signal_decrypt(room_code: &str, msg_text: &str) -> Option<SignalEnvelope> {
    let raw_b64 = msg_text.trim().strip_prefix("LP2PSIG1:")?;
    let bytes = B64.decode(raw_b64).ok()?;
    if bytes.len() < 24 + 16 + 2 {
        return None;
    }
    let (topic, key) = signal_topic_and_key(room_code).ok()?;
    let mut nonce = [0u8; 24];
    nonce.copy_from_slice(&bytes[..24]);
    let pt = decrypt_aead(&key, &nonce, &bytes[24..], topic.as_bytes()).ok()?;
    serde_json::from_slice::<SignalEnvelope>(&pt).ok()
}

pub fn signal_post(room_code: String, role: String, payload_json: String) -> Result<(), String> {
    let (topic, wire_msg) = signal_encrypt(&room_code, &role, &payload_json)?;
    let url = format!("https://ntfy.sh/{topic}");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let resp = client
        .post(&url)
        .header("Title", "LP2P")
        .body(wire_msg)
        .send()
        .map_err(|e| format!("Falha ao enviar sinalização pela internet: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Servidor de sinalização retornou HTTP {}", resp.status()));
    }
    Ok(())
}

pub fn signal_poll(
    room_code: String,
    expected_role: String,
    seen_ids: Vec<String>,
) -> Result<Option<SignalPollResult>, String> {
    const MAX_SIGNAL_RESP_BYTES: u64 = 1024 * 1024;
    let (topic, _key) = signal_topic_and_key(&room_code)?;
    let url = format!("https://ntfy.sh/{topic}/json?poll=1&since=10m");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let resp = client
        .get(&url)
        .send()
        .map_err(|e| format!("Falha ao consultar sinalização pela internet: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Servidor de sinalização retornou HTTP {}", resp.status()));
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_SIGNAL_RESP_BYTES {
            return Err("Resposta de sinalização excede o limite de segurança.".to_string());
        }
    }
    let mut body_bytes = Vec::new();
    resp.take(MAX_SIGNAL_RESP_BYTES + 1)
        .read_to_end(&mut body_bytes)
        .map_err(|e| format!("Falha ao ler resposta de sinalização: {e}"))?;
    if body_bytes.len() as u64 > MAX_SIGNAL_RESP_BYTES {
        return Err("Resposta de sinalização excede o limite de segurança.".to_string());
    }
    let text = String::from_utf8_lossy(&body_bytes);

    let mut latest: Option<SignalPollResult> = None;
    for line in text.lines().take(512) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        if val.get("event").and_then(|v| v.as_str()) != Some("message") {
            continue;
        }
        let Some(id) = val.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()) else {
            continue;
        };
        if seen_ids.contains(&id) {
            continue;
        }
        let Some(msg) = val.get("message").and_then(|v| v.as_str()) else {
            continue;
        };
        if let Some(env) = signal_decrypt(&room_code, msg) {
            if env.role == expected_role {
                latest = Some(SignalPollResult {
                    id,
                    role: env.role,
                    payload_json: env.payload_json,
                });
            }
        }
    }
    Ok(latest)
}

fn build_hello_bytes(pubkey: &[u8; 32], salt: &[u8; 16], name: &str) -> Vec<u8> {
    let mut name_bytes = name.as_bytes();
    if name_bytes.len() > 64 {
        let mut end = 64;
        while end > 0 && !name.is_char_boundary(end) {
            end -= 1;
        }
        name_bytes = &name_bytes[..end];
    }
    let mut buf = Vec::with_capacity(4 + 1 + 32 + 16 + 2 + name_bytes.len());
    buf.extend_from_slice(b"LP2P");
    buf.push(1u8);
    buf.extend_from_slice(pubkey);
    buf.extend_from_slice(salt);
    buf.extend_from_slice(&(name_bytes.len() as u16).to_be_bytes());
    buf.extend_from_slice(name_bytes);
    buf
}

fn parse_hello_bytes(raw: &[u8]) -> Result<([u8; 32], [u8; 16], String), String> {
    let hdr_len = 4 + 1 + 32 + 16 + 2;
    if raw.len() < hdr_len {
        return Err("Handshake packet truncated.".to_string());
    }
    if &raw[0..4] != b"LP2P" || raw[4] != 1 {
        return Err("Protocolo incompatível.".to_string());
    }
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&raw[5..37]);
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&raw[37..53]);
    let name_len = u16::from_be_bytes([raw[53], raw[54]]) as usize;
    if name_len > 64 || raw.len() < hdr_len + name_len {
        return Err("Nome do peer inválido.".to_string());
    }
    let peer_name = String::from_utf8_lossy(&raw[hdr_len..hdr_len + name_len])
        .trim()
        .to_string();
    Ok((
        pubkey,
        salt,
        if peer_name.is_empty() {
            "Peer".to_string()
        } else {
            peer_name
        },
    ))
}

fn send_hello(stream: &mut TcpStream, pubkey: &[u8; 32], salt: &[u8; 16], name: &str) -> Result<(), String> {
    let buf = build_hello_bytes(pubkey, salt, name);
    stream
        .write_all(&buf)
        .map_err(|e| format!("Handshake send error: {e}"))?;
    stream.flush().map_err(|e| format!("Flush error: {e}"))
}

fn recv_hello(stream: &mut TcpStream) -> Result<([u8; 32], [u8; 16], String), String> {
    let mut hdr = [0u8; 4 + 1 + 32 + 16 + 2];
    stream
        .read_exact(&mut hdr)
        .map_err(|e| format!("Handshake read error: {e}"))?;
    if &hdr[0..4] != b"LP2P" || hdr[4] != 1 {
        return Err("Protocolo incompatível.".to_string());
    }
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&hdr[5..37]);
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&hdr[37..53]);
    let name_len = u16::from_be_bytes([hdr[53], hdr[54]]) as usize;
    if name_len > 64 {
        return Err("Nome do peer inválido.".to_string());
    }
    let mut name_buf = vec![0u8; name_len];
    if name_len > 0 {
        stream
            .read_exact(&mut name_buf)
            .map_err(|e| format!("Read peer name failed: {e}"))?;
    }
    let peer_name = String::from_utf8_lossy(&name_buf).trim().to_string();
    Ok((
        pubkey,
        salt,
        if peer_name.is_empty() {
            "Peer".to_string()
        } else {
            peer_name
        },
    ))
}

fn build_encrypted_packet(
    key: &[u8; 32],
    seq: &mut u64,
    frame_type: u8,
    body: &[u8],
) -> Result<Vec<u8>, String> {
    let mut plaintext = Vec::with_capacity(1 + body.len());
    plaintext.push(frame_type);
    plaintext.extend_from_slice(body);

    let nonce = random_bytes::<24>();
    let aad = seq.to_le_bytes();
    let ct = encrypt_aead(key, &nonce, &plaintext, &aad)?;
    *seq = seq
        .checked_add(1)
        .ok_or_else(|| "Sequence overflow".to_string())?;

    let frame_len = 24 + ct.len();
    if frame_len > P2P_MAX_FRAME_LEN {
        return Err("Frame exceeds limit".to_string());
    }

    let mut raw = Vec::with_capacity(frame_len);
    raw.extend_from_slice(&nonce);
    raw.extend_from_slice(&ct);
    Ok(raw)
}

fn open_encrypted_packet(
    key: &[u8; 32],
    seq: &mut u64,
    raw: &[u8],
) -> Result<(u8, Zeroizing<Vec<u8>>), String> {
    if raw.len() < 24 + 16 + 1 || raw.len() > P2P_MAX_FRAME_LEN {
        return Err("Invalid frame length".to_string());
    }
    let mut nonce = [0u8; 24];
    nonce.copy_from_slice(&raw[..24]);
    let ct = &raw[24..];

    let aad = seq.to_le_bytes();
    let pt = decrypt_aead(key, &nonce, ct, &aad)?;
    *seq = seq
        .checked_add(1)
        .ok_or_else(|| "Sequence overflow".to_string())?;
    if pt.is_empty() {
        return Err("Empty encrypted frame".to_string());
    }
    let ftype = pt[0];
    let body = Zeroizing::new(pt[1..].to_vec());
    Ok((ftype, body))
}

fn write_encrypted_frame(
    stream: &mut TcpStream,
    key: &[u8; 32],
    seq: &mut u64,
    frame_type: u8,
    body: &[u8],
) -> Result<(), String> {
    let raw = build_encrypted_packet(key, seq, frame_type, body)?;
    let mut packet = Vec::with_capacity(4 + raw.len());
    packet.extend_from_slice(&(raw.len() as u32).to_be_bytes());
    packet.extend_from_slice(&raw);
    stream
        .write_all(&packet)
        .map_err(|e| format!("Send error: {e}"))?;
    stream.flush().map_err(|e| format!("Flush error: {e}"))
}

fn read_exact_frame_bytes(
    stream: &mut TcpStream,
    buf: &mut [u8],
    stop: Option<&AtomicBool>,
    allow_idle_before_first: bool,
) -> Result<(), String> {
    let mut read_total = 0usize;
    let deadline = Instant::now() + Duration::from_secs(20);
    while read_total < buf.len() {
        if let Some(flag) = stop {
            if flag.load(Ordering::Relaxed) {
                return Err("Session stopped".to_string());
            }
        }
        match stream.read(&mut buf[read_total..]) {
            Ok(0) => return Err("Connection closed".to_string()),
            Ok(n) => read_total += n,
            Err(e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                if allow_idle_before_first && read_total == 0 {
                    return Err(P2P_IDLE_TIMEOUT_ERR.to_string());
                }
                if Instant::now() >= deadline {
                    return Err("Recv frame timed out".to_string());
                }
            }
            Err(e) => return Err(format!("Recv error: {e}")),
        }
    }
    Ok(())
}

fn read_encrypted_frame(
    stream: &mut TcpStream,
    key: &[u8; 32],
    seq: &mut u64,
    stop: Option<&AtomicBool>,
    allow_idle_before_first: bool,
) -> Result<(u8, Zeroizing<Vec<u8>>), String> {
    let mut len_buf = [0u8; 4];
    read_exact_frame_bytes(stream, &mut len_buf, stop, allow_idle_before_first)?;
    let frame_len = u32::from_be_bytes(len_buf) as usize;
    if !(24 + 16 + 1..=P2P_MAX_FRAME_LEN).contains(&frame_len) {
        return Err("Invalid frame length".to_string());
    }
    let mut raw = vec![0u8; frame_len];
    read_exact_frame_bytes(stream, &mut raw, stop, false)?;
    open_encrypted_packet(key, seq, &raw)
}

#[cfg(target_os = "windows")]
fn dpapi_protect(plain: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let cb_len = u32::try_from(plain.len()).map_err(|_| "DPAPI input too large".to_string())?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: cb_len,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err("DPAPI protect failed".to_string());
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let res = slice.to_vec();
    unsafe {
        LocalFree(out_blob.pbData as *mut _);
    }
    Ok(res)
}

#[cfg(target_os = "windows")]
fn dpapi_unprotect(cipher: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let cb_len = u32::try_from(cipher.len()).map_err(|_| "DPAPI cipher too large".to_string())?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: cb_len,
        pbData: cipher.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err("DPAPI unprotect failed".to_string());
    }
    let out_len = out_blob.cbData as usize;
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_len) };
    let res = Zeroizing::new(slice.to_vec());
    unsafe {
        // Zero Windows DPAPI plaintext heap buffer before freeing it
        for i in 0..out_len {
            std::ptr::write_volatile(out_blob.pbData.add(i), 0);
        }
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
        LocalFree(out_blob.pbData as *mut _);
    }
    Ok(res)
}

fn ensure_history_key(hist_dir: &Path) -> Option<Zeroizing<[u8; 32]>> {
    let _ = ensure_private_dir(&hist_dir.join("blobs"));
    if !cfg!(test) {
        apply_vault_fs_protection(hist_dir, false);
    }
    let key_path = hist_dir.join("p2p.key");
    if key_path.is_file() {
        let raw = fs::read(&key_path).ok()?;
        #[cfg(target_os = "windows")]
        {
            if let Ok(unsealed) = dpapi_unprotect(&raw) {
                if unsealed.len() == 32 {
                    let mut arr = [0u8; 32];
                    arr.copy_from_slice(&unsealed);
                    return Some(Zeroizing::new(arr));
                }
            }
            return None;
        }
        #[cfg(not(target_os = "windows"))]
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600));
            }
            if raw.len() == 32 {
                let mut arr = [0u8; 32];
                arr.copy_from_slice(&raw);
                return Some(Zeroizing::new(arr));
            }
            return None;
        }
    }

    let key = Zeroizing::new(random_bytes::<32>());
    #[cfg(target_os = "windows")]
    {
        let sealed = dpapi_protect(&*key).ok()?;
        atomic_write(&key_path, &sealed).ok()?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        atomic_write(&key_path, &*key).ok()?;
    }
    Some(key)
}

fn convs_dir(hist_dir: &Path) -> PathBuf {
    hist_dir.join("convs")
}

fn conversation_file_path(hist_dir: &Path, conv_id: &str) -> PathBuf {
    let safe_id = sanitize_filename(conv_id);
    convs_dir(hist_dir).join(format!("{safe_id}.enc"))
}

fn delete_conversation_file(hist_dir: &Path, conv_id: &str) {
    let path = conversation_file_path(hist_dir, conv_id);
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
}

fn save_single_conversation(
    hist_dir: &Path,
    key: &[u8; 32],
    conv: &SavedP2pConversation,
) -> Result<(), String> {
    let dir = convs_dir(hist_dir);
    ensure_private_dir(&dir)?;
    let safe_id = sanitize_filename(&conv.id);
    let aad = format!("LP2P-CONV-V1|{safe_id}");
    let json = Zeroizing::new(serde_json::to_vec(conv).map_err(|e| e.to_string())?);
    let nonce = random_bytes::<24>();
    let ct = encrypt_aead(key, &nonce, &json, aad.as_bytes())?;
    let mut out = Vec::with_capacity(24 + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    atomic_write(&dir.join(format!("{safe_id}.enc")), &out)?;
    if !cfg!(test) {
        apply_vault_fs_protection(hist_dir, false);
    }
    Ok(())
}

fn load_legacy_history_file(hist_dir: &Path, key: &[u8; 32]) -> Vec<SavedP2pConversation> {
    let path = hist_dir.join("history.enc");
    let Ok(raw) = fs::read(&path) else {
        return Vec::new();
    };
    if raw.len() < 24 + 16 {
        return Vec::new();
    }
    let mut nonce = [0u8; 24];
    nonce.copy_from_slice(&raw[..24]);
    let Ok(pt) = decrypt_aead(key, &nonce, &raw[24..], b"LP2P-HISTORY-V1") else {
        return Vec::new();
    };
    serde_json::from_slice::<Vec<SavedP2pConversation>>(&pt).unwrap_or_default()
}

fn load_all_conversations(hist_dir: &Path, key: &[u8; 32]) -> Vec<SavedP2pConversation> {
    let mut loaded: Vec<SavedP2pConversation> = Vec::new();
    let dir = convs_dir(hist_dir);
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("enc") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(raw) = fs::read(&path) else {
                continue;
            };
            if raw.len() < 24 + 16 {
                continue;
            }
            let mut nonce = [0u8; 24];
            nonce.copy_from_slice(&raw[..24]);
            let aad = format!("LP2P-CONV-V1|{stem}");
            if let Ok(pt) = decrypt_aead(key, &nonce, &raw[24..], aad.as_bytes()) {
                if let Ok(conv) = serde_json::from_slice::<SavedP2pConversation>(&pt) {
                    if !loaded.iter().any(|c| c.id == conv.id) {
                        loaded.push(conv);
                    }
                }
            }
        }
    }

    // Auto-migrate legacy single-file history.enc once to per-conversation files
    let legacy_path = hist_dir.join("history.enc");
    if legacy_path.exists() {
        let legacy_convs = load_legacy_history_file(hist_dir, key);
        for conv in legacy_convs {
            if !loaded.iter().any(|c| c.id == conv.id) {
                let _ = save_single_conversation(hist_dir, key, &conv);
                loaded.push(conv);
            }
        }
        let _ = fs::remove_file(&legacy_path);
    }

    loaded.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    while loaded.len() > P2P_MAX_SAVED_CONVERSATIONS {
        if let Some(evicted) = loaded.pop() {
            for tr in &evicted.transfers {
                for att in &tr.attachments {
                    delete_encrypted_blob(hist_dir, &att.id);
                }
            }
            delete_conversation_file(hist_dir, &evicted.id);
        }
    }
    loaded
}

fn push_capped_message(messages: &mut Vec<P2pChatMessage>, msg: P2pChatMessage) {
    messages.push(msg);
    if messages.len() > P2P_MAX_SESSION_MESSAGES {
        let excess = messages.len() - P2P_MAX_SESSION_MESSAGES;
        messages.drain(..excess);
    }
}

fn push_capped_transfer(g: &mut P2pInner, item: P2pTransferItem) {
    g.transfers.insert(0, item);
    while g.transfers.len() > P2P_MAX_SESSION_TRANSFERS {
        if let Some(evicted) = g.transfers.pop() {
            for att in &evicted.attachments {
                g.incoming_blobs.remove(&att.id);
            }
            g.incoming_blobs.remove(&evicted.id);
        }
    }
}

fn valid_note_payload(
    id: &str,
    title: &str,
    content: &str,
    color: &str,
    checklist: &[ChecklistItem],
    attachments_len: usize,
) -> bool {
    id.len() <= 128
        && title.len() <= P2P_MAX_NOTE_TITLE_BYTES
        && content.len() <= P2P_MAX_NOTE_CONTENT_BYTES
        && color.len() <= 32
        && checklist.len() <= P2P_MAX_NOTE_CHECKLIST_ITEMS
        && checklist
            .iter()
            .all(|c| c.id.len() <= 128 && c.text.len() <= P2P_MAX_NOTE_CHECKLIST_ITEM_BYTES)
        && attachments_len <= P2P_MAX_NOTE_ATTACHMENTS
}

fn store_encrypted_blob(hist_dir: &Path, key: &[u8; 32], blob_id: &str, data: &[u8]) -> Result<(), String> {
    let blobs_dir = hist_dir.join("blobs");
    ensure_private_dir(&blobs_dir)?;
    let safe_id = sanitize_filename(blob_id);
    let aad = format!("LP2P-BLOB-V1|{safe_id}");
    let nonce = random_bytes::<24>();
    let ct = encrypt_aead(key, &nonce, data, aad.as_bytes())?;
    let mut out = Vec::with_capacity(24 + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    atomic_write(&blobs_dir.join(format!("{safe_id}.enc")), &out)
}

fn read_encrypted_blob(
    hist_dir: &Path,
    key: &[u8; 32],
    blob_id: &str,
) -> Result<Zeroizing<Vec<u8>>, String> {
    let safe_id = sanitize_filename(blob_id);
    let path = hist_dir.join("blobs").join(format!("{safe_id}.enc"));
    let raw = fs::read(&path).map_err(|e| format!("Arquivo criptografado indisponível no histórico: {e}"))?;
    if raw.len() < 24 + 16 {
        return Err("Blob do histórico inválido.".to_string());
    }
    let mut nonce = [0u8; 24];
    nonce.copy_from_slice(&raw[..24]);
    let aad = format!("LP2P-BLOB-V1|{safe_id}");
    decrypt_aead(key, &nonce, &raw[24..], aad.as_bytes())
}

fn delete_encrypted_blob(hist_dir: &Path, blob_id: &str) {
    let safe_id = sanitize_filename(blob_id);
    let path = hist_dir.join("blobs").join(format!("{safe_id}.enc"));
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
}

fn redact_transfer_for_disk(tr: &P2pTransferItem) -> P2pTransferItem {
    if !tr.source_is_vault {
        return tr.clone();
    }
    P2pTransferItem {
        id: tr.id.clone(),
        direction: tr.direction.clone(),
        kind: tr.kind.clone(),
        title: "🔒 Item do Cofre (protegido)".to_string(),
        note_content: String::new(),
        color: tr.color.clone(),
        is_checklist: false,
        checklist: Vec::new(),
        attachments: Vec::new(),
        size_bytes: tr.size_bytes,
        bytes_transferred: tr.bytes_transferred,
        done: tr.done,
        source_is_vault: true,
        saved_to: Some(
            tr.saved_to
                .clone()
                .unwrap_or_else(|| "vault_protected".to_string()),
        ),
    }
}

fn persist_active_conversation_locked(g: &mut P2pInner) {
    let Some(ref conv_id) = g.current_conv_id else {
        return;
    };
    if g.messages.is_empty() && g.transfers.is_empty() && g.peer_name.is_none() {
        return;
    }
    let now = Utc::now().to_rfc3339();
    let peer = g
        .peer_name
        .clone()
        .unwrap_or_else(|| "Peer".to_string());
    let disk_transfers: Vec<P2pTransferItem> =
        g.transfers.iter().map(redact_transfer_for_disk).collect();
    if let Some(pos) = g.conversations.iter().position(|c| &c.id == conv_id) {
        let c = &mut g.conversations[pos];
        c.peer_name = peer;
        c.last_room_code = g.pairing_code.clone();
        c.mode = g.mode.clone();
        c.updated_at = now;
        c.messages = g.messages.clone();
        c.transfers = disk_transfers;
    } else {
        g.conversations.insert(
            0,
            SavedP2pConversation {
                id: conv_id.clone(),
                peer_name: peer,
                last_room_code: g.pairing_code.clone(),
                mode: g.mode.clone(),
                created_at: now.clone(),
                updated_at: now,
                messages: g.messages.clone(),
                transfers: disk_transfers,
            },
        );
    }
    g.conversations
        .sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    while g.conversations.len() > P2P_MAX_SAVED_CONVERSATIONS {
        if let Some(evicted) = g.conversations.pop() {
            for tr in &evicted.transfers {
                for att in &tr.attachments {
                    delete_encrypted_blob(&g.hist_dir, &att.id);
                }
            }
            delete_conversation_file(&g.hist_dir, &evicted.id);
        }
    }
    if let Some(ref key) = g.hist_key {
        if let Some(active) = g.conversations.iter().find(|c| &c.id == conv_id) {
            let _ = save_single_conversation(&g.hist_dir, key, active);
        }
    }
}

type TransferPayload = (P2pTransferItem, Vec<(String, String, Zeroizing<Vec<u8>>)>);

impl P2pManager {
    fn lock_inner(&self) -> Result<MutexGuard<'_, P2pInner>, String> {
        self.inner
            .lock()
            .map_err(|_| "P2P state lock poisoned".to_string())
    }

    pub fn new(vault: Arc<VaultManager>) -> Result<Arc<Self>, String> {
        let hist_dir = {
            let vg = vault
                .inner
                .lock()
                .map_err(|_| "Vault lock poisoned".to_string())?;
            vg.data_dir.join("p2p_history")
        };
        let hist_key = ensure_history_key(&hist_dir);
        let conversations = hist_key
            .as_ref()
            .map(|k| load_all_conversations(&hist_dir, k))
            .unwrap_or_default();

        Ok(Arc::new(Self {
            vault,
            inner: Mutex::new(P2pInner {
                instance_id: Uuid::new_v4().to_string(),
                status: "idle".to_string(),
                mode: "online".to_string(),
                device_name: default_device_name(),
                port: P2P_DEFAULT_PORT,
                local_ips: detect_local_ips(),
                pairing_code: generate_pairing_code(),
                peer_name: None,
                sas_code: None,
                error: None,
                reconnect_prompt_room: None,
                reconnect_prompt_is_host: false,
                failed_auth_attempts: 0,
                discovered: HashMap::new(),
                messages: Vec::new(),
                transfers: Vec::new(),
                incoming_blobs: HashMap::new(),
                conversations,
                current_conv_id: None,
                hist_dir,
                hist_key,
                session_stop: None,
                out_tx: None,
                discovery_stop: None,
                app_handle: None,
                webrtc_session: None,
            }),
        }))
    }

    pub fn set_app_handle(&self, handle: AppHandle) {
        if let Ok(mut g) = self.inner.lock() {
            g.app_handle = Some(handle);
        }
    }

    pub fn snapshot(&self) -> P2pSnapshot {
        let Ok(mut g) = self.inner.lock() else {
            return P2pSnapshot {
                status: "idle".to_string(),
                mode: "online".to_string(),
                device_name: "LockPad".to_string(),
                port: P2P_DEFAULT_PORT,
                local_ips: Vec::new(),
                pairing_code: String::new(),
                peer_name: None,
                sas_code: None,
                error: Some("Estado P2P indisponível (lock poisoned).".to_string()),
                reconnect_prompt_room: None,
                reconnect_prompt_is_host: false,
                discovered_peers: Vec::new(),
                messages: Vec::new(),
                transfers: Vec::new(),
                conversations: Vec::new(),
            };
        };
        let now = Instant::now();
        g.discovered.retain(|_, p| {
            p.last_seen
                .map(|t| now.duration_since(t) < Duration::from_secs(8))
                .unwrap_or(false)
        });
        P2pSnapshot {
            status: g.status.clone(),
            mode: g.mode.clone(),
            device_name: g.device_name.clone(),
            port: g.port,
            local_ips: g.local_ips.clone(),
            pairing_code: g.pairing_code.clone(),
            peer_name: g.peer_name.clone(),
            sas_code: g.sas_code.clone(),
            error: g.error.clone(),
            reconnect_prompt_room: g.reconnect_prompt_room.clone(),
            reconnect_prompt_is_host: g.reconnect_prompt_is_host,
            discovered_peers: g.discovered.values().cloned().collect(),
            messages: g.messages.clone(),
            transfers: g.transfers.clone(),
            conversations: g.conversations.clone(),
        }
    }

    fn emit_update(&self) {
        let snap = self.snapshot();
        if let Ok(g) = self.inner.lock() {
            if let Some(app) = &g.app_handle {
                let _ = app.emit("p2p-updated", &snap);
            }
        }
    }

    pub fn ensure_lan_discovery(self: &Arc<Self>) {
        let already_running = {
            let Ok(g) = self.inner.lock() else {
                return;
            };
            g.discovery_stop
                .as_ref()
                .map(|s| !s.load(Ordering::Relaxed))
                .unwrap_or(false)
        };
        if already_running {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        {
            let Ok(mut g) = self.inner.lock() else {
                return;
            };
            g.discovery_stop = Some(stop.clone());
        }

        let mgr = self.clone();
        std::thread::spawn(move || {
            let recv_sock = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], P2P_DISCOVERY_PORT))).ok();
            if let Some(ref s) = recv_sock {
                let _ = s.set_read_timeout(Some(Duration::from_millis(600)));
            }
            let bcast_sock = UdpSocket::bind("0.0.0.0:0").ok();
            if let Some(ref s) = bcast_sock {
                let _ = s.set_broadcast(true);
            }

            let mut last_bcast = Instant::now() - Duration::from_secs(5);
            while !stop.load(Ordering::Relaxed) {
                if let Some(ref s) = bcast_sock {
                    if last_bcast.elapsed() >= Duration::from_secs(2) {
                        let beacon_opt = {
                            if let Ok(g) = mgr.inner.lock() {
                                if g.status == "hosting" && g.mode == "lan" {
                                    Some(LanBeacon {
                                        app: "lockpad-p2p-v1".to_string(),
                                        id: g.instance_id.clone(),
                                        name: g.device_name.clone(),
                                        port: g.port,
                                    })
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        };
                        if let Some(b) = beacon_opt {
                            if let Ok(json) = serde_json::to_vec(&b) {
                                let _ = s.send_to(
                                    &json,
                                    SocketAddr::from(([255, 255, 255, 255], P2P_DISCOVERY_PORT)),
                                );
                            }
                        }
                        last_bcast = Instant::now();
                    }
                }

                if let Some(ref s) = recv_sock {
                    let mut buf = [0u8; 512];
                    if let Ok((len, src)) = s.recv_from(&mut buf) {
                        if let Ok(b) = serde_json::from_slice::<LanBeacon>(&buf[..len]) {
                            if b.app == "lockpad-p2p-v1" && b.port > 0 {
                                let clean_id: String = b.id.chars().take(48).collect();
                                let clean_name: String = b.name.trim().chars().take(32).collect();
                                let changed = {
                                    if let Ok(mut g) = mgr.inner.lock() {
                                        if !clean_id.is_empty()
                                            && clean_id != g.instance_id
                                            && (g.discovered.contains_key(&clean_id)
                                                || g.discovered.len() < P2P_MAX_DISCOVERED_PEERS)
                                        {
                                            let peer = DiscoveredPeer {
                                                id: clean_id.clone(),
                                                name: if clean_name.is_empty() {
                                                    "Peer".to_string()
                                                } else {
                                                    clean_name
                                                },
                                                ip: src.ip().to_string(),
                                                port: b.port,
                                                last_seen: Some(Instant::now()),
                                            };
                                            g.discovered.insert(clean_id, peer);
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        false
                                    }
                                };
                                if changed {
                                    mgr.emit_update();
                                }
                            }
                        }
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(700));
                }
            }
        });
    }

    pub fn stop_session(self: &Arc<Self>, clear_history: bool) {
        let out_tx = {
            let Ok(mut g) = self.inner.lock() else {
                return;
            };
            persist_active_conversation_locked(&mut g);
            if let Some(stop) = g.session_stop.take() {
                stop.store(true, Ordering::Relaxed);
            }
            let tx = g.out_tx.take();
            g.webrtc_session = None;
            g.status = "idle".to_string();
            g.peer_name = None;
            g.sas_code = None;
            g.error = None;
            g.reconnect_prompt_room = None;
            g.failed_auth_attempts = 0;
            if clear_history {
                g.messages.clear();
                g.transfers.clear();
                g.incoming_blobs.clear();
                g.current_conv_id = None;
            }
            tx
        };
        if let Some(tx) = out_tx {
            let _ = tx.send(OutCommand::Disconnect);
        }
        self.emit_update();
    }

    pub fn start_host(
        self: &Arc<Self>,
        device_name: Option<String>,
        preferred_port: Option<u16>,
    ) -> Result<P2pSnapshot, String> {
        self.stop_session(true);
        self.ensure_lan_discovery();

        let requested = preferred_port.unwrap_or(P2P_DEFAULT_PORT);
        let listener = TcpListener::bind(("0.0.0.0", requested))
            .or_else(|_| TcpListener::bind(("0.0.0.0", 0)))
            .map_err(|e| format!("Falha ao abrir porta P2P: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Listener config error: {e}"))?;

        let actual_port = listener
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(requested);
        let code = generate_pairing_code();
        let stop = Arc::new(AtomicBool::new(false));
        let ips = detect_local_ips();

        {
            let mut g = self.lock_inner()?;
            if let Some(n) = device_name.filter(|s| !s.trim().is_empty()) {
                g.device_name = n.trim().chars().take(32).collect();
            }
            g.mode = "lan".to_string();
            g.port = actual_port;
            g.local_ips = ips;
            g.pairing_code = code;
            g.status = "hosting".to_string();
            g.error = None;
            g.failed_auth_attempts = 0;
            g.session_stop = Some(stop.clone());
        }
        self.emit_update();

        let mgr = self.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _addr)) => {
                        let _ = stream.set_nonblocking(false);
                        let (my_name, pin) = {
                            let Ok(g) = mgr.inner.lock() else {
                                break;
                            };
                            (g.device_name.clone(), g.pairing_code.clone())
                        };
                        match mgr.run_authenticated_session(stream, true, &my_name, &pin, stop.clone()) {
                            Ok(()) => {
                                if let Ok(mut g) = mgr.inner.lock() {
                                    if !stop.load(Ordering::Relaxed) && g.status == "connected" {
                                        g.status = "hosting".to_string();
                                        g.peer_name = None;
                                        g.sas_code = None;
                                        g.out_tx = None;
                                    }
                                }
                                mgr.emit_update();
                            }
                            Err(err) => {
                                if let Ok(mut g) = mgr.inner.lock() {
                                    g.failed_auth_attempts += 1;
                                    if g.failed_auth_attempts >= 5 {
                                        g.pairing_code = generate_pairing_code();
                                        g.failed_auth_attempts = 0;
                                        g.error = Some(
                                            "Muitas tentativas inválidas. Código de pareamento rotacionado por segurança."
                                                .to_string(),
                                        );
                                    } else if !stop.load(Ordering::Relaxed) {
                                        g.error = Some(err);
                                    }
                                    if !stop.load(Ordering::Relaxed) {
                                        g.status = "hosting".to_string();
                                        g.peer_name = None;
                                        g.sas_code = None;
                                        g.out_tx = None;
                                    }
                                }
                                mgr.emit_update();
                            }
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(120));
                    }
                    Err(_) => {
                        break;
                    }
                }
            }
        });

        Ok(self.snapshot())
    }

    pub fn connect_to_peer(
        self: &Arc<Self>,
        host: String,
        port: u16,
        pairing_code: String,
        device_name: Option<String>,
    ) -> Result<P2pSnapshot, String> {
        let host_trimmed = host.trim().to_string();
        if host_trimmed.is_empty() {
            return Err("Informe o IP ou endereço do computador.".to_string());
        }
        let norm_pin = normalize_pairing_code(&pairing_code);
        if norm_pin.len() < 6 {
            return Err("Informe o código de pareamento (mínimo 6 caracteres).".to_string());
        }

        self.stop_session(true);
        let stop = Arc::new(AtomicBool::new(false));
        let my_name = {
            let mut g = self.lock_inner()?;
            if let Some(n) = device_name.filter(|s| !s.trim().is_empty()) {
                g.device_name = n.trim().chars().take(32).collect();
            }
            g.mode = "lan".to_string();
            g.status = "connecting".to_string();
            g.error = None;
            g.session_stop = Some(stop.clone());
            g.device_name.clone()
        };
        self.emit_update();

        let target = format!("{host_trimmed}:{port}");
        let mgr = self.clone();
        std::thread::spawn(move || {
            let addr_res = target
                .to_socket_addrs()
                .ok()
                .and_then(|mut it| it.next());
            let stream = match addr_res {
                Some(addr) => match TcpStream::connect_timeout(&addr, Duration::from_secs(8)) {
                    Ok(s) => s,
                    Err(e) => {
                        if let Ok(mut g) = mgr.inner.lock() {
                            g.status = "idle".to_string();
                            g.error = Some(format!("Falha ao conectar em {target}: {e}"));
                        }
                        mgr.emit_update();
                        return;
                    }
                },
                None => {
                    if let Ok(mut g) = mgr.inner.lock() {
                        g.status = "idle".to_string();
                        g.error = Some(format!("Endereço P2P inválido: {target}"));
                    }
                    mgr.emit_update();
                    return;
                }
            };
            if let Err(err) = mgr.run_authenticated_session(stream, false, &my_name, &norm_pin, stop.clone()) {
                if let Ok(mut g) = mgr.inner.lock() {
                    if !stop.load(Ordering::Relaxed) {
                        g.status = "idle".to_string();
                        g.peer_name = None;
                        g.sas_code = None;
                        g.out_tx = None;
                        g.error = Some(err);
                    }
                }
            } else if let Ok(mut g) = mgr.inner.lock() {
                if !stop.load(Ordering::Relaxed) {
                    g.status = "idle".to_string();
                    g.peer_name = None;
                    g.sas_code = None;
                    g.out_tx = None;
                }
            }
            mgr.emit_update();
        });

        Ok(self.snapshot())
    }

    fn run_authenticated_session(
        self: &Arc<Self>,
        mut stream: TcpStream,
        i_am_host: bool,
        my_name: &str,
        pairing_code: &str,
        stop: Arc<AtomicBool>,
    ) -> Result<(), String> {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));

        let my_secret = StaticSecret::from(random_bytes::<32>());
        let my_pub = PublicKey::from(&my_secret).to_bytes();
        let my_salt = random_bytes::<16>();

        let (peer_pub, peer_salt, peer_name) = if i_am_host {
            let peer = recv_hello(&mut stream)?;
            send_hello(&mut stream, &my_pub, &my_salt, my_name)?;
            peer
        } else {
            send_hello(&mut stream, &my_pub, &my_salt, my_name)?;
            recv_hello(&mut stream)?
        };

        let (host_salt, guest_salt, host_name, guest_name) = if i_am_host {
            (&my_salt, &peer_salt, my_name, peer_name.as_str())
        } else {
            (&peer_salt, &my_salt, peer_name.as_str(), my_name)
        };

        let _ = stream.set_read_timeout(Some(Duration::from_secs(8)));
        let (tx_key, rx_key, sas) = derive_session_keys(
            &my_secret,
            &my_pub,
            &peer_pub,
            host_salt,
            guest_salt,
            host_name,
            guest_name,
            pairing_code,
            i_am_host,
        )?;

        let mut tx_seq = 0u64;
        let mut rx_seq = 0u64;
        write_encrypted_frame(&mut stream, &tx_key, &mut tx_seq, FRAME_AUTH_VERIFY, b"OK-LP2P-V1")?;
        let (vf_type, vf_body) =
            read_encrypted_frame(&mut stream, &rx_key, &mut rx_seq, Some(&stop), false)
                .map_err(|_| "Código de pareamento incorreto ou handshake rejeitado.".to_string())?;
        if vf_type != FRAME_AUTH_VERIFY || vf_body.as_slice() != b"OK-LP2P-V1" {
            return Err("Falha na verificação mútua de autenticidade.".to_string());
        }

        // Handshake succeeded: switch to non-timed-out / responsive polling read timeout
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));

        let mut write_stream = stream
            .try_clone()
            .map_err(|e| format!("Socket clone failed: {e}"))?;
        let (out_tx, out_rx) = mpsc::channel::<OutCommand>();

        {
            let mut g = self.lock_inner()?;
            if g.current_conv_id.is_none() {
                let conv_id = g
                    .conversations
                    .iter()
                    .find(|c| {
                        !g.pairing_code.is_empty()
                            && c.last_room_code.eq_ignore_ascii_case(&g.pairing_code)
                    })
                    .map(|c| c.id.clone())
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                g.current_conv_id = Some(conv_id);
            }
            g.status = "connected".to_string();
            g.peer_name = Some(peer_name.clone());
            g.sas_code = Some(sas);
            g.error = None;
            g.reconnect_prompt_room = None;
            g.failed_auth_attempts = 0;
            g.out_tx = Some(out_tx);
            persist_active_conversation_locked(&mut g);
        }
        self.emit_update();

        let writer_stop = stop.clone();
        let mgr_writer = self.clone();
        let writer_handle = std::thread::spawn(move || {
            let key = tx_key;
            let mut seq = tx_seq;
            while !writer_stop.load(Ordering::Relaxed) {
                match out_rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(cmd) => {
                        let is_disc = matches!(cmd, OutCommand::Disconnect);
                        let res = mgr_writer.process_out_command(
                            cmd,
                            CHUNK_SIZE,
                            &writer_stop,
                            &mut |ftype, body| {
                                write_encrypted_frame(&mut write_stream, &key, &mut seq, ftype, body)
                            },
                        );
                        if is_disc {
                            let _ = write_stream.shutdown(std::net::Shutdown::Both);
                            break;
                        }
                        if res.is_err() {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        while !stop.load(Ordering::Relaxed) {
            match read_encrypted_frame(&mut stream, &rx_key, &mut rx_seq, Some(&stop), true) {
                Ok((ftype, body)) => {
                    if !self.handle_incoming_frame(&peer_name, ftype, &body)? {
                        break;
                    }
                }
                Err(err) if err == P2P_IDLE_TIMEOUT_ERR => continue,
                Err(_) => break,
            }
        }

        let _ = writer_handle.join();
        Ok(())
    }

    fn process_out_command<F>(
        &self,
        cmd: OutCommand,
        chunk_size: usize,
        stop: &Arc<AtomicBool>,
        send_frame: &mut F,
    ) -> Result<(), String>
    where
        F: FnMut(u8, &[u8]) -> Result<(), String>,
    {
        match cmd {
            OutCommand::Chat { id, text, timestamp } => {
                let payload = WireChatPayload { id, text, timestamp };
                let bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
                send_frame(FRAME_CHAT_MSG, &bytes)?;
            }
            OutCommand::Note {
                transfer_id,
                title,
                content,
                color,
                is_checklist,
                checklist,
                source_is_vault,
                attachments,
            } => {
                let att_infos: Vec<P2pAttachmentInfo> = attachments
                    .iter()
                    .map(|a| P2pAttachmentInfo {
                        id: a.id.clone(),
                        name: a.name.clone(),
                        mime_type: a.mime_type.clone(),
                        kind: a.kind.clone(),
                        size_bytes: a.size_bytes,
                    })
                    .collect();
                let note_offer = WireNoteOfferPayload {
                    id: transfer_id.clone(),
                    title,
                    content,
                    color,
                    is_checklist,
                    checklist,
                    attachments: att_infos,
                    source_is_vault,
                };
                let bytes = serde_json::to_vec(&note_offer).map_err(|e| e.to_string())?;
                send_frame(FRAME_NOTE_OFFER, &bytes)?;
                for att in attachments {
                    self.stream_attachment_with(
                        chunk_size,
                        &transfer_id,
                        &att,
                        source_is_vault,
                        stop,
                        send_frame,
                    )?;
                }
                self.mark_transfer_done(&transfer_id);
            }
            OutCommand::StandaloneFile {
                transfer_id,
                att,
                source_is_vault,
            } => {
                self.stream_attachment_with(
                    chunk_size,
                    &transfer_id,
                    &att,
                    source_is_vault,
                    stop,
                    send_frame,
                )?;
                self.mark_transfer_done(&transfer_id);
            }
            OutCommand::Disconnect => {
                let _ = send_frame(FRAME_DISCONNECT, b"BYE");
            }
        }
        Ok(())
    }

    fn handle_incoming_frame(
        &self,
        peer_name: &str,
        ftype: u8,
        body: &[u8],
    ) -> Result<bool, String> {
        match ftype {
            FRAME_CHAT_MSG => {
                if let Ok(msg) = serde_json::from_slice::<WireChatPayload>(body) {
                    if msg.text.is_empty()
                        || msg.text.len() > P2P_MAX_CHAT_TEXT_BYTES
                        || msg.id.len() > 128
                        || msg.timestamp.len() > 64
                    {
                        return Ok(true);
                    }
                    let mut g = self.lock_inner()?;
                    push_capped_message(
                        &mut g.messages,
                        P2pChatMessage {
                            id: msg.id,
                            sender: peer_name.to_string(),
                            from_self: false,
                            text: msg.text,
                            timestamp: msg.timestamp,
                        },
                    );
                    persist_active_conversation_locked(&mut g);
                    drop(g);
                    self.emit_update();
                }
            }
            FRAME_NOTE_OFFER => {
                if let Ok(offer) = serde_json::from_slice::<WireNoteOfferPayload>(body) {
                    if !valid_note_payload(
                        &offer.id,
                        &offer.title,
                        &offer.content,
                        &offer.color,
                        &offer.checklist,
                        offer.attachments.len(),
                    ) {
                        return Ok(true);
                    }
                    let Some(total) = offer
                        .attachments
                        .iter()
                        .try_fold(0u64, |acc, a| acc.checked_add(a.size_bytes))
                    else {
                        return Ok(true);
                    };
                    if total > P2P_MAX_INCOMING_BYTES {
                        return Ok(true);
                    }
                    let done = offer.attachments.is_empty();
                    let mut g = self.lock_inner()?;
                    push_capped_transfer(
                        &mut g,
                        P2pTransferItem {
                            id: offer.id,
                            direction: "in".to_string(),
                            kind: "note".to_string(),
                            title: offer.title,
                            note_content: offer.content,
                            color: offer.color,
                            is_checklist: offer.is_checklist,
                            checklist: offer.checklist,
                            attachments: offer.attachments,
                            size_bytes: total,
                            bytes_transferred: 0,
                            done,
                            source_is_vault: offer.source_is_vault,
                            saved_to: None,
                        },
                    );
                    persist_active_conversation_locked(&mut g);
                    drop(g);
                    self.emit_update();
                }
            }
            FRAME_FILE_OFFER => {
                if let Ok(offer) = serde_json::from_slice::<WireFileOfferPayload>(body) {
                    if offer.size_bytes > P2P_MAX_INCOMING_BYTES
                        || offer.id.len() > 128
                        || offer.note_transfer_id.len() > 128
                        || offer.name.len() > 512
                        || offer.mime_type.len() > 128
                        || offer.kind.len() > 32
                    {
                        return Ok(true);
                    }
                    let mut g = self.lock_inner()?;
                    let active_ram_bytes: u64 = g
                        .incoming_blobs
                        .values()
                        .map(|b| {
                            if b.completed && !b.source_is_vault {
                                0
                            } else {
                                b.size_bytes
                            }
                        })
                        .sum();
                    if g.incoming_blobs.contains_key(&offer.id)
                        || active_ram_bytes.saturating_add(offer.size_bytes) > P2P_MAX_INCOMING_BYTES
                    {
                        return Ok(true);
                    }
                    g.incoming_blobs.insert(
                        offer.id.clone(),
                        IncomingBlob {
                            note_transfer_id: offer.note_transfer_id.clone(),
                            name: offer.name.clone(),
                            mime_type: offer.mime_type.clone(),
                            size_bytes: offer.size_bytes,
                            source_is_vault: offer.source_is_vault,
                            completed: false,
                            data: Zeroizing::new(Vec::new()),
                        },
                    );
                    if offer.note_transfer_id == offer.id {
                        push_capped_transfer(
                            &mut g,
                            P2pTransferItem {
                                id: offer.id.clone(),
                                direction: "in".to_string(),
                                kind: "file".to_string(),
                                title: offer.name.clone(),
                                note_content: String::new(),
                                color: if offer.source_is_vault {
                                    "emerald".to_string()
                                } else {
                                    "indigo".to_string()
                                },
                                is_checklist: false,
                                checklist: vec![],
                                attachments: vec![P2pAttachmentInfo {
                                    id: offer.id,
                                    name: offer.name,
                                    mime_type: offer.mime_type,
                                    kind: offer.kind,
                                    size_bytes: offer.size_bytes,
                                }],
                                size_bytes: offer.size_bytes,
                                bytes_transferred: 0,
                                done: false,
                                source_is_vault: offer.source_is_vault,
                                saved_to: None,
                            },
                        );
                    }
                    drop(g);
                    self.emit_update();
                }
            }
            FRAME_FILE_CHUNK => {
                if body.len() >= 2 {
                    let id_len = u16::from_be_bytes([body[0], body[1]]) as usize;
                    if body.len() >= 2 + id_len {
                        let fid = String::from_utf8_lossy(&body[2..2 + id_len]).to_string();
                        let chunk = &body[2 + id_len..];
                        let mut emit_now = false;
                        if let Ok(mut g) = self.inner.lock() {
                            let mut note_tid: Option<String> = None;
                            if let Some(blob) = g.incoming_blobs.get_mut(&fid) {
                                if !blob.completed
                                    && (blob.data.len() as u64) + (chunk.len() as u64)
                                        <= blob.size_bytes.min(P2P_MAX_INCOMING_BYTES)
                                {
                                    blob.data.extend_from_slice(chunk);
                                    note_tid = Some(blob.note_transfer_id.clone());
                                }
                            }
                            if let Some(tid) = note_tid {
                                if let Some(tr) = g.transfers.iter_mut().find(|t| t.id == tid) {
                                    tr.bytes_transferred += chunk.len() as u64;
                                    emit_now = tr.bytes_transferred % (CHUNK_SIZE as u64 * 2)
                                        < (chunk.len() as u64)
                                        || tr.bytes_transferred >= tr.size_bytes;
                                }
                            }
                        }
                        if emit_now {
                            self.emit_update();
                        }
                    }
                }
            }
            FRAME_FILE_END => {
                if let Ok(end) = serde_json::from_slice::<WireFileEndPayload>(body) {
                    // Snapshot blob metadata & release lock BEFORE disk I/O + encryption
                    let disk_task = {
                        let mut g = self.lock_inner()?;
                        if let Some(blob) = g.incoming_blobs.get_mut(&end.id) {
                            blob.completed = true;
                            let tid = blob.note_transfer_id.clone();
                            let is_vault = blob.source_is_vault;
                            let bytes = if !is_vault {
                                Some(blob.data.clone())
                            } else {
                                None
                            };
                            Some((tid, is_vault, g.hist_dir.clone(), g.hist_key.clone(), bytes))
                        } else {
                            None
                        }
                    };

                    if let Some((tid, is_vault, hist_dir, hist_key, bytes_opt)) = disk_task {
                        let mut archived_to_disk = false;
                        if !is_vault {
                            if let (Some(ref key), Some(ref raw_bytes)) = (hist_key, bytes_opt) {
                                archived_to_disk =
                                    store_encrypted_blob(&hist_dir, key, &end.id, raw_bytes).is_ok();
                            }
                        }
                        let mut g = self.lock_inner()?;
                        if archived_to_disk {
                            if let Some(b) = g.incoming_blobs.get_mut(&end.id) {
                                // Free non-vault attachment from RAM now that encrypted copy is on disk
                                b.data = Zeroizing::new(Vec::new());
                            }
                        }
                        let all_done = g
                            .transfers
                            .iter()
                            .find(|t| t.id == tid)
                            .map(|tr| {
                                tr.attachments.iter().all(|a| {
                                    g.incoming_blobs
                                        .get(&a.id)
                                        .map(|b| b.completed)
                                        .unwrap_or(false)
                                })
                            })
                            .unwrap_or(false);
                        if let Some(tr) = g.transfers.iter_mut().find(|t| t.id == tid) {
                            if all_done || tid == end.id {
                                tr.done = true;
                            }
                        }
                        persist_active_conversation_locked(&mut g);
                    }
                    self.emit_update();
                }
            }
            FRAME_DISCONNECT => return Ok(false),
            _ => {}
        }
        Ok(true)
    }

    pub fn start_online_host(
        self: &Arc<Self>,
        device_name: Option<String>,
        existing_room: Option<String>,
    ) -> P2pSnapshot {
        let same_room = existing_room
            .as_ref()
            .map(|r| normalize_pairing_code(r))
            .filter(|n| n.len() >= 6);
        let clear_live = match &same_room {
            Some(n) => {
                let Ok(g) = self.inner.lock() else {
                    return self.snapshot();
                };
                normalize_pairing_code(&g.pairing_code) != *n
            }
            None => true,
        };
        self.stop_session(clear_live);
        let code = existing_room
            .filter(|s| normalize_pairing_code(s).len() >= 6)
            .map(|s| s.trim().to_uppercase())
            .unwrap_or_else(generate_online_room_code);
        let stop = Arc::new(AtomicBool::new(false));
        {
            let Ok(mut g) = self.inner.lock() else {
                return self.snapshot();
            };
            if let Some(n) = device_name.filter(|s| !s.trim().is_empty()) {
                g.device_name = n.trim().chars().take(32).collect();
            }
            if !clear_live && g.messages.is_empty() && g.transfers.is_empty() {
                if let Some(conv) = g
                    .conversations
                    .iter()
                    .find(|c| normalize_pairing_code(&c.last_room_code) == normalize_pairing_code(&code))
                    .cloned()
                {
                    g.current_conv_id = Some(conv.id);
                    g.messages = conv.messages;
                    g.transfers = conv.transfers;
                }
            }
            g.mode = "online".to_string();
            g.pairing_code = code;
            g.status = "hosting".to_string();
            g.peer_name = None;
            g.sas_code = None;
            g.error = None;
            g.reconnect_prompt_room = None;
            g.failed_auth_attempts = 0;
            g.session_stop = Some(stop);
        }
        self.emit_update();
        self.snapshot()
    }

    pub fn start_online_connect(
        self: &Arc<Self>,
        room_code: String,
        device_name: Option<String>,
    ) -> Result<P2pSnapshot, String> {
        let norm = normalize_pairing_code(&room_code);
        if norm.len() < 6 {
            return Err("Informe o código da sala (ex: LP-ABCD-EFGH).".to_string());
        }
        let same_room = {
            let g = self.lock_inner()?;
            normalize_pairing_code(&g.pairing_code) == norm
        };
        self.stop_session(!same_room);
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut g = self.lock_inner()?;
            if let Some(n) = device_name.filter(|s| !s.trim().is_empty()) {
                g.device_name = n.trim().chars().take(32).collect();
            }
            let clean_code = room_code.trim().to_uppercase();
            if same_room && g.messages.is_empty() && g.transfers.is_empty() {
                if let Some(conv) = g
                    .conversations
                    .iter()
                    .find(|c| normalize_pairing_code(&c.last_room_code) == norm)
                    .cloned()
                {
                    g.current_conv_id = Some(conv.id);
                    g.messages = conv.messages;
                    g.transfers = conv.transfers;
                }
            }
            g.mode = "online".to_string();
            g.pairing_code = clean_code;
            g.status = "connecting".to_string();
            g.peer_name = None;
            g.sas_code = None;
            g.error = None;
            g.reconnect_prompt_room = None;
            g.failed_auth_attempts = 0;
            g.session_stop = Some(stop);
        }
        self.emit_update();
        Ok(self.snapshot())
    }

    pub fn webrtc_channel_open(
        self: &Arc<Self>,
        i_am_host: bool,
        room_code: String,
    ) -> Result<Vec<u8>, String> {
        let my_secret = StaticSecret::from(random_bytes::<32>());
        let my_pub = PublicKey::from(&my_secret).to_bytes();
        let my_salt = random_bytes::<16>();
        let my_name = {
            let mut g = self.lock_inner()?;
            let name = g.device_name.clone();
            g.webrtc_session = Some(WebrtcCryptoSession {
                i_am_host,
                my_name: name.clone(),
                room_code,
                my_secret,
                my_pub,
                my_salt,
                peer_name: None,
                tx_key: None,
                rx_key: None,
                tx_seq: 0,
                rx_seq: 0,
                sas: None,
                auth_verified: false,
            });
            name
        };
        Ok(build_hello_bytes(&my_pub, &my_salt, &my_name))
    }

    pub fn webrtc_recv_packet(self: &Arc<Self>, packet: Vec<u8>) -> Result<(), String> {
        // Phase 1: Hello -> derive keys + emit FRAME_AUTH_VERIFY
        // Phase 2: Verify peer's FRAME_AUTH_VERIFY -> mark connected + spawn writer thread
        // Phase 3: Dispatch decrypted application frame
        enum Action {
            EmitTx(Vec<u8>),
            ConnectedAndEmit {
                app: Option<AppHandle>,
                out_rx: mpsc::Receiver<OutCommand>,
                tx_key: Zeroizing<[u8; 32]>,
                tx_seq: u64,
                stop: Arc<AtomicBool>,
            },
            HandleFrame {
                peer_name: String,
                ftype: u8,
                body: Zeroizing<Vec<u8>>,
            },
        }

        let action = {
            let mut g = self.lock_inner()?;
            let sess = g
                .webrtc_session
                .as_mut()
                .ok_or_else(|| "Sessão WebRTC inativa.".to_string())?;

            if sess.peer_name.is_none() {
                let (peer_pub, peer_salt, peer_name) = parse_hello_bytes(&packet)?;
                let (host_salt, guest_salt, host_name, guest_name) = if sess.i_am_host {
                    (&sess.my_salt, &peer_salt, sess.my_name.as_str(), peer_name.as_str())
                } else {
                    (&peer_salt, &sess.my_salt, peer_name.as_str(), sess.my_name.as_str())
                };
                let (tx_key, rx_key, sas) = derive_session_keys(
                    &sess.my_secret,
                    &sess.my_pub,
                    &peer_pub,
                    host_salt,
                    guest_salt,
                    host_name,
                    guest_name,
                    &sess.room_code,
                    sess.i_am_host,
                )?;
                let mut tx_seq = sess.tx_seq;
                let verify_pkt =
                    build_encrypted_packet(&tx_key, &mut tx_seq, FRAME_AUTH_VERIFY, b"OK-LP2P-V1")?;
                sess.tx_seq = tx_seq;
                sess.tx_key = Some(tx_key);
                sess.rx_key = Some(rx_key);
                sess.sas = Some(sas);
                sess.peer_name = Some(peer_name);
                Action::EmitTx(verify_pkt)
            } else if !sess.auth_verified {
                let rx_key = sess
                    .rx_key
                    .as_ref()
                    .ok_or_else(|| "Missing RX key".to_string())?;
                let (vf_type, vf_body) =
                    open_encrypted_packet(rx_key, &mut sess.rx_seq, &packet)
                        .map_err(|_| "Código da sala incorreto ou handshake rejeitado.".to_string())?;
                if vf_type != FRAME_AUTH_VERIFY || vf_body.as_slice() != b"OK-LP2P-V1" {
                    return Err("Falha na verificação mútua de autenticidade.".to_string());
                }
                sess.auth_verified = true;
                let peer_name = sess.peer_name.clone();
                let sas = sess.sas.clone();
                let tx_key = sess
                    .tx_key
                    .clone()
                    .ok_or_else(|| "Missing TX key".to_string())?;
                let tx_seq = sess.tx_seq;
                let (out_tx, out_rx) = mpsc::channel::<OutCommand>();
                if let Some(prev_stop) = g.session_stop.take() {
                    prev_stop.store(true, Ordering::Relaxed);
                }
                let stop = Arc::new(AtomicBool::new(false));
                g.session_stop = Some(stop.clone());
                if g.current_conv_id.is_none() {
                    let conv_id = g
                        .conversations
                        .iter()
                        .find(|c| {
                            !g.pairing_code.is_empty()
                                && c.last_room_code.eq_ignore_ascii_case(&g.pairing_code)
                        })
                        .map(|c| c.id.clone())
                        .unwrap_or_else(|| Uuid::new_v4().to_string());
                    g.current_conv_id = Some(conv_id);
                }
                g.status = "connected".to_string();
                g.peer_name = peer_name;
                g.sas_code = sas;
                g.error = None;
                g.reconnect_prompt_room = None;
                g.failed_auth_attempts = 0;
                g.out_tx = Some(out_tx);
                persist_active_conversation_locked(&mut g);
                let app = g.app_handle.clone();
                Action::ConnectedAndEmit {
                    app,
                    out_rx,
                    tx_key,
                    tx_seq,
                    stop,
                }
            } else {
                let rx_key = sess
                    .rx_key
                    .as_ref()
                    .ok_or_else(|| "Missing RX key".to_string())?;
                let (ftype, body) = open_encrypted_packet(rx_key, &mut sess.rx_seq, &packet)?;
                let peer_name = sess
                    .peer_name
                    .clone()
                    .unwrap_or_else(|| "Peer".to_string());
                Action::HandleFrame {
                    peer_name,
                    ftype,
                    body,
                }
            }
        };

        match action {
            Action::EmitTx(pkt) => {
                if let Ok(g) = self.inner.lock() {
                    if let Some(app) = &g.app_handle {
                        let _ = app.emit("p2p-webrtc-tx", pkt);
                    }
                }
            }
            Action::ConnectedAndEmit {
                app,
                out_rx,
                tx_key,
                mut tx_seq,
                stop,
            } => {
                self.emit_update();
                let mgr_writer = self.clone();
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        match out_rx.recv_timeout(Duration::from_millis(250)) {
                            Ok(cmd) => {
                                let is_disc = matches!(cmd, OutCommand::Disconnect);
                                let res = mgr_writer.process_out_command(
                                    cmd,
                                    WEBRTC_CHUNK_SIZE,
                                    &stop,
                                    &mut |ftype, body| {
                                        let pkt = build_encrypted_packet(
                                            &tx_key,
                                            &mut tx_seq,
                                            ftype,
                                            body,
                                        )?;
                                        if let Some(ref handle) = app {
                                            handle
                                                .emit("p2p-webrtc-tx", pkt)
                                                .map_err(|e| format!("Emit TX error: {e}"))?;
                                        }
                                        Ok(())
                                    },
                                );
                                if is_disc || res.is_err() {
                                    break;
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    }
                });
            }
            Action::HandleFrame {
                peer_name,
                ftype,
                body,
            } => {
                if !self.handle_incoming_frame(&peer_name, ftype, &body)? {
                    if let Ok(g) = self.inner.lock() {
                        if let Some(ref app) = g.app_handle {
                            let _ = app.emit("p2p-clean-bye", ());
                        }
                    }
                    self.webrtc_channel_closed();
                }
            }
        }
        Ok(())
    }

    pub fn mark_reconnecting(self: &Arc<Self>) -> P2pSnapshot {
        if let Ok(mut g) = self.inner.lock() {
            persist_active_conversation_locked(&mut g);
            if let Some(stop) = g.session_stop.take() {
                stop.store(true, Ordering::Relaxed);
            }
            g.out_tx = None;
            g.webrtc_session = None;
            g.status = "reconnecting".to_string();
            g.error = None;
            g.reconnect_prompt_room = None;
        }
        self.emit_update();
        self.snapshot()
    }

    pub fn webrtc_drop_fallback(self: &Arc<Self>, was_host: bool, err: String) {
        if let Ok(mut g) = self.inner.lock() {
            persist_active_conversation_locked(&mut g);
            if let Some(stop) = g.session_stop.take() {
                stop.store(true, Ordering::Relaxed);
            }
            g.out_tx = None;
            g.webrtc_session = None;
            g.status = if was_host {
                "hosting".to_string()
            } else {
                "idle".to_string()
            };
            g.reconnect_prompt_room = if g.pairing_code.is_empty() {
                None
            } else {
                Some(g.pairing_code.clone())
            };
            g.reconnect_prompt_is_host = was_host;
            g.peer_name = None;
            g.sas_code = None;
            g.error = Some(err);
            g.messages.clear();
            g.transfers.clear();
            g.incoming_blobs.clear();
            g.current_conv_id = None;
        }
        self.emit_update();
    }

    pub fn dismiss_reconnect_prompt(self: &Arc<Self>) -> P2pSnapshot {
        if let Ok(mut g) = self.inner.lock() {
            g.reconnect_prompt_room = None;
            g.error = None;
        }
        self.emit_update();
        self.snapshot()
    }

    pub fn delete_conversation(self: &Arc<Self>, conv_id: String) -> P2pSnapshot {
        if let Ok(mut g) = self.inner.lock() {
            if let Some(pos) = g.conversations.iter().position(|c| c.id == conv_id) {
                let removed = g.conversations.remove(pos);
                for tr in &removed.transfers {
                    for att in &tr.attachments {
                        delete_encrypted_blob(&g.hist_dir, &att.id);
                    }
                }
                delete_conversation_file(&g.hist_dir, &conv_id);
            }
            if g.current_conv_id.as_deref() == Some(&conv_id) && g.status == "idle" {
                g.messages.clear();
                g.transfers.clear();
                g.incoming_blobs.clear();
                g.current_conv_id = None;
            }
        }
        self.emit_update();
        self.snapshot()
    }

    pub fn wipe_all_history(self: &Arc<Self>) {
        if let Ok(mut g) = self.inner.lock() {
            let drained: Vec<SavedP2pConversation> = std::mem::take(&mut g.conversations);
            for conv in drained {
                for tr in &conv.transfers {
                    for att in &tr.attachments {
                        delete_encrypted_blob(&g.hist_dir, &att.id);
                    }
                }
            }
            let convs_path = convs_dir(&g.hist_dir);
            if convs_path.exists() {
                let _ = fs::remove_dir_all(&convs_path);
            }
            let hist_file = g.hist_dir.join("history.enc");
            if hist_file.exists() {
                let _ = fs::remove_file(&hist_file);
            }
            // Cryptographic erasure: removing the master key renders any remaining ciphertext unreadable
            let key_file = g.hist_dir.join("p2p.key");
            if key_file.exists() {
                let _ = fs::remove_file(&key_file);
            }
            g.hist_key = ensure_history_key(&g.hist_dir);
            if g.status == "idle" {
                g.messages.clear();
                g.transfers.clear();
                g.incoming_blobs.clear();
                g.current_conv_id = None;
            }
        }
        self.emit_update();
    }

    pub fn webrtc_channel_closed(self: &Arc<Self>) {
        let mut changed = false;
        if let Ok(mut g) = self.inner.lock() {
            persist_active_conversation_locked(&mut g);
            if g.mode == "online" {
                let was_host = g
                    .webrtc_session
                    .as_ref()
                    .map(|s| s.i_am_host)
                    .unwrap_or(g.status == "hosting");
                if let Some(stop) = g.session_stop.take() {
                    stop.store(true, Ordering::Relaxed);
                }
                g.out_tx = None;
                g.webrtc_session = None;
                if g.status != "idle" {
                    g.status = if was_host {
                        "hosting".to_string()
                    } else {
                        "idle".to_string()
                    };
                    g.peer_name = None;
                    g.sas_code = None;
                    changed = true;
                }
            }
        }
        if changed {
            self.emit_update();
        }
    }

    pub fn webrtc_set_error(self: &Arc<Self>, err: String) {
        if let Ok(mut g) = self.inner.lock() {
            persist_active_conversation_locked(&mut g);
            let was_host = g
                .webrtc_session
                .as_ref()
                .map(|s| s.i_am_host)
                .unwrap_or(false);
            if let Some(stop) = g.session_stop.take() {
                stop.store(true, Ordering::Relaxed);
            }
            g.out_tx = None;
            g.webrtc_session = None;
            g.status = if was_host {
                "hosting".to_string()
            } else {
                "idle".to_string()
            };
            g.peer_name = None;
            g.sas_code = None;
            g.error = Some(err);
        }
        self.emit_update();
    }

    fn stream_attachment_with<F>(
        &self,
        chunk_size: usize,
        note_transfer_id: &str,
        att: &OutAttachmentSpec,
        source_is_vault: bool,
        stop: &Arc<AtomicBool>,
        send_frame: &mut F,
    ) -> Result<(), String>
    where
        F: FnMut(u8, &[u8]) -> Result<(), String>,
    {
        let offer = WireFileOfferPayload {
            id: att.id.clone(),
            note_transfer_id: note_transfer_id.to_string(),
            name: att.name.clone(),
            mime_type: att.mime_type.clone(),
            kind: att.kind.clone(),
            size_bytes: att.size_bytes,
            source_is_vault,
        };
        let offer_bytes = serde_json::to_vec(&offer).map_err(|e| e.to_string())?;
        send_frame(FRAME_FILE_OFFER, &offer_bytes)?;

        let id_bytes = att.id.as_bytes();
        let mut sent = 0u64;

        match &att.source {
            OutAttachmentSource::PublicFile(path) => {
                let mut f = File::open(path).map_err(|e| format!("Open file failed: {e}"))?;
                let mut buf = vec![0u8; chunk_size];
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return Err("Cancelled".to_string());
                    }
                    let n = f.read(&mut buf).map_err(|e| format!("Read file failed: {e}"))?;
                    if n == 0 {
                        break;
                    }
                    let mut packet = Vec::with_capacity(2 + id_bytes.len() + n);
                    packet.extend_from_slice(&(id_bytes.len() as u16).to_be_bytes());
                    packet.extend_from_slice(id_bytes);
                    packet.extend_from_slice(&buf[..n]);
                    send_frame(FRAME_FILE_CHUNK, &packet)?;
                    sent += n as u64;
                    self.add_transfer_progress(note_transfer_id, sent);
                }
            }
            OutAttachmentSource::VaultBlob { file_id } => {
                let total = att.size_bytes;
                let mut offset = 0u64;
                while offset < total {
                    if stop.load(Ordering::Relaxed) {
                        return Err("Cancelled".to_string());
                    }
                    let end = (offset + chunk_size as u64 - 1).min(total - 1);
                    let (_mime, _tot, pt_chunk) = self.vault.read_blob_range(file_id, offset, end)?;
                    let mut packet = Vec::with_capacity(2 + id_bytes.len() + pt_chunk.len());
                    packet.extend_from_slice(&(id_bytes.len() as u16).to_be_bytes());
                    packet.extend_from_slice(id_bytes);
                    packet.extend_from_slice(&pt_chunk);
                    send_frame(FRAME_FILE_CHUNK, &packet)?;
                    let chunk_len = pt_chunk.len() as u64;
                    offset += chunk_len;
                    sent += chunk_len;
                    self.add_transfer_progress(note_transfer_id, sent);
                }
            }
        }

        let end_bytes = serde_json::to_vec(&WireFileEndPayload { id: att.id.clone() })
            .map_err(|e| e.to_string())?;
        send_frame(FRAME_FILE_END, &end_bytes)?;
        Ok(())
    }

    fn add_transfer_progress(&self, transfer_id: &str, bytes: u64) {
        if let Ok(mut g) = self.inner.lock() {
            if let Some(tr) = g.transfers.iter_mut().find(|t| t.id == transfer_id) {
                tr.bytes_transferred = bytes.min(tr.size_bytes);
            }
        }
        self.emit_update();
    }

    fn archive_out_attachment(&self, spec: &OutAttachmentSpec, source_is_vault: bool) {
        // Vault secrets must never be persisted to P2P disk history outside the Argon2id Vault
        if source_is_vault {
            return;
        }
        let Ok((hist_dir, hist_key)) = self
            .inner
            .lock()
            .map(|g| (g.hist_dir.clone(), g.hist_key.clone()))
        else {
            return;
        };
        let Some(ref key) = hist_key else {
            return;
        };
        if let OutAttachmentSource::PublicFile(path) = &spec.source {
            if let Ok(raw) = fs::read(path) {
                let bytes = Zeroizing::new(raw);
                let _ = store_encrypted_blob(&hist_dir, key, &spec.id, &bytes);
            }
        }
    }

    fn mark_transfer_done(&self, transfer_id: &str) {
        if let Ok(mut g) = self.inner.lock() {
            if let Some(tr) = g.transfers.iter_mut().find(|t| t.id == transfer_id) {
                tr.bytes_transferred = tr.size_bytes;
                tr.done = true;
            }
            persist_active_conversation_locked(&mut g);
        }
        self.emit_update();
    }

    pub fn send_chat(&self, text: String) -> Result<P2pSnapshot, String> {
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            return Err("Mensagem vazia.".to_string());
        }
        if trimmed.len() > P2P_MAX_CHAT_TEXT_BYTES {
            return Err("Mensagem excede o limite de 64 KiB.".to_string());
        }
        let id = Uuid::new_v4().to_string();
        let ts = Utc::now().to_rfc3339();
        let tx = {
            let mut g = self.lock_inner()?;
            if g.status != "connected" {
                return Err("Nenhum peer conectado.".to_string());
            }
            let sender = g.device_name.clone();
            push_capped_message(
                &mut g.messages,
                P2pChatMessage {
                    id: id.clone(),
                    sender,
                    from_self: true,
                    text: trimmed.clone(),
                    timestamp: ts.clone(),
                },
            );
            persist_active_conversation_locked(&mut g);
            g.out_tx.clone()
        };
        if let Some(tx) = tx {
            tx.send(OutCommand::Chat {
                id,
                text: trimmed,
                timestamp: ts,
            })
            .map_err(|_| "Conexão encerrada.".to_string())?;
        }
        self.emit_update();
        Ok(self.snapshot())
    }

    pub fn send_note(&self, note: StickyNote, from_vault: bool) -> Result<P2pSnapshot, String> {
        if !valid_note_payload(
            &note.id,
            &note.title,
            &note.content,
            &note.color,
            &note.checklist,
            note.attachments.len(),
        ) {
            return Err("Nota excede os limites de tamanho suportados no P2P.".to_string());
        }
        if from_vault && !self.vault.status()?.unlocked {
            return Err("Cofre bloqueado.".to_string());
        }
        let transfer_id = Uuid::new_v4().to_string();
        let mut specs: Vec<OutAttachmentSpec> = Vec::new();
        for att in &note.attachments {
            if from_vault {
                let vf = self.vault.get_file_meta(&att.id)?;
                specs.push(OutAttachmentSpec {
                    id: Uuid::new_v4().to_string(),
                    name: vf.name,
                    mime_type: vf.mime_type,
                    kind: vf.kind,
                    size_bytes: vf.size_bytes,
                    source: OutAttachmentSource::VaultBlob { file_id: vf.id },
                });
            } else {
                let p = self.vault.public_file_path(&att.stored_name)?;
                if p.is_file() {
                    let size_bytes = fs::metadata(&p).map(|m| m.len()).unwrap_or(att.size_bytes);
                    specs.push(OutAttachmentSpec {
                        id: Uuid::new_v4().to_string(),
                        name: att.name.clone(),
                        mime_type: att.mime_type.clone(),
                        kind: att.kind.clone(),
                        size_bytes,
                        source: OutAttachmentSource::PublicFile(p),
                    });
                }
            }
        }

        let total: u64 = specs.iter().map(|s| s.size_bytes).sum();
        let att_infos: Vec<P2pAttachmentInfo> = specs
            .iter()
            .map(|a| P2pAttachmentInfo {
                id: a.id.clone(),
                name: a.name.clone(),
                mime_type: a.mime_type.clone(),
                kind: a.kind.clone(),
                size_bytes: a.size_bytes,
            })
            .collect();

        let tx = {
            let mut g = self.lock_inner()?;
            if g.status != "connected" {
                return Err("Nenhum peer conectado.".to_string());
            }
            push_capped_transfer(
                &mut g,
                P2pTransferItem {
                    id: transfer_id.clone(),
                    direction: "out".to_string(),
                    kind: "note".to_string(),
                    title: if note.title.trim().is_empty() {
                        "Nota compartilhada".to_string()
                    } else {
                        note.title.clone()
                    },
                    note_content: note.content.clone(),
                    color: note.color.clone(),
                    is_checklist: note.is_checklist,
                    checklist: note.checklist.clone(),
                    attachments: att_infos,
                    size_bytes: total,
                    bytes_transferred: 0,
                    done: specs.is_empty(),
                    source_is_vault: from_vault,
                    saved_to: None,
                },
            );
            persist_active_conversation_locked(&mut g);
            g.out_tx.clone()
        };

        for spec in &specs {
            self.archive_out_attachment(spec, from_vault);
        }

        if let Some(tx) = tx {
            tx.send(OutCommand::Note {
                transfer_id,
                title: note.title,
                content: note.content,
                color: note.color,
                is_checklist: note.is_checklist,
                checklist: note.checklist,
                source_is_vault: from_vault,
                attachments: specs,
            })
            .map_err(|_| "Conexão encerrada.".to_string())?;
        }
        self.emit_update();
        Ok(self.snapshot())
    }

    pub fn send_local_files(&self, paths: Vec<String>) -> Result<P2pSnapshot, String> {
        let tx = {
            let g = self.lock_inner()?;
            if g.status != "connected" {
                return Err("Nenhum peer conectado.".to_string());
            }
            g.out_tx.clone()
        };
        let Some(tx) = tx else {
            return Err("Canal P2P indisponível.".to_string());
        };

        for raw in paths {
            let p = PathBuf::from(&raw);
            if !p.is_file() {
                continue;
            }
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("arquivo")
                .to_string();
            let size_bytes = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            if size_bytes > P2P_MAX_INCOMING_BYTES {
                return Err(format!("Arquivo '{name}' excede o limite de 512 MiB."));
            }
            let mime_type = mime_guess::from_path(&p)
                .first_or_octet_stream()
                .essence_str()
                .to_string();
            let kind = classify_mime(&mime_type, &name);
            let id = Uuid::new_v4().to_string();
            let spec = OutAttachmentSpec {
                id: id.clone(),
                name: name.clone(),
                mime_type: mime_type.clone(),
                kind: kind.clone(),
                size_bytes,
                source: OutAttachmentSource::PublicFile(p),
            };
            {
                let mut g = self.lock_inner()?;
                push_capped_transfer(
                    &mut g,
                    P2pTransferItem {
                        id: id.clone(),
                        direction: "out".to_string(),
                        kind: "file".to_string(),
                        title: name.clone(),
                        note_content: String::new(),
                        color: "indigo".to_string(),
                        is_checklist: false,
                        checklist: vec![],
                        attachments: vec![P2pAttachmentInfo {
                            id: id.clone(),
                            name,
                            mime_type,
                            kind,
                            size_bytes,
                        }],
                        size_bytes,
                        bytes_transferred: 0,
                        done: false,
                        source_is_vault: false,
                        saved_to: None,
                    },
                );
                persist_active_conversation_locked(&mut g);
            }
            self.archive_out_attachment(&spec, false);
            tx.send(OutCommand::StandaloneFile {
                transfer_id: id,
                att: spec,
                source_is_vault: false,
            })
            .map_err(|_| "Conexão encerrada.".to_string())?;
        }
        self.emit_update();
        Ok(self.snapshot())
    }

    pub fn send_vault_file(&self, file_id: String) -> Result<P2pSnapshot, String> {
        let vf = self.vault.get_file_meta(&file_id)?;
        if vf.size_bytes > P2P_MAX_INCOMING_BYTES {
            return Err("Arquivo do cofre excede o limite de 512 MiB.".to_string());
        }
        let id = Uuid::new_v4().to_string();
        let spec = OutAttachmentSpec {
            id: id.clone(),
            name: vf.name.clone(),
            mime_type: vf.mime_type.clone(),
            kind: vf.kind.clone(),
            size_bytes: vf.size_bytes,
            source: OutAttachmentSource::VaultBlob { file_id: vf.id },
        };
        let tx = {
            let mut g = self.lock_inner()?;
            if g.status != "connected" {
                return Err("Nenhum peer conectado.".to_string());
            }
            push_capped_transfer(
                &mut g,
                P2pTransferItem {
                    id: id.clone(),
                    direction: "out".to_string(),
                    kind: "file".to_string(),
                    title: vf.name.clone(),
                    note_content: String::new(),
                    color: "emerald".to_string(),
                    is_checklist: false,
                    checklist: vec![],
                    attachments: vec![P2pAttachmentInfo {
                        id: id.clone(),
                        name: vf.name,
                        mime_type: vf.mime_type,
                        kind: vf.kind,
                        size_bytes: vf.size_bytes,
                    }],
                    size_bytes: vf.size_bytes,
                    bytes_transferred: 0,
                    done: false,
                    source_is_vault: true,
                    saved_to: None,
                },
            );
            persist_active_conversation_locked(&mut g);
            g.out_tx.clone()
        };
        self.archive_out_attachment(&spec, true);
        if let Some(tx) = tx {
            tx.send(OutCommand::StandaloneFile {
                transfer_id: id,
                att: spec,
                source_is_vault: true,
            })
            .map_err(|_| "Conexão encerrada.".to_string())?;
        }
        self.emit_update();
        Ok(self.snapshot())
    }

    fn take_transfer_payload(&self, transfer_id: &str) -> Result<TransferPayload, String> {
        let g = self.lock_inner()?;
        let tr = g
            .transfers
            .iter()
            .chain(g.conversations.iter().flat_map(|c| c.transfers.iter()))
            .find(|t| t.id == transfer_id && t.done)
            .cloned()
            .ok_or_else(|| "Transferência ainda não foi concluída.".to_string())?;
        let mut blobs = Vec::with_capacity(tr.attachments.len());
        for att in &tr.attachments {
            if let Some(b) = g
                .incoming_blobs
                .get(&att.id)
                .filter(|b| !b.data.is_empty() || b.size_bytes == 0)
            {
                blobs.push((b.name.clone(), b.mime_type.clone(), b.data.clone()));
            } else if !tr.source_is_vault {
                if let Some(ref key) = g.hist_key {
                    if let Ok(bytes) = read_encrypted_blob(&g.hist_dir, key, &att.id) {
                        blobs.push((att.name.clone(), att.mime_type.clone(), bytes));
                    }
                }
            }
        }
        Ok((tr, blobs))
    }

    fn mark_transfer_saved_locked(g: &mut P2pInner, transfer_id: &str, saved_to: &str) {
        if let Some(item) = g.transfers.iter_mut().find(|t| t.id == transfer_id) {
            item.saved_to = Some(saved_to.to_string());
        }
        let mut modified_ids: Vec<String> = Vec::new();
        for conv in &mut g.conversations {
            if let Some(item) = conv.transfers.iter_mut().find(|t| t.id == transfer_id) {
                item.saved_to = Some(saved_to.to_string());
                modified_ids.push(conv.id.clone());
            }
        }
        if let Some(ref key) = g.hist_key {
            for cid in modified_ids {
                if let Some(conv) = g.conversations.iter().find(|c| c.id == cid) {
                    let _ = save_single_conversation(&g.hist_dir, key, conv);
                }
            }
        }
    }

    pub fn save_incoming_to_public(&self, transfer_id: &str) -> Result<Vec<StickyNote>, String> {
        let (tr, blobs) = self.take_transfer_payload(transfer_id)?;
        let notes = self.vault.import_p2p_note_to_public(
            tr.title,
            tr.note_content,
            tr.color,
            tr.is_checklist,
            tr.checklist,
            blobs,
        )?;
        {
            let mut g = self.lock_inner()?;
            Self::mark_transfer_saved_locked(&mut g, transfer_id, "public");
            for att in &tr.attachments {
                g.incoming_blobs.remove(&att.id);
            }
        }
        self.emit_update();
        Ok(notes)
    }

    pub fn save_incoming_to_vault(&self, transfer_id: &str) -> Result<VaultManifest, String> {
        let (tr, blobs) = self.take_transfer_payload(transfer_id)?;
        let manifest = self.vault.import_p2p_note_to_vault(
            tr.title,
            tr.note_content,
            if tr.color.is_empty() {
                "emerald".to_string()
            } else {
                tr.color
            },
            tr.is_checklist,
            tr.checklist,
            blobs,
        )?;
        {
            let mut g = self.lock_inner()?;
            Self::mark_transfer_saved_locked(&mut g, transfer_id, "vault");
            for att in &tr.attachments {
                g.incoming_blobs.remove(&att.id);
            }
        }
        self.emit_update();
        Ok(manifest)
    }

    pub fn export_incoming_to_dir(
        &self,
        transfer_id: &str,
        dest_dir: &str,
    ) -> Result<String, String> {
        let dir_path = PathBuf::from(dest_dir);
        if !dir_path.is_dir() {
            return Err("Pasta de destino inválida.".to_string());
        }
        let (_tr, blobs) = self.take_transfer_payload(transfer_id)?;
        if blobs.is_empty() {
            return Err("Nenhum arquivo anexo para exportar.".to_string());
        }
        let mut last_path = String::new();
        for (name, _mime, bytes) in blobs {
            let (out_path, mut out_file) =
                VaultManager::allocate_unique_export_file(&dir_path, &name)?;
            if let Err(err) = out_file
                .write_all(bytes.as_slice())
                .and_then(|_| out_file.sync_all())
                .map_err(|e| format!("Falha ao exportar arquivo recebido: {e}"))
            {
                drop(out_file);
                let _ = fs::remove_file(&out_path);
                return Err(err);
            }
            last_path = out_path.to_string_lossy().to_string();
        }
        {
            let mut g = self.lock_inner()?;
            Self::mark_transfer_saved_locked(&mut g, transfer_id, "exported");
        }
        self.emit_update();
        Ok(last_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p2p_e2ee_handshake_chat_file_and_vault_import() {
        let host_dir = std::env::temp_dir().join(format!("lp_p2p_host_{}", Uuid::new_v4()));
        let guest_dir = std::env::temp_dir().join(format!("lp_p2p_guest_{}", Uuid::new_v4()));

        let host_vm = Arc::new(VaultManager::new(host_dir.clone()).unwrap());
        let guest_vm = Arc::new(VaultManager::new(guest_dir.clone()).unwrap());
        guest_vm.setup_vault("guest-secret-pass").unwrap();

        let host_p2p = P2pManager::new(host_vm.clone()).unwrap();
        let guest_p2p = P2pManager::new(guest_vm.clone()).unwrap();

        let snap_host = host_p2p.start_host(Some("Alice".to_string()), Some(0)).unwrap();
        let port = snap_host.port;
        let pin = snap_host.pairing_code.clone();

        // Wrong PIN must be rejected and fail authentication
        guest_p2p
            .connect_to_peer("127.0.0.1".to_string(), port, "ZZZZZZ".to_string(), Some("Bob".to_string()))
            .unwrap();
        for _ in 0..80 {
            if guest_p2p.snapshot().status == "idle" {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_ne!(guest_p2p.snapshot().status, "connected");
        // Allow host loop to rotate/finish rejecting wrong PIN cleanly
        std::thread::sleep(Duration::from_millis(200));

        // Correct PIN must connect with identical 6-digit SAS verification code
        guest_p2p
            .connect_to_peer("127.0.0.1".to_string(), port, pin, Some("Bob".to_string()))
            .unwrap();
        for _ in 0..120 {
            if guest_p2p.snapshot().status == "connected" && host_p2p.snapshot().status == "connected" {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let sh = host_p2p.snapshot();
        let sg = guest_p2p.snapshot();
        assert_eq!(
            sh.status, "connected",
            "host_err={:?} guest_status={} guest_err={:?}",
            sh.error, sg.status, sg.error
        );
        assert_eq!(
            sg.status, "connected",
            "host_err={:?} guest_err={:?}",
            sh.error, sg.error
        );
        assert!(sh.sas_code.is_some());
        assert_eq!(sh.sas_code, sg.sas_code);

        // Encrypted chat roundtrip
        host_p2p.send_chat("segredo ponta a ponta".to_string()).unwrap();
        for _ in 0..20 {
            if !guest_p2p.snapshot().messages.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        assert_eq!(guest_p2p.snapshot().messages[0].text, "segredo ponta a ponta");

        // Encrypted file stream -> Guest saves directly into encrypted Vault RAM-to-RAM
        let sample_file = std::env::temp_dir().join(format!("lp_send_{}.bin", Uuid::new_v4()));
        let payload: Vec<u8> = (0..(CHUNK_SIZE + 1337)).map(|i| (i % 251) as u8).collect();
        fs::write(&sample_file, &payload).unwrap();

        host_p2p
            .send_local_files(vec![sample_file.to_string_lossy().to_string()])
            .unwrap();

        let mut transfer_id = String::new();
        for _ in 0..40 {
            let sg2 = guest_p2p.snapshot();
            if let Some(tr) = sg2.transfers.first() {
                if tr.done {
                    transfer_id = tr.id.clone();
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!transfer_id.is_empty());

        let manifest = guest_p2p.save_incoming_to_vault(&transfer_id).unwrap();
        let saved_note = &manifest.notes[0];
        assert_eq!(saved_note.attachments.len(), 1);
        let blob_id = &saved_note.attachments[0].id;
        let (_m, tot, dec) = guest_vm.read_blob_range(blob_id, 0, (payload.len() - 1) as u64).unwrap();
        assert_eq!(tot as usize, payload.len());
        assert_eq!(dec.as_slice(), payload.as_slice());

        host_p2p.stop_session(true);
        guest_p2p.stop_session(true);
        let _ = fs::remove_file(&sample_file);
        guest_vm.verify_and_destroy_vault("guest-secret-pass", true, true).unwrap();
        let _ = fs::remove_dir_all(&host_dir);
        let _ = fs::remove_dir_all(&guest_dir);
    }

    #[test]
    fn online_signal_and_webrtc_packet_crypto_roundtrip() {
        let code = generate_online_room_code();
        assert!(code.starts_with("LP-"));
        let (topic_a, enc_a) =
            signal_encrypt(&code, "host", r#"{"sdp":"offer-data"}"#).unwrap();
        let (topic_b, _) = signal_topic_and_key(&code.to_lowercase()).unwrap();
        assert_eq!(topic_a, topic_b);
        assert!(topic_a.starts_with("lp2p-"));
        assert!(enc_a.starts_with("LP2PSIG1:"));

        let dec = signal_decrypt(&code, &enc_a).unwrap();
        assert_eq!(dec.role, "host");
        assert_eq!(dec.payload_json, r#"{"sdp":"offer-data"}"#);
        // Wrong room code must fail AEAD authentication
        assert!(signal_decrypt("LP-9999-8888", &enc_a).is_none());

        // Simulated WebRTC E2EE key agreement & authenticated packet framing
        let host_sec = StaticSecret::from(random_bytes::<32>());
        let guest_sec = StaticSecret::from(random_bytes::<32>());
        let host_pub = PublicKey::from(&host_sec).to_bytes();
        let guest_pub = PublicKey::from(&guest_sec).to_bytes();
        let h_salt = random_bytes::<16>();
        let g_salt = random_bytes::<16>();

        let h_hello = build_hello_bytes(&host_pub, &h_salt, "Alice");
        let (parsed_pub, parsed_salt, parsed_name) = parse_hello_bytes(&h_hello).unwrap();
        assert_eq!(parsed_pub, host_pub);
        assert_eq!(parsed_salt, h_salt);
        assert_eq!(parsed_name, "Alice");

        let (h_tx, h_rx, h_sas) = derive_session_keys(
            &host_sec, &host_pub, &guest_pub, &h_salt, &g_salt, "Alice", "Bob", &code, true,
        )
        .unwrap();
        let (g_tx, g_rx, g_sas) = derive_session_keys(
            &guest_sec, &guest_pub, &host_pub, &h_salt, &g_salt, "Alice", "Bob", &code, false,
        )
        .unwrap();
        assert_eq!(h_sas, g_sas);

        let mut h_seq = 0u64;
        let mut g_rx_seq = 0u64;
        let pkt = build_encrypted_packet(&h_tx, &mut h_seq, FRAME_CHAT_MSG, b"hello online").unwrap();
        let (ftype, pt) = open_encrypted_packet(&g_rx, &mut g_rx_seq, &pkt).unwrap();
        assert_eq!(ftype, FRAME_CHAT_MSG);
        assert_eq!(pt.as_slice(), b"hello online");
        assert_ne!(&*h_rx, &[0u8; 32]);
        assert_ne!(&*g_tx, &[0u8; 32]);
    }

    #[test]
    fn p2p_encrypted_history_persist_and_delete() {
        let dir = std::env::temp_dir().join(format!("lp_p2p_hist_{}", Uuid::new_v4()));
        let vm = Arc::new(VaultManager::new(dir.clone()).unwrap());
        let p2p = P2pManager::new(vm.clone()).unwrap();

        let conv_id = Uuid::new_v4().to_string();
        let att_id = Uuid::new_v4().to_string();
        let tr_id = Uuid::new_v4().to_string();
        let secret_text = "mensagem-ultra-secreta-991";
        let blob_bytes = b"encrypted-attachment-bytes-xyz".to_vec();

        {
            let mut g = p2p.inner.lock().unwrap();
            let key = g.hist_key.clone().unwrap();
            store_encrypted_blob(&g.hist_dir, &key, &att_id, &blob_bytes).unwrap();
            g.current_conv_id = Some(conv_id.clone());
            g.peer_name = Some("Toninho".to_string());
            g.pairing_code = "LP-ABCD-EFGH".to_string();
            g.messages.push(P2pChatMessage {
                id: Uuid::new_v4().to_string(),
                sender: "Gartuja".to_string(),
                from_self: true,
                text: secret_text.to_string(),
                timestamp: Utc::now().to_rfc3339(),
            });
            g.transfers.push(P2pTransferItem {
                id: tr_id.clone(),
                direction: "in".to_string(),
                kind: "file".to_string(),
                title: "foto.png".to_string(),
                note_content: String::new(),
                color: "indigo".to_string(),
                is_checklist: false,
                checklist: vec![],
                attachments: vec![P2pAttachmentInfo {
                    id: att_id.clone(),
                    name: "foto.png".to_string(),
                    mime_type: "image/png".to_string(),
                    kind: "image".to_string(),
                    size_bytes: blob_bytes.len() as u64,
                }],
                size_bytes: blob_bytes.len() as u64,
                bytes_transferred: blob_bytes.len() as u64,
                done: true,
                source_is_vault: false,
                saved_to: None,
            });
            persist_active_conversation_locked(&mut g);
        }

        // Encrypted on-disk per-conversation files must not expose plaintext chat or blob contents
        let conv_enc_path = dir
            .join("p2p_history")
            .join("convs")
            .join(format!("{conv_id}.enc"));
        let hist_raw = fs::read(&conv_enc_path).unwrap();
        assert!(!hist_raw.windows(secret_text.len()).any(|w| w == secret_text.as_bytes()));
        assert!(!dir.join("p2p_history").join("history.enc").exists());
        let blob_enc_path = dir
            .join("p2p_history")
            .join("blobs")
            .join(format!("{att_id}.enc"));
        let blob_raw = fs::read(&blob_enc_path).unwrap();
        assert!(!blob_raw.windows(blob_bytes.len()).any(|w| w == blob_bytes.as_slice()));

        // Fresh manager instance reloads encrypted history & exports encrypted blob collision-safely
        let p2p_reloaded = P2pManager::new(vm.clone()).unwrap();
        let snap = p2p_reloaded.snapshot();
        assert_eq!(snap.conversations.len(), 1);
        assert_eq!(snap.conversations[0].messages[0].text, secret_text);

        let export_dir = std::env::temp_dir().join(format!("lp_p2p_exp_{}", Uuid::new_v4()));
        fs::create_dir_all(&export_dir).unwrap();
        let exported_file = p2p_reloaded
            .export_incoming_to_dir(&tr_id, &export_dir.to_string_lossy())
            .unwrap();
        let exported_file_2 = p2p_reloaded
            .export_incoming_to_dir(&tr_id, &export_dir.to_string_lossy())
            .unwrap();
        assert_ne!(exported_file, exported_file_2);
        assert!(exported_file.ends_with("foto.png"));
        assert!(exported_file_2.ends_with("foto (1).png"));
        assert_eq!(fs::read(&exported_file).unwrap(), blob_bytes);
        assert_eq!(fs::read(&exported_file_2).unwrap(), blob_bytes);

        // Vault items transferred over P2P must NEVER persist plaintext/attachments into disk history
        let vault_conv_id = Uuid::new_v4().to_string();
        {
            let mut g = p2p_reloaded.inner.lock().unwrap();
            g.current_conv_id = Some(vault_conv_id.clone());
            g.peer_name = Some("VaultPeer".to_string());
            g.pairing_code = "LP-VAULT-1234-5678".to_string();
            g.transfers.push(P2pTransferItem {
                id: Uuid::new_v4().to_string(),
                direction: "out".to_string(),
                kind: "note".to_string(),
                title: "TOP_SECRET_VAULT_TITLE".to_string(),
                note_content: "TOP_SECRET_VAULT_BODY".to_string(),
                color: "emerald".to_string(),
                is_checklist: false,
                checklist: vec![],
                attachments: vec![P2pAttachmentInfo {
                    id: Uuid::new_v4().to_string(),
                    name: "vault_secret.pdf".to_string(),
                    mime_type: "application/pdf".to_string(),
                    kind: "document".to_string(),
                    size_bytes: 123,
                }],
                size_bytes: 123,
                bytes_transferred: 123,
                done: true,
                source_is_vault: true,
                saved_to: None,
            });
            persist_active_conversation_locked(&mut g);
        }
        let reloaded_vault_hist = P2pManager::new(vm.clone()).unwrap();
        let vconv = &reloaded_vault_hist.snapshot().conversations[0];
        assert!(vconv.transfers[0].source_is_vault);
        assert_ne!(vconv.transfers[0].title, "TOP_SECRET_VAULT_TITLE");
        assert!(vconv.transfers[0].note_content.is_empty());
        assert!(vconv.transfers[0].attachments.is_empty());
        assert_eq!(vconv.transfers[0].saved_to.as_deref(), Some("vault_protected"));

        // Deleting conversations shreds encrypted blobs & deletes conversation file
        p2p_reloaded.delete_conversation(vault_conv_id);
        let after_del = p2p_reloaded.delete_conversation(conv_id);
        assert!(after_del.conversations.is_empty());
        assert!(!blob_enc_path.exists());
        assert!(!conv_enc_path.exists());

        let _ = fs::remove_dir_all(&export_dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn p2p_legacy_history_migration_and_dos_caps() {
        let dir = std::env::temp_dir().join(format!("lp_p2p_mig_{}", Uuid::new_v4()));
        let vm = Arc::new(VaultManager::new(dir.clone()).unwrap());
        let p2p_init = P2pManager::new(vm.clone()).unwrap();

        let legacy_id = Uuid::new_v4().to_string();
        let legacy_conv = SavedP2pConversation {
            id: legacy_id.clone(),
            peer_name: "LegacyPeer".to_string(),
            last_room_code: "LP-1111-2222".to_string(),
            mode: "online".to_string(),
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
            messages: vec![P2pChatMessage {
                id: Uuid::new_v4().to_string(),
                sender: "LegacyPeer".to_string(),
                from_self: false,
                text: "msg-migrada".to_string(),
                timestamp: Utc::now().to_rfc3339(),
            }],
            transfers: Vec::new(),
        };

        // Write legacy single-file history.enc and confirm startup migrates it
        {
            let g = p2p_init.inner.lock().unwrap();
            let key = g.hist_key.clone().unwrap();
            let json = serde_json::to_vec(&vec![legacy_conv]).unwrap();
            let nonce = random_bytes::<24>();
            let ct = encrypt_aead(&key, &nonce, &json, b"LP2P-HISTORY-V1").unwrap();
            let mut out = Vec::with_capacity(24 + ct.len());
            out.extend_from_slice(&nonce);
            out.extend_from_slice(&ct);
            atomic_write(&g.hist_dir.join("history.enc"), &out).unwrap();
        }

        let p2p = P2pManager::new(vm).unwrap();
        let snap = p2p.snapshot();
        assert_eq!(snap.conversations.len(), 1);
        assert_eq!(snap.conversations[0].id, legacy_id);
        assert_eq!(snap.conversations[0].messages[0].text, "msg-migrada");
        assert!(!dir.join("p2p_history").join("history.enc").exists());
        assert!(dir
            .join("p2p_history")
            .join("convs")
            .join(format!("{legacy_id}.enc"))
            .exists());

        // Oversized outgoing chat text is rejected
        assert!(p2p.send_chat("x".repeat(P2P_MAX_CHAT_TEXT_BYTES + 1)).is_err());

        // Oversized incoming chat / note payloads are dropped silently by frame handler
        let big_chat = serde_json::to_vec(&WireChatPayload {
            id: "c1".to_string(),
            text: "a".repeat(P2P_MAX_CHAT_TEXT_BYTES + 1),
            timestamp: Utc::now().to_rfc3339(),
        })
        .unwrap();
        assert!(p2p.handle_incoming_frame("Peer", FRAME_CHAT_MSG, &big_chat).is_ok());

        let big_checklist: Vec<ChecklistItem> = (0..=P2P_MAX_NOTE_CHECKLIST_ITEMS)
            .map(|i| ChecklistItem {
                id: format!("i{i}"),
                text: "item".to_string(),
                checked: false,
                bold: false,
                italic: false,
                strike: false,
                underline: false,
            })
            .collect();
        let big_note = serde_json::to_vec(&WireNoteOfferPayload {
            id: "n1".to_string(),
            title: "DoS".to_string(),
            content: String::new(),
            color: "indigo".to_string(),
            is_checklist: true,
            checklist: big_checklist,
            source_is_vault: false,
            attachments: Vec::new(),
        })
        .unwrap();
        assert!(p2p.handle_incoming_frame("Peer", FRAME_NOTE_OFFER, &big_note).is_ok());

        let snap_after = p2p.snapshot();
        assert!(snap_after.messages.is_empty());
        assert!(snap_after.transfers.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
