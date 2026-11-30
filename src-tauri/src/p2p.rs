use crate::crypto::{decrypt_aead, encrypt_aead, random_bytes, CHUNK_SIZE};
use crate::models::{ChecklistItem, StickyNote, VaultManifest};
use crate::vault::{classify_mime, sanitize_filename, VaultManager};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use uuid::Uuid;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

pub const P2P_DEFAULT_PORT: u16 = 47382;
pub const P2P_DISCOVERY_PORT: u16 = 47383;
const P2P_MAX_FRAME_LEN: usize = 4 * 1024 * 1024;
const P2P_MAX_INCOMING_BYTES: u64 = 512 * 1024 * 1024;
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
pub struct P2pSnapshot {
    pub status: String, // "idle" | "hosting" | "connecting" | "connected"
    pub device_name: String,
    pub port: u16,
    pub local_ips: Vec<String>,
    pub pairing_code: String,
    pub peer_name: Option<String>,
    pub sas_code: Option<String>,
    pub error: Option<String>,
    pub discovered_peers: Vec<DiscoveredPeer>,
    pub messages: Vec<P2pChatMessage>,
    pub transfers: Vec<P2pTransferItem>,
}

struct IncomingBlob {
    note_transfer_id: String,
    name: String,
    mime_type: String,
    size_bytes: u64,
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
    device_name: String,
    port: u16,
    local_ips: Vec<String>,
    pairing_code: String,
    peer_name: Option<String>,
    sas_code: Option<String>,
    error: Option<String>,
    failed_auth_attempts: u32,
    discovered: HashMap<String, DiscoveredPeer>,
    messages: Vec<P2pChatMessage>,
    transfers: Vec<P2pTransferItem>,
    incoming_blobs: HashMap<String, IncomingBlob>,
    session_stop: Option<Arc<AtomicBool>>,
    out_tx: Option<Sender<OutCommand>>,
    discovery_stop: Option<Arc<AtomicBool>>,
    app_handle: Option<AppHandle>,
}

pub struct P2pManager {
    vault: Arc<VaultManager>,
    inner: Mutex<P2pInner>,
}

pub fn generate_pairing_code() -> String {
    let bytes = random_bytes::<6>();
    let mut s = String::with_capacity(6);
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
) -> Result<(Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>, String), String> {
    let norm_pin = normalize_pairing_code(pairing_code);
    if norm_pin.len() < 4 {
        return Err("Código de pareamento inválido.".to_string());
    }

    let peer_pub = PublicKey::from(*peer_pub_bytes);
    let shared = my_secret.diffie_hellman(&peer_pub);

    let (host_pub, guest_pub) = if i_am_host {
        (my_pub, peer_pub_bytes)
    } else {
        (peer_pub_bytes, my_pub)
    };

    let mut psk_h = Sha256::new();
    psk_h.update(b"lockpad-p2p-psk-v1|");
    psk_h.update(norm_pin.as_bytes());
    let auth_psk = psk_h.finalize();

    let mut tr_h = Sha256::new();
    tr_h.update(b"LP2P-TRANSCRIPT-V1|");
    tr_h.update(host_pub);
    tr_h.update(guest_pub);
    tr_h.update(host_salt);
    tr_h.update(guest_salt);
    tr_h.update(host_name.as_bytes());
    tr_h.update(b"|");
    tr_h.update(guest_name.as_bytes());
    let transcript = tr_h.finalize();

    let mut h2g_h = Sha256::new();
    h2g_h.update(b"LP2P-H2G-KEY-V1|");
    h2g_h.update(shared.as_bytes());
    h2g_h.update(&auth_psk);
    h2g_h.update(&transcript);
    let h2g_arr: [u8; 32] = h2g_h.finalize().into();

    let mut g2h_h = Sha256::new();
    g2h_h.update(b"LP2P-G2H-KEY-V1|");
    g2h_h.update(shared.as_bytes());
    g2h_h.update(&auth_psk);
    g2h_h.update(&transcript);
    let g2h_arr: [u8; 32] = g2h_h.finalize().into();

    let mut sas_h = Sha256::new();
    sas_h.update(b"LP2P-SAS-V1|");
    sas_h.update(shared.as_bytes());
    sas_h.update(&auth_psk);
    sas_h.update(&transcript);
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

fn send_hello(stream: &mut TcpStream, pubkey: &[u8; 32], salt: &[u8; 16], name: &str) -> Result<(), String> {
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

fn write_encrypted_frame(
    stream: &mut TcpStream,
    key: &[u8; 32],
    seq: &mut u64,
    frame_type: u8,
    body: &[u8],
) -> Result<(), String> {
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

    let mut packet = Vec::with_capacity(4 + frame_len);
    packet.extend_from_slice(&(frame_len as u32).to_be_bytes());
    packet.extend_from_slice(&nonce);
    packet.extend_from_slice(&ct);
    stream
        .write_all(&packet)
        .map_err(|e| format!("Send error: {e}"))?;
    stream.flush().map_err(|e| format!("Flush error: {e}"))
}

fn read_encrypted_frame(
    stream: &mut TcpStream,
    key: &[u8; 32],
    seq: &mut u64,
) -> Result<(u8, Zeroizing<Vec<u8>>), String> {
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .map_err(|e| format!("Recv header error: {e}"))?;
    let frame_len = u32::from_be_bytes(len_buf) as usize;
    if frame_len < 24 + 16 + 1 || frame_len > P2P_MAX_FRAME_LEN {
        return Err("Invalid frame length".to_string());
    }
    let mut raw = vec![0u8; frame_len];
    stream
        .read_exact(&mut raw)
        .map_err(|e| format!("Recv body error: {e}"))?;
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

impl P2pManager {
    pub fn new(vault: Arc<VaultManager>) -> Arc<Self> {
        Arc::new(Self {
            vault,
            inner: Mutex::new(P2pInner {
                instance_id: Uuid::new_v4().to_string(),
                status: "idle".to_string(),
                device_name: default_device_name(),
                port: P2P_DEFAULT_PORT,
                local_ips: detect_local_ips(),
                pairing_code: generate_pairing_code(),
                peer_name: None,
                sas_code: None,
                error: None,
                failed_auth_attempts: 0,
                discovered: HashMap::new(),
                messages: Vec::new(),
                transfers: Vec::new(),
                incoming_blobs: HashMap::new(),
                session_stop: None,
                out_tx: None,
                discovery_stop: None,
                app_handle: None,
            }),
        })
    }

    pub fn set_app_handle(&self, handle: AppHandle) {
        if let Ok(mut g) = self.inner.lock() {
            g.app_handle = Some(handle);
        }
    }

    pub fn snapshot(&self) -> P2pSnapshot {
        let mut g = self.inner.lock().unwrap();
        let now = Instant::now();
        g.discovered.retain(|_, p| {
            p.last_seen
                .map(|t| now.duration_since(t) < Duration::from_secs(8))
                .unwrap_or(false)
        });
        P2pSnapshot {
            status: g.status.clone(),
            device_name: g.device_name.clone(),
            port: g.port,
            local_ips: g.local_ips.clone(),
            pairing_code: g.pairing_code.clone(),
            peer_name: g.peer_name.clone(),
            sas_code: g.sas_code.clone(),
            error: g.error.clone(),
            discovered_peers: g.discovered.values().cloned().collect(),
            messages: g.messages.clone(),
            transfers: g.transfers.clone(),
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
            let g = self.inner.lock().unwrap();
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
            let mut g = self.inner.lock().unwrap();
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
                            let g = mgr.inner.lock().unwrap();
                            if g.status == "hosting" {
                                Some(LanBeacon {
                                    app: "lockpad-p2p-v1".to_string(),
                                    id: g.instance_id.clone(),
                                    name: g.device_name.clone(),
                                    port: g.port,
                                })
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
                            if b.app == "lockpad-p2p-v1" {
                                let changed = {
                                    let mut g = mgr.inner.lock().unwrap();
                                    if b.id != g.instance_id {
                                        let peer = DiscoveredPeer {
                                            id: b.id.clone(),
                                            name: b.name,
                                            ip: src.ip().to_string(),
                                            port: b.port,
                                            last_seen: Some(Instant::now()),
                                        };
                                        g.discovered.insert(b.id, peer);
                                        true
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
            let mut g = self.inner.lock().unwrap();
            if let Some(stop) = g.session_stop.take() {
                stop.store(true, Ordering::Relaxed);
            }
            let tx = g.out_tx.take();
            g.status = "idle".to_string();
            g.peer_name = None;
            g.sas_code = None;
            g.error = None;
            g.failed_auth_attempts = 0;
            if clear_history {
                g.messages.clear();
                g.transfers.clear();
                g.incoming_blobs.clear();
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
        self.stop_session(false);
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
            let mut g = self.inner.lock().unwrap();
            if let Some(n) = device_name.filter(|s| !s.trim().is_empty()) {
                g.device_name = n.trim().chars().take(32).collect();
            }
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
                            let g = mgr.inner.lock().unwrap();
                            (g.device_name.clone(), g.pairing_code.clone())
                        };
                        match mgr.run_authenticated_session(stream, true, &my_name, &pin, stop.clone()) {
                            Ok(()) => {
                                let mut g = mgr.inner.lock().unwrap();
                                if !stop.load(Ordering::Relaxed) && g.status == "connected" {
                                    g.status = "hosting".to_string();
                                    g.peer_name = None;
                                    g.sas_code = None;
                                    g.out_tx = None;
                                }
                                drop(g);
                                mgr.emit_update();
                            }
                            Err(err) => {
                                let mut g = mgr.inner.lock().unwrap();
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
                                drop(g);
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
        if norm_pin.len() < 4 {
            return Err("Informe o código de pareamento.".to_string());
        }

        self.stop_session(false);
        let stop = Arc::new(AtomicBool::new(false));
        let my_name = {
            let mut g = self.inner.lock().unwrap();
            if let Some(n) = device_name.filter(|s| !s.trim().is_empty()) {
                g.device_name = n.trim().chars().take(32).collect();
            }
            g.status = "connecting".to_string();
            g.error = None;
            g.session_stop = Some(stop.clone());
            g.device_name.clone()
        };
        self.emit_update();

        let target = format!("{host_trimmed}:{port}");
        let mgr = self.clone();
        std::thread::spawn(move || {
            let stream = match TcpStream::connect(&target) {
                Ok(s) => s,
                Err(e) => {
                    let mut g = mgr.inner.lock().unwrap();
                    g.status = "idle".to_string();
                    g.error = Some(format!("Falha ao conectar em {target}: {e}"));
                    drop(g);
                    mgr.emit_update();
                    return;
                }
            };
            if let Err(err) = mgr.run_authenticated_session(stream, false, &my_name, &norm_pin, stop.clone()) {
                let mut g = mgr.inner.lock().unwrap();
                if !stop.load(Ordering::Relaxed) {
                    g.status = "idle".to_string();
                    g.peer_name = None;
                    g.sas_code = None;
                    g.out_tx = None;
                    g.error = Some(err);
                }
            } else {
                let mut g = mgr.inner.lock().unwrap();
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
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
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
        let (vf_type, vf_body) = read_encrypted_frame(&mut stream, &rx_key, &mut rx_seq)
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
            let mut g = self.inner.lock().unwrap();
            g.status = "connected".to_string();
            g.peer_name = Some(peer_name.clone());
            g.sas_code = Some(sas);
            g.error = None;
            g.failed_auth_attempts = 0;
            g.out_tx = Some(out_tx);
        }
        self.emit_update();

        let writer_stop = stop.clone();
        let mgr_writer = self.clone();
        let writer_handle = std::thread::spawn(move || {
            let key = tx_key;
            let mut seq = tx_seq;
            while !writer_stop.load(Ordering::Relaxed) {
                match out_rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(OutCommand::Chat { id, text, timestamp }) => {
                        let payload = WireChatPayload { id, text, timestamp };
                        if let Ok(bytes) = serde_json::to_vec(&payload) {
                            if write_encrypted_frame(&mut write_stream, &key, &mut seq, FRAME_CHAT_MSG, &bytes).is_err() {
                                break;
                            }
                        }
                    }
                    Ok(OutCommand::Note {
                        transfer_id,
                        title,
                        content,
                        color,
                        is_checklist,
                        checklist,
                        source_is_vault,
                        attachments,
                    }) => {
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
                        if let Ok(bytes) = serde_json::to_vec(&note_offer) {
                            if write_encrypted_frame(&mut write_stream, &key, &mut seq, FRAME_NOTE_OFFER, &bytes).is_err() {
                                break;
                            }
                        }
                        for att in attachments {
                            if mgr_writer
                                .stream_attachment(
                                    &mut write_stream,
                                    &key,
                                    &mut seq,
                                    &transfer_id,
                                    &att,
                                    source_is_vault,
                                    &writer_stop,
                                )
                                .is_err()
                            {
                                break;
                            }
                        }
                        mgr_writer.mark_transfer_done(&transfer_id);
                    }
                    Ok(OutCommand::StandaloneFile {
                        transfer_id,
                        att,
                        source_is_vault,
                    }) => {
                        let _ = mgr_writer.stream_attachment(
                            &mut write_stream,
                            &key,
                            &mut seq,
                            &transfer_id,
                            &att,
                            source_is_vault,
                            &writer_stop,
                        );
                        mgr_writer.mark_transfer_done(&transfer_id);
                    }
                    Ok(OutCommand::Disconnect) => {
                        let _ = write_encrypted_frame(
                            &mut write_stream,
                            &key,
                            &mut seq,
                            FRAME_DISCONNECT,
                            b"BYE",
                        );
                        let _ = write_stream.shutdown(std::net::Shutdown::Both);
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        while !stop.load(Ordering::Relaxed) {
            match read_encrypted_frame(&mut stream, &rx_key, &mut rx_seq) {
                Ok((FRAME_CHAT_MSG, body)) => {
                    if let Ok(msg) = serde_json::from_slice::<WireChatPayload>(&body) {
                        let mut g = self.inner.lock().unwrap();
                        g.messages.push(P2pChatMessage {
                            id: msg.id,
                            sender: peer_name.clone(),
                            from_self: false,
                            text: msg.text,
                            timestamp: msg.timestamp,
                        });
                        drop(g);
                        self.emit_update();
                    }
                }
                Ok((FRAME_NOTE_OFFER, body)) => {
                    if let Ok(offer) = serde_json::from_slice::<WireNoteOfferPayload>(&body) {
                        let total: u64 = offer.attachments.iter().map(|a| a.size_bytes).sum();
                        let done = offer.attachments.is_empty();
                        let mut g = self.inner.lock().unwrap();
                        g.transfers.insert(
                            0,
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
                        drop(g);
                        self.emit_update();
                    }
                }
                Ok((FRAME_FILE_OFFER, body)) => {
                    if let Ok(offer) = serde_json::from_slice::<WireFileOfferPayload>(&body) {
                        if offer.size_bytes > P2P_MAX_INCOMING_BYTES {
                            continue;
                        }
                        let mut g = self.inner.lock().unwrap();
                        g.incoming_blobs.insert(
                            offer.id.clone(),
                            IncomingBlob {
                                note_transfer_id: offer.note_transfer_id.clone(),
                                name: offer.name.clone(),
                                mime_type: offer.mime_type.clone(),
                                size_bytes: offer.size_bytes,
                                data: Zeroizing::new(Vec::new()),
                            },
                        );
                        if offer.note_transfer_id == offer.id {
                            g.transfers.insert(
                                0,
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
                Ok((FRAME_FILE_CHUNK, body)) => {
                    if body.len() >= 2 {
                        let id_len = u16::from_be_bytes([body[0], body[1]]) as usize;
                        if body.len() >= 2 + id_len {
                            let fid = String::from_utf8_lossy(&body[2..2 + id_len]).to_string();
                            let chunk = &body[2 + id_len..];
                            let mut emit_now = false;
                            if let Ok(mut g) = self.inner.lock() {
                                let mut note_tid: Option<String> = None;
                                if let Some(blob) = g.incoming_blobs.get_mut(&fid) {
                                    if (blob.data.len() as u64) + (chunk.len() as u64)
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
                Ok((FRAME_FILE_END, body)) => {
                    if let Ok(end) = serde_json::from_slice::<WireFileEndPayload>(&body) {
                        let mut g = self.inner.lock().unwrap();
                        if let Some(tid) = g.incoming_blobs.get(&end.id).map(|b| b.note_transfer_id.clone()) {
                            let all_done = g
                                .transfers
                                .iter()
                                .find(|t| t.id == tid)
                                .map(|tr| {
                                    tr.attachments.iter().all(|a| {
                                        g.incoming_blobs
                                            .get(&a.id)
                                            .map(|b| b.data.len() as u64 >= b.size_bytes)
                                            .unwrap_or(false)
                                    })
                                })
                                .unwrap_or(false);
                            if let Some(tr) = g.transfers.iter_mut().find(|t| t.id == tid) {
                                if all_done || tid == end.id {
                                    tr.done = true;
                                }
                            }
                        }
                        drop(g);
                        self.emit_update();
                    }
                }
                Ok((FRAME_DISCONNECT, _)) => break,
                Ok(_) => continue,
                Err(err) => {
                    // Timeout from 500ms read poll: keep alive unless stopped
                    if err.contains("TimedOut")
                        || err.contains("WouldBlock")
                        || err.contains("timed out")
                        || err.contains("10060")
                    {
                        continue;
                    }
                    break;
                }
            }
        }

        let _ = writer_handle.join();
        Ok(())
    }

    fn stream_attachment(
        &self,
        stream: &mut TcpStream,
        key: &[u8; 32],
        seq: &mut u64,
        note_transfer_id: &str,
        att: &OutAttachmentSpec,
        source_is_vault: bool,
        stop: &Arc<AtomicBool>,
    ) -> Result<(), String> {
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
        write_encrypted_frame(stream, key, seq, FRAME_FILE_OFFER, &offer_bytes)?;

        let id_bytes = att.id.as_bytes();
        let mut sent = 0u64;

        match &att.source {
            OutAttachmentSource::PublicFile(path) => {
                let mut f = File::open(path).map_err(|e| format!("Open file failed: {e}"))?;
                let mut buf = vec![0u8; CHUNK_SIZE];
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
                    write_encrypted_frame(stream, key, seq, FRAME_FILE_CHUNK, &packet)?;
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
                    let end = (offset + CHUNK_SIZE as u64 - 1).min(total - 1);
                    let (_mime, _tot, pt_chunk) = self.vault.read_blob_range(file_id, offset, end)?;
                    let mut packet = Vec::with_capacity(2 + id_bytes.len() + pt_chunk.len());
                    packet.extend_from_slice(&(id_bytes.len() as u16).to_be_bytes());
                    packet.extend_from_slice(id_bytes);
                    packet.extend_from_slice(&pt_chunk);
                    write_encrypted_frame(stream, key, seq, FRAME_FILE_CHUNK, &packet)?;
                    let chunk_len = pt_chunk.len() as u64;
                    offset += chunk_len;
                    sent += chunk_len;
                    self.add_transfer_progress(note_transfer_id, sent);
                }
            }
        }

        let end_bytes = serde_json::to_vec(&WireFileEndPayload { id: att.id.clone() })
            .map_err(|e| e.to_string())?;
        write_encrypted_frame(stream, key, seq, FRAME_FILE_END, &end_bytes)?;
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

    fn mark_transfer_done(&self, transfer_id: &str) {
        if let Ok(mut g) = self.inner.lock() {
            if let Some(tr) = g.transfers.iter_mut().find(|t| t.id == transfer_id) {
                tr.bytes_transferred = tr.size_bytes;
                tr.done = true;
            }
        }
        self.emit_update();
    }

    pub fn send_chat(&self, text: String) -> Result<P2pSnapshot, String> {
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            return Err("Mensagem vazia.".to_string());
        }
        let id = Uuid::new_v4().to_string();
        let ts = Utc::now().to_rfc3339();
        let tx = {
            let mut g = self.inner.lock().unwrap();
            if g.status != "connected" {
                return Err("Nenhum peer conectado.".to_string());
            }
            let sender = g.device_name.clone();
            g.messages.push(P2pChatMessage {
                id: id.clone(),
                sender,
                from_self: true,
                text: trimmed.clone(),
                timestamp: ts.clone(),
            });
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
            let mut g = self.inner.lock().unwrap();
            if g.status != "connected" {
                return Err("Nenhum peer conectado.".to_string());
            }
            g.transfers.insert(
                0,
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
            g.out_tx.clone()
        };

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
            let g = self.inner.lock().unwrap();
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
                let mut g = self.inner.lock().unwrap();
                g.transfers.insert(
                    0,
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
            }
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
            let mut g = self.inner.lock().unwrap();
            if g.status != "connected" {
                return Err("Nenhum peer conectado.".to_string());
            }
            g.transfers.insert(
                0,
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
            g.out_tx.clone()
        };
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

    fn take_transfer_payload(
        &self,
        transfer_id: &str,
    ) -> Result<(P2pTransferItem, Vec<(String, String, Zeroizing<Vec<u8>>)>), String> {
        let g = self.inner.lock().unwrap();
        let tr = g
            .transfers
            .iter()
            .find(|t| t.id == transfer_id && t.direction == "in" && t.done)
            .cloned()
            .ok_or_else(|| "Transferência ainda não foi concluída.".to_string())?;
        let mut blobs = Vec::with_capacity(tr.attachments.len());
        for att in &tr.attachments {
            if let Some(b) = g.incoming_blobs.get(&att.id) {
                blobs.push((b.name.clone(), b.mime_type.clone(), b.data.clone()));
            }
        }
        Ok((tr, blobs))
    }

    pub fn save_incoming_to_public(&self, transfer_id: &str) -> Result<Vec<StickyNote>, String> {
        let (tr, blobs) = self.take_transfer_payload(transfer_id)?;
        let title = if tr.kind == "file" {
            tr.title.clone()
        } else {
            tr.title
        };
        let notes = self.vault.import_p2p_note_to_public(
            title,
            tr.note_content,
            tr.color,
            tr.is_checklist,
            tr.checklist,
            blobs,
        )?;
        {
            let mut g = self.inner.lock().unwrap();
            if let Some(item) = g.transfers.iter_mut().find(|t| t.id == transfer_id) {
                item.saved_to = Some("public".to_string());
            }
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
            let mut g = self.inner.lock().unwrap();
            if let Some(item) = g.transfers.iter_mut().find(|t| t.id == transfer_id) {
                item.saved_to = Some("vault".to_string());
            }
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
        let (_tr, blobs) = self.take_transfer_payload(transfer_id)?;
        if blobs.is_empty() {
            return Err("Nenhum arquivo anexo para exportar.".to_string());
        }
        let dir_path = PathBuf::from(dest_dir);
        let mut last_path = String::new();
        for (name, _mime, bytes) in blobs {
            let out_path = dir_path.join(sanitize_filename(&name));
            fs::write(&out_path, bytes.as_slice())
                .map_err(|e| format!("Falha ao exportar arquivo recebido: {e}"))?;
            last_path = out_path.to_string_lossy().to_string();
        }
        {
            let mut g = self.inner.lock().unwrap();
            if let Some(item) = g.transfers.iter_mut().find(|t| t.id == transfer_id) {
                item.saved_to = Some("exported".to_string());
            }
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

        let host_p2p = P2pManager::new(host_vm.clone());
        let guest_p2p = P2pManager::new(guest_vm.clone());

        let snap_host = host_p2p.start_host(Some("Alice".to_string()), Some(0)).unwrap();
        let port = snap_host.port;
        let pin = snap_host.pairing_code.clone();

        // Wrong PIN must be rejected and fail authentication
        guest_p2p
            .connect_to_peer("127.0.0.1".to_string(), port, "ZZZZZZ".to_string(), Some("Bob".to_string()))
            .unwrap();
        std::thread::sleep(Duration::from_millis(350));
        assert_ne!(guest_p2p.snapshot().status, "connected");

        // Correct PIN must connect with identical 6-digit SAS verification code
        guest_p2p
            .connect_to_peer("127.0.0.1".to_string(), port, pin, Some("Bob".to_string()))
            .unwrap();
        for _ in 0..30 {
            if guest_p2p.snapshot().status == "connected" && host_p2p.snapshot().status == "connected" {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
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
}
