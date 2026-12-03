use crate::crypto::{
    atomic_write, chunk_aad, chunk_nonce, create_new_private_file, decrypt_aead,
    derive_kek_with_params, encrypt_aead, ensure_private_dir, generate_recovery_key_24,
    normalize_recovery_key, random_bytes, recovery_pubkey_from_key, unwrap_dek_with_recovery_key,
    wrap_dek_with_recovery_pubkey, ARGON2_DEFAULT_M_KIB, ARGON2_DEFAULT_P_COST,
    ARGON2_DEFAULT_T_COST, ARGON2_LEGACY_M_KIB, ARGON2_LEGACY_P_COST, ARGON2_LEGACY_T_COST,
    CHUNK_SIZE, POLY1305_TAG_LEN,
};
use crate::models::{
    AppPreferences, ChecklistItem, NoteAttachment, PublicStore, StickyNote, VaultFile,
    VaultFolder, VaultManifest, VaultMeta, VaultStatus,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;
use uuid::Uuid;
use walkdir::WalkDir;
use zeroize::Zeroizing;

const VERIFIER_MAGIC: &[u8] = b"LOCKPAD_VAULT_VERIFIED_V1";
const AAD_DEK: &[u8] = b"lockpad-v1-dek";
const AAD_VERIFIER: &[u8] = b"lockpad-v1-verifier";
const AAD_MANIFEST: &[u8] = b"lockpad-v1-manifest";

fn remove_file_if_exists(path: &Path) -> Result<(), String> {
    if path.exists() {
        fs::remove_file(path).map_err(|e| format!("Failed to delete file: {e}"))?;
    }
    Ok(())
}

pub struct VaultInner {
    pub data_dir: PathBuf,
    pub dek: Option<Zeroizing<[u8; 32]>>,
    pub manifest: Option<VaultManifest>,
    pub last_activity: Instant,
    pub last_stealth_attempt: Option<Instant>,
    pub stealth_burst_misses: u32,
    pub stealth_cooldown_until: Option<Instant>,
    pub screen_protect_active: bool,
    pub guard_handle: Option<File>,
}

pub struct VaultManager {
    pub inner: Mutex<VaultInner>,
    pub auth_lock: Mutex<()>,
}

impl VaultManager {
    pub fn new(data_dir: PathBuf) -> Result<Self, String> {
        ensure_private_dir(&data_dir)?;
        let guard_handle = Self::try_open_guard(&data_dir);
        if Self::public_store_path(&data_dir).exists() {
            if let Ok(store) = Self::load_public_store(&data_dir) {
                if store.preferences.onboarding_completed {
                    apply_app_data_protection(&data_dir);
                }
            }
        }
        if Self::meta_path(&data_dir).exists() {
            apply_vault_fs_protection(&Self::vault_dir(&data_dir), true);
        }
        Ok(Self {
            inner: Mutex::new(VaultInner {
                data_dir,
                dek: None,
                manifest: None,
                last_activity: Instant::now(),
                last_stealth_attempt: None,
                stealth_burst_misses: 0,
                stealth_cooldown_until: None,
                screen_protect_active: false,
                guard_handle,
            }),
            auth_lock: Mutex::new(()),
        })
    }

    pub fn public_media_dir(data_dir: &Path) -> PathBuf {
        data_dir.join("public_media")
    }

    fn try_open_guard(data_dir: &Path) -> Option<File> {
        let vault_dir = Self::vault_dir(data_dir);
        if !Self::meta_path(data_dir).exists() {
            return None;
        }
        let guard_path = vault_dir.join(".lockpad.guard");
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ (1) only: prevents Windows Explorer / Recycle Bin from deleting vault dir while LockPad runs
            OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .share_mode(1)
                .open(&guard_path)
                .ok()
        }
        #[cfg(not(target_os = "windows"))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .mode(0o600)
                .open(&guard_path)
                .ok()
        }
    }

    pub fn vault_dir(data_dir: &Path) -> PathBuf {
        data_dir.join("vault")
    }

    pub fn meta_path(data_dir: &Path) -> PathBuf {
        Self::vault_dir(data_dir).join("vault.meta")
    }

    pub fn manifest_path(data_dir: &Path) -> PathBuf {
        Self::vault_dir(data_dir).join("manifest.enc")
    }

    pub fn blobs_dir(data_dir: &Path) -> PathBuf {
        Self::vault_dir(data_dir).join("blobs")
    }

    pub fn public_store_path(data_dir: &Path) -> PathBuf {
        data_dir.join("public_notes.json")
    }

    pub fn load_public_store(data_dir: &Path) -> Result<PublicStore, String> {
        let path = Self::public_store_path(data_dir);
        if !path.exists() {
            let (title, content) = default_public_welcome("pt");
            let default_store = PublicStore {
                notes: vec![StickyNote {
                    id: Uuid::new_v4().to_string(),
                    title,
                    content,
                    color: "indigo".to_string(),
                    background_image: None,
                    font_size: None,
                    font_family: None,
                    attachments: vec![],
                    desktop_widget: false,
                    is_checklist: false,
                    checklist: vec![],
                    pinned: false,
                    created_at: Utc::now().to_rfc3339(),
                    updated_at: Utc::now().to_rfc3339(),
                }],
                preferences: AppPreferences::default(),
            };
            let bytes = serde_json::to_vec_pretty(&default_store)
                .map_err(|e| format!("Serialize error: {e}"))?;
            atomic_write(&path, &bytes)?;
            return Ok(default_store);
        }
        let raw = fs::read(&path).map_err(|e| format!("Read public store failed: {e}"))?;
        serde_json::from_slice(&raw).map_err(|e| format!("Invalid public store JSON: {e}"))
    }

    pub fn save_public_store(data_dir: &Path, store: &PublicStore) -> Result<(), String> {
        let bytes =
            serde_json::to_vec_pretty(store).map_err(|e| format!("Serialize error: {e}"))?;
        let path = Self::public_store_path(data_dir);
        if path.exists() {
            // Write in-place so NTFS deny-(DE) delete protection on public_notes.json never blocks saves
            let mut f = OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&path)
                .map_err(|e| format!("Open public store failed: {e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
            }
            f.write_all(&bytes)
                .map_err(|e| format!("Write public store failed: {e}"))?;
            f.sync_all()
                .map_err(|e| format!("Sync public store failed: {e}"))?;
            Ok(())
        } else {
            atomic_write(&path, &bytes)
        }
    }

    fn load_meta(data_dir: &Path) -> Result<Option<VaultMeta>, String> {
        let path = Self::meta_path(data_dir);
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read(&path).map_err(|e| format!("Read vault.meta failed: {e}"))?;
        let meta: VaultMeta =
            serde_json::from_slice(&raw).map_err(|e| format!("Corrupted vault.meta: {e}"))?;
        Ok(Some(meta))
    }

    fn save_meta(data_dir: &Path, meta: &VaultMeta) -> Result<(), String> {
        let bytes =
            serde_json::to_vec_pretty(meta).map_err(|e| format!("Serialize meta error: {e}"))?;
        atomic_write(&Self::meta_path(data_dir), &bytes)
    }

    fn save_manifest(
        data_dir: &Path,
        dek: &[u8; 32],
        manifest: &VaultManifest,
    ) -> Result<(), String> {
        let plaintext = Zeroizing::new(
            serde_json::to_vec(manifest).map_err(|e| format!("Serialize manifest error: {e}"))?,
        );
        let nonce = random_bytes::<24>();
        let ciphertext = encrypt_aead(dek, &nonce, &plaintext, AAD_MANIFEST)?;
        let mut payload = Vec::with_capacity(24 + ciphertext.len());
        payload.extend_from_slice(&nonce);
        payload.extend_from_slice(&ciphertext);
        atomic_write(&Self::manifest_path(data_dir), &payload)
    }

    fn load_manifest(data_dir: &Path, dek: &[u8; 32]) -> Result<VaultManifest, String> {
        let path = Self::manifest_path(data_dir);
        let raw = fs::read(&path).map_err(|e| format!("Read manifest failed: {e}"))?;
        if raw.len() < 24 + POLY1305_TAG_LEN {
            return Err("Corrupted encrypted manifest".to_string());
        }
        let nonce: [u8; 24] = raw[..24]
            .try_into()
            .map_err(|_| "Invalid nonce length".to_string())?;
        let pt = decrypt_aead(dek, &nonce, &raw[24..], AAD_MANIFEST)?;
        serde_json::from_slice(&pt).map_err(|e| format!("Manifest decode error: {e}"))
    }

    pub fn status(&self) -> Result<VaultStatus, String> {
        let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let meta = Self::load_meta(&guard.data_dir)?;
        let now = Utc::now().timestamp();
        let (exists, failed_attempts, lockout_remaining_secs) = match &meta {
            Some(m) => (true, m.failed_attempts, (m.lockout_until - now).max(0)),
            None => (false, 0, 0),
        };
        let unlocked = guard.dek.is_some() && guard.manifest.is_some();
        Ok(VaultStatus {
            exists,
            unlocked,
            failed_attempts,
            lockout_remaining_secs,
            screen_protect_active: guard.screen_protect_active,
            note_count: guard.manifest.as_ref().map(|m| m.notes.len()),
            file_count: guard.manifest.as_ref().map(|m| m.files.len()),
            folder_count: guard.manifest.as_ref().map(|m| m.folders.len()),
        })
    }

    pub fn generate_recovery_key() -> Zeroizing<String> {
        generate_recovery_key_24()
    }

    pub fn complete_onboarding(
        &self,
        recovery_key: &str,
        language: &str,
    ) -> Result<PublicStore, String> {
        let norm = normalize_recovery_key(recovery_key);
        if norm.len() != 24 {
            return Err("A chave de recuperação deve ter 24 caracteres.".to_string());
        }
        let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let mut store = Self::load_public_store(&guard.data_dir)?;
        let rec_salt = random_bytes::<32>();
        let rec_pub = recovery_pubkey_from_key(recovery_key, &rec_salt)?;

        let lang_norm = match language {
            "en" => "en".to_string(),
            "es" => "es".to_string(),
            _ => "pt".to_string(),
        };
        store.preferences.onboarding_completed = true;
        store.preferences.language = lang_norm.clone();
        store.preferences.recovery_salt = Some(B64.encode(rec_salt));
        store.preferences.recovery_pubkey = Some(B64.encode(rec_pub));

        // Translate the initial untouched welcome note to the language selected at onboarding
        if store.notes.len() == 1 {
            let t = store.notes[0].title.as_str();
            if t == "Bem-vindo ao LockPad" || t == "Welcome to LockPad" || t == "Bienvenido a LockPad" {
                let (title, content) = default_public_welcome(&lang_norm);
                store.notes[0].title = title;
                store.notes[0].content = content;
                store.notes[0].updated_at = Utc::now().to_rfc3339();
            }
        }

        Self::save_public_store(&guard.data_dir, &store)?;
        apply_app_data_protection(&guard.data_dir);
        Ok(store)
    }

    pub fn setup_vault(&self, passphrase: &str) -> Result<VaultStatus, String> {
        if passphrase.trim().len() < 8 {
            return Err("A senha ou frase mestre deve ter pelo menos 8 caracteres.".to_string());
        }
        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        if Self::meta_path(&guard.data_dir).exists() {
            return Err("O cofre já está configurado.".to_string());
        }

        ensure_private_dir(&Self::blobs_dir(&guard.data_dir))?;

        let salt = random_bytes::<32>();
        let kek = derive_kek_with_params(
            passphrase,
            &salt,
            ARGON2_DEFAULT_M_KIB,
            ARGON2_DEFAULT_T_COST,
            ARGON2_DEFAULT_P_COST,
        )?;
        let dek = Zeroizing::new(random_bytes::<32>());

        let wrapped_dek_nonce = random_bytes::<24>();
        let wrapped_dek = encrypt_aead(&kek, &wrapped_dek_nonce, &*dek, AAD_DEK)?;

        let verifier_nonce = random_bytes::<24>();
        let verifier = encrypt_aead(&dek, &verifier_nonce, VERIFIER_MAGIC, AAD_VERIFIER)?;

        // Bind recovery public key (if onboarding created one) without ever storing the 24-char secret
        let pub_store = Self::load_public_store(&guard.data_dir).ok();
        let (recovery_salt, recovery_ephemeral_pub, recovery_wrapped_dek_nonce, recovery_wrapped_dek) =
            if let (Some(rs_b64), Some(rp_b64)) = (
                pub_store.as_ref().and_then(|s| s.preferences.recovery_salt.as_ref()),
                pub_store.as_ref().and_then(|s| s.preferences.recovery_pubkey.as_ref()),
            ) {
                let rs: [u8; 32] = B64
                    .decode(rs_b64)
                    .map_err(|_| "Invalid recovery salt".to_string())?
                    .try_into()
                    .map_err(|_| "Invalid recovery salt len".to_string())?;
                let rp: [u8; 32] = B64
                    .decode(rp_b64)
                    .map_err(|_| "Invalid recovery pubkey".to_string())?
                    .try_into()
                    .map_err(|_| "Invalid recovery pubkey len".to_string())?;
                let (eph_pub, rec_nonce, rec_wrapped) = wrap_dek_with_recovery_pubkey(&dek, &rp)?;
                (
                    Some(B64.encode(rs)),
                    Some(B64.encode(eph_pub)),
                    Some(B64.encode(rec_nonce)),
                    Some(B64.encode(rec_wrapped)),
                )
            } else {
                (None, None, None, None)
            };

        let meta = VaultMeta {
            version: 1,
            salt: B64.encode(salt),
            wrapped_dek_nonce: B64.encode(wrapped_dek_nonce),
            wrapped_dek: B64.encode(wrapped_dek),
            verifier_nonce: B64.encode(verifier_nonce),
            verifier: B64.encode(verifier),
            failed_attempts: 0,
            lockout_until: 0,
            recovery_salt,
            recovery_ephemeral_pub,
            recovery_wrapped_dek_nonce,
            recovery_wrapped_dek,
            argon2_m_kib: Some(ARGON2_DEFAULT_M_KIB),
            argon2_t_cost: Some(ARGON2_DEFAULT_T_COST),
            argon2_p_cost: Some(ARGON2_DEFAULT_P_COST),
        };

        let vault_lang = pub_store
            .as_ref()
            .map(|s| s.preferences.language.as_str())
            .unwrap_or("pt");
        let (v_title, v_content) = default_vault_welcome(vault_lang);

        let initial_manifest = VaultManifest {
            notes: vec![StickyNote {
                id: Uuid::new_v4().to_string(),
                title: v_title,
                content: v_content,
                color: "emerald".to_string(),
                background_image: None,
                font_size: None,
                font_family: None,
                attachments: vec![],
                desktop_widget: false,
                is_checklist: false,
                checklist: vec![],
                pinned: true,
                created_at: Utc::now().to_rfc3339(),
                updated_at: Utc::now().to_rfc3339(),
            }],
            folders: vec![],
            files: vec![],
            note_blobs: vec![],
        };

        Self::save_meta(&guard.data_dir, &meta)?;
        Self::save_manifest(&guard.data_dir, &dek, &initial_manifest)?;

        let data_dir_clone = guard.data_dir.clone();
        guard.dek = Some(dek);
        guard.manifest = Some(initial_manifest);
        guard.last_activity = Instant::now();
        guard.guard_handle = Self::try_open_guard(&data_dir_clone);
        apply_vault_fs_protection(&Self::vault_dir(&data_dir_clone), true);

        drop(guard);
        self.status()
    }

    pub fn verify_passphrase_only(data_dir: &Path, passphrase: &str) -> Result<Zeroizing<[u8; 32]>, String> {
        let mut meta = Self::load_meta(data_dir)?
            .ok_or_else(|| "Cofre ainda não configurado.".to_string())?;

        // Allow unlocking immediately with the 24-character Recovery Key even during a cooldown
        let maybe_recovery = Self::try_unwrap_with_recovery(&meta, passphrase);
        let now = Utc::now().timestamp();

        let dek_vec = if let Some(rec_dek) = maybe_recovery {
            Zeroizing::new(rec_dek.to_vec())
        } else {
            if meta.lockout_until > now {
                let wait = meta.lockout_until - now;
                return Err(format!("LOCKOUT:{wait}"));
            }

            let salt_vec = B64
                .decode(&meta.salt)
                .map_err(|_| "Corrupted salt".to_string())?;
            let salt: [u8; 32] = salt_vec
                .try_into()
                .map_err(|_| "Invalid salt length".to_string())?;

            let m_kib = meta.argon2_m_kib.unwrap_or(ARGON2_LEGACY_M_KIB);
            let t_cost = meta.argon2_t_cost.unwrap_or(ARGON2_LEGACY_T_COST);
            let p_cost = meta.argon2_p_cost.unwrap_or(ARGON2_LEGACY_P_COST);
            let kek = derive_kek_with_params(passphrase, &salt, m_kib, t_cost, p_cost)?;

            let wrapped_nonce_vec = B64
                .decode(&meta.wrapped_dek_nonce)
                .map_err(|_| "Corrupted nonce".to_string())?;
            let wrapped_nonce: [u8; 24] = wrapped_nonce_vec
                .try_into()
                .map_err(|_| "Invalid nonce length".to_string())?;
            let wrapped_dek = B64
                .decode(&meta.wrapped_dek)
                .map_err(|_| "Corrupted wrapped DEK".to_string())?;

            match decrypt_aead(&kek, &wrapped_nonce, &wrapped_dek, AAD_DEK) {
                Ok(v) => v,
                Err(_) => {
                    meta.failed_attempts = meta.failed_attempts.saturating_add(1);
                    if meta.failed_attempts >= 3 {
                        let step = (meta.failed_attempts - 2) as i64;
                        let delay = (step * 15).min(600);
                        meta.lockout_until = now + delay;
                        let _ = Self::save_meta(data_dir, &meta);
                        return Err(format!("LOCKOUT:{delay}"));
                    }
                    let _ = Self::save_meta(data_dir, &meta);
                    return Err("WRONG_PASS".to_string());
                }
            }
        };

        let dek_arr: [u8; 32] = dek_vec
            .as_slice()
            .try_into()
            .map_err(|_| "Invalid DEK length".to_string())?;
        let dek = Zeroizing::new(dek_arr);

        let verifier_nonce_vec = B64
            .decode(&meta.verifier_nonce)
            .map_err(|_| "Corrupted verifier nonce".to_string())?;
        let verifier_nonce: [u8; 24] = verifier_nonce_vec
            .try_into()
            .map_err(|_| "Invalid verifier nonce length".to_string())?;
        let verifier_ct = B64
            .decode(&meta.verifier)
            .map_err(|_| "Corrupted verifier".to_string())?;

        let verifier_pt = decrypt_aead(&dek, &verifier_nonce, &verifier_ct, AAD_VERIFIER)
            .map_err(|_| "Falha na verificação de integridade do cofre.".to_string())?;
        if verifier_pt.as_slice() != VERIFIER_MAGIC {
            return Err("Falha na verificação criptográfica.".to_string());
        }

        if meta.failed_attempts > 0 || meta.lockout_until > 0 {
            meta.failed_attempts = 0;
            meta.lockout_until = 0;
            let _ = Self::save_meta(data_dir, &meta);
        }

        Ok(dek)
    }

    fn try_unwrap_with_recovery(meta: &VaultMeta, candidate: &str) -> Option<Zeroizing<[u8; 32]>> {
        if normalize_recovery_key(candidate).len() != 24 {
            return None;
        }
        let rs: [u8; 32] = B64.decode(meta.recovery_salt.as_ref()?).ok()?.try_into().ok()?;
        let ep: [u8; 32] = B64.decode(meta.recovery_ephemeral_pub.as_ref()?).ok()?.try_into().ok()?;
        let rn: [u8; 24] = B64.decode(meta.recovery_wrapped_dek_nonce.as_ref()?).ok()?.try_into().ok()?;
        let rw = B64.decode(meta.recovery_wrapped_dek.as_ref()?).ok()?;
        unwrap_dek_with_recovery_key(candidate, &rs, &ep, &rn, &rw).ok()
    }

    pub fn try_unlock(&self, passphrase: &str) -> Result<bool, String> {
        let _auth = self
            .auth_lock
            .lock()
            .map_err(|_| "Auth lock poisoned".to_string())?;
        let data_dir = {
            let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            if !Self::meta_path(&guard.data_dir).exists() {
                return Ok(false);
            }
            guard.data_dir.clone()
        };

        let dek = Self::verify_passphrase_only(&data_dir, passphrase)?;

        let manifest = Self::load_manifest(&data_dir, &dek)?;
        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        guard.dek = Some(dek);
        guard.manifest = Some(manifest);
        guard.last_activity = Instant::now();
        guard.stealth_burst_misses = 0;
        guard.stealth_cooldown_until = None;
        Ok(true)
    }

    /// Silent check used by the stealth sticky-note trigger: serializes with `auth_lock`
    /// and applies burst cooldowns + persistent lockout if abused rapidly.
    pub fn stealth_check_and_unlock(&self, candidate: &str) -> Result<bool, String> {
        if candidate.trim().len() < 4 {
            return Ok(false);
        }
        let _auth = self
            .auth_lock
            .lock()
            .map_err(|_| "Auth lock poisoned".to_string())?;
        let data_dir = {
            let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            if guard.dek.is_some() {
                return Ok(false);
            }
            let now = Instant::now();
            if let Some(until) = guard.stealth_cooldown_until {
                if now < until {
                    return Ok(false);
                }
            }
            if let Some(prev) = guard.last_stealth_attempt {
                let elapsed = prev.elapsed();
                if elapsed >= std::time::Duration::from_secs(20) {
                    guard.stealth_burst_misses = 0;
                    guard.stealth_cooldown_until = None;
                } else if elapsed.as_millis() < 120 && guard.stealth_burst_misses >= 2 {
                    guard.stealth_burst_misses = guard.stealth_burst_misses.saturating_add(1);
                    guard.stealth_cooldown_until = Some(now + std::time::Duration::from_secs(2));
                    return Ok(false);
                }
            }
            guard.last_stealth_attempt = Some(now);
            if !Self::meta_path(&guard.data_dir).exists() {
                return Ok(false);
            }
            guard.data_dir.clone()
        };

        let mut meta = match Self::load_meta(&data_dir)? {
            Some(m) => m,
            None => return Ok(false),
        };
        let now = Utc::now().timestamp();
        if meta.lockout_until > now {
            return Ok(false);
        }

        let salt_vec = B64
            .decode(&meta.salt)
            .map_err(|_| "Corrupted salt".to_string())?;
        let salt: [u8; 32] = salt_vec
            .try_into()
            .map_err(|_| "Invalid salt length".to_string())?;
        let m_kib = meta.argon2_m_kib.unwrap_or(ARGON2_LEGACY_M_KIB);
        let t_cost = meta.argon2_t_cost.unwrap_or(ARGON2_LEGACY_T_COST);
        let p_cost = meta.argon2_p_cost.unwrap_or(ARGON2_LEGACY_P_COST);
        let kek = derive_kek_with_params(candidate, &salt, m_kib, t_cost, p_cost)?;

        let wrapped_nonce_vec = B64
            .decode(&meta.wrapped_dek_nonce)
            .map_err(|_| "Corrupted nonce".to_string())?;
        let wrapped_nonce: [u8; 24] = wrapped_nonce_vec
            .try_into()
            .map_err(|_| "Invalid nonce length".to_string())?;
        let wrapped_dek = B64
            .decode(&meta.wrapped_dek)
            .map_err(|_| "Corrupted wrapped DEK".to_string())?;

        let record_stealth_miss = |meta_ref: &mut VaultMeta| {
            if let Ok(mut guard) = self.inner.lock() {
                guard.stealth_burst_misses = guard.stealth_burst_misses.saturating_add(1);
                if guard.stealth_burst_misses >= 12 {
                    let shift = (guard.stealth_burst_misses - 12).min(4);
                    let secs = 3_u64 * (1_u64 << shift);
                    guard.stealth_cooldown_until =
                        Some(Instant::now() + std::time::Duration::from_secs(secs));
                }
                if guard.stealth_burst_misses >= 24 {
                    meta_ref.failed_attempts = meta_ref.failed_attempts.saturating_add(1);
                    meta_ref.lockout_until = Utc::now().timestamp() + 30;
                    let _ = Self::save_meta(&data_dir, meta_ref);
                }
            }
        };

        let Ok(dek_vec) = decrypt_aead(&kek, &wrapped_nonce, &wrapped_dek, AAD_DEK) else {
            record_stealth_miss(&mut meta);
            return Ok(false);
        };
        let dek_arr: [u8; 32] = dek_vec
            .as_slice()
            .try_into()
            .map_err(|_| "Invalid DEK length".to_string())?;
        let dek = Zeroizing::new(dek_arr);

        let verifier_nonce_vec = B64
            .decode(&meta.verifier_nonce)
            .map_err(|_| "Corrupted verifier nonce".to_string())?;
        let verifier_nonce: [u8; 24] = verifier_nonce_vec
            .try_into()
            .map_err(|_| "Invalid verifier nonce".to_string())?;
        let verifier_ct = B64
            .decode(&meta.verifier)
            .map_err(|_| "Corrupted verifier".to_string())?;

        let Ok(verifier_pt) = decrypt_aead(&dek, &verifier_nonce, &verifier_ct, AAD_VERIFIER) else {
            record_stealth_miss(&mut meta);
            return Ok(false);
        };
        if verifier_pt.as_slice() != VERIFIER_MAGIC {
            record_stealth_miss(&mut meta);
            return Ok(false);
        }

        let manifest = Self::load_manifest(&data_dir, &dek)?;
        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        guard.dek = Some(dek);
        guard.manifest = Some(manifest);
        guard.last_activity = Instant::now();
        guard.stealth_burst_misses = 0;
        guard.stealth_cooldown_until = None;
        Ok(true)
    }

    pub fn lock(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.dek = None;
            guard.manifest = None;
        }
    }

    pub fn touch_activity(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.last_activity = Instant::now();
        }
    }

    pub fn change_passphrase(&self, current: &str, new_pass: &str) -> Result<(), String> {
        if new_pass.trim().len() < 8 {
            return Err("A nova senha ou frase mestre deve ter pelo menos 8 caracteres.".to_string());
        }
        let _auth = self
            .auth_lock
            .lock()
            .map_err(|_| "Auth lock poisoned".to_string())?;
        let data_dir = {
            let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            guard.data_dir.clone()
        };

        let existing_meta = Self::load_meta(&data_dir)?;
        let dek = Self::verify_passphrase_only(&data_dir, current)?;
        let new_salt = random_bytes::<32>();
        let new_kek = derive_kek_with_params(
            new_pass,
            &new_salt,
            ARGON2_DEFAULT_M_KIB,
            ARGON2_DEFAULT_T_COST,
            ARGON2_DEFAULT_P_COST,
        )?;
        let new_wrapped_nonce = random_bytes::<24>();
        let new_wrapped_dek = encrypt_aead(&new_kek, &new_wrapped_nonce, &*dek, AAD_DEK)?;
        let new_verifier_nonce = random_bytes::<24>();
        let new_verifier = encrypt_aead(&dek, &new_verifier_nonce, VERIFIER_MAGIC, AAD_VERIFIER)?;

        let meta = VaultMeta {
            version: 1,
            salt: B64.encode(new_salt),
            wrapped_dek_nonce: B64.encode(new_wrapped_nonce),
            wrapped_dek: B64.encode(new_wrapped_dek),
            verifier_nonce: B64.encode(new_verifier_nonce),
            verifier: B64.encode(new_verifier),
            failed_attempts: 0,
            lockout_until: 0,
            recovery_salt: existing_meta.as_ref().and_then(|m| m.recovery_salt.clone()),
            recovery_ephemeral_pub: existing_meta
                .as_ref()
                .and_then(|m| m.recovery_ephemeral_pub.clone()),
            recovery_wrapped_dek_nonce: existing_meta
                .as_ref()
                .and_then(|m| m.recovery_wrapped_dek_nonce.clone()),
            recovery_wrapped_dek: existing_meta
                .as_ref()
                .and_then(|m| m.recovery_wrapped_dek.clone()),
            argon2_m_kib: Some(ARGON2_DEFAULT_M_KIB),
            argon2_t_cost: Some(ARGON2_DEFAULT_T_COST),
            argon2_p_cost: Some(ARGON2_DEFAULT_P_COST),
        };
        Self::save_meta(&data_dir, &meta)?;
        Ok(())
    }

    pub fn get_manifest(&self) -> Result<VaultManifest, String> {
        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        guard.last_activity = Instant::now();
        guard
            .manifest
            .clone()
            .ok_or_else(|| "Cofre bloqueado.".to_string())
    }

    pub fn save_notes(&self, notes: Vec<StickyNote>) -> Result<VaultManifest, String> {
        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let data_dir = guard.data_dir.clone();
        let dek = guard
            .dek
            .as_ref()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?
            .clone();
        let manifest = guard
            .manifest
            .as_mut()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?;
        let mut referenced: HashSet<String> = notes
            .iter()
            .flat_map(|n| n.attachments.iter().map(|a| a.id.clone()))
            .collect();
        for n in &notes {
            if let Some(bg) = n.background_image.as_deref() {
                if let Some(bid) = bg.strip_prefix("vault:") {
                    referenced.insert(bid.to_string());
                }
            }
        }
        let mut orphaned_blobs: Vec<String> = Vec::new();
        manifest.note_blobs.retain(|b| {
            if referenced.contains(&b.id) {
                true
            } else {
                orphaned_blobs.push(b.blob_id.clone());
                false
            }
        });
        manifest.notes = notes;
        let updated = manifest.clone();
        Self::save_manifest(&data_dir, &dek, &updated)?;
        for blob_id in orphaned_blobs {
            let blob_path = Self::blobs_dir(&data_dir).join(format!("{blob_id}.lpb"));
            let _ = remove_file_if_exists(&blob_path);
        }
        guard.last_activity = Instant::now();
        Ok(updated)
    }

    pub fn create_folder(&self, parent_id: Option<String>, name: String) -> Result<VaultManifest, String> {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return Err("Nome da pasta não pode ser vazio.".to_string());
        }
        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let data_dir = guard.data_dir.clone();
        let dek = guard
            .dek
            .as_ref()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?
            .clone();
        let manifest = guard
            .manifest
            .as_mut()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?;
        manifest.folders.push(VaultFolder {
            id: Uuid::new_v4().to_string(),
            parent_id,
            name: trimmed,
            created_at: Utc::now().to_rfc3339(),
        });
        let updated = manifest.clone();
        Self::save_manifest(&data_dir, &dek, &updated)?;
        guard.last_activity = Instant::now();
        Ok(updated)
    }

    pub fn rename_folder(&self, folder_id: &str, name: String) -> Result<VaultManifest, String> {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return Err("Nome da pasta não pode ser vazio.".to_string());
        }
        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let data_dir = guard.data_dir.clone();
        let dek = guard
            .dek
            .as_ref()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?
            .clone();
        let manifest = guard
            .manifest
            .as_mut()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?;
        if let Some(folder) = manifest.folders.iter_mut().find(|f| f.id == folder_id) {
            folder.name = trimmed;
        } else {
            return Err("Pasta não encontrada.".to_string());
        }
        let updated = manifest.clone();
        Self::save_manifest(&data_dir, &dek, &updated)?;
        guard.last_activity = Instant::now();
        Ok(updated)
    }

    fn encrypt_stream_to_blob<R: Read>(
        data_dir: &Path,
        dek: &[u8; 32],
        mut reader: R,
        name: String,
        mime_type: String,
        folder_id: Option<String>,
    ) -> Result<VaultFile, String> {
        let blobs_dir = Self::blobs_dir(data_dir);
        ensure_private_dir(&blobs_dir)?;

        let blob_id = Uuid::new_v4().to_string();
        let blob_path = blobs_dir.join(format!("{blob_id}.lpb"));
        let prefix = random_bytes::<16>();

        let mut out = create_new_private_file(&blob_path)
            .map_err(|e| format!("Failed to create blob: {e}"))?;

        let mut buf = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
        let mut chunk_idx: u64 = 0;
        let mut total_bytes: u64 = 0;

        loop {
            let mut filled = 0;
            while filled < CHUNK_SIZE {
                let n = reader
                    .read(&mut buf[filled..])
                    .map_err(|e| format!("Read input failed: {e}"))?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            if filled == 0 {
                break;
            }

            let nonce = chunk_nonce(&prefix, chunk_idx);
            let aad = chunk_aad(&blob_id, chunk_idx);
            let ct = encrypt_aead(dek, &nonce, &buf[..filled], &aad)?;
            out.write_all(&ct)
                .map_err(|e| format!("Write blob failed: {e}"))?;

            total_bytes += filled as u64;
            chunk_idx += 1;
        }
        out.sync_all().map_err(|e| format!("Sync blob failed: {e}"))?;

        let kind = classify_mime(&mime_type, &name);
        Ok(VaultFile {
            id: Uuid::new_v4().to_string(),
            folder_id,
            name,
            mime_type,
            kind,
            size_bytes: total_bytes,
            blob_id,
            chunk_size: CHUNK_SIZE,
            nonce_prefix: B64.encode(prefix),
            created_at: Utc::now().to_rfc3339(),
        })
    }

    pub fn import_paths(
        &self,
        paths: Vec<String>,
        target_folder_id: Option<String>,
    ) -> Result<VaultManifest, String> {
        let (data_dir, dek) = {
            let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            let dek = guard
                .dek
                .as_ref()
                .ok_or_else(|| "Cofre bloqueado.".to_string())?
                .clone();
            (guard.data_dir.clone(), dek)
        };

        let mut new_folders: Vec<VaultFolder> = Vec::new();
        let mut new_files: Vec<VaultFile> = Vec::new();

        for raw_path in paths {
            let p = PathBuf::from(&raw_path);
            if !p.exists() {
                continue;
            }
            if p.is_file() {
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("arquivo")
                    .to_string();
                let mime = mime_guess::from_path(&p)
                    .first_or_octet_stream()
                    .essence_str()
                    .to_string();
                let file = File::open(&p).map_err(|e| format!("Open file failed: {e}"))?;
                let vf = Self::encrypt_stream_to_blob(
                    &data_dir,
                    &dek,
                    file,
                    name,
                    mime,
                    target_folder_id.clone(),
                )?;
                new_files.push(vf);
            } else if p.is_dir() {
                let root_name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Pasta")
                    .to_string();
                let root_folder_id = Uuid::new_v4().to_string();
                new_folders.push(VaultFolder {
                    id: root_folder_id.clone(),
                    parent_id: target_folder_id.clone(),
                    name: root_name,
                    created_at: Utc::now().to_rfc3339(),
                });

                let mut dir_map: HashMap<PathBuf, String> = HashMap::new();
                dir_map.insert(p.clone(), root_folder_id);

                for entry in WalkDir::new(&p).into_iter().filter_map(Result::ok) {
                    let ep = entry.path().to_path_buf();
                    if ep == p {
                        continue;
                    }
                    let parent_id = ep
                        .parent()
                        .and_then(|par| dir_map.get(par))
                        .cloned()
                        .or_else(|| dir_map.get(&p).cloned());

                    if entry.file_type().is_dir() {
                        let fid = Uuid::new_v4().to_string();
                        let fname = ep
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("Subpasta")
                            .to_string();
                        new_folders.push(VaultFolder {
                            id: fid.clone(),
                            parent_id,
                            name: fname,
                            created_at: Utc::now().to_rfc3339(),
                        });
                        dir_map.insert(ep, fid);
                    } else if entry.file_type().is_file() {
                        let name = ep
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("arquivo")
                            .to_string();
                        let mime = mime_guess::from_path(&ep)
                            .first_or_octet_stream()
                            .essence_str()
                            .to_string();
                        let file = File::open(&ep).map_err(|e| format!("Open file failed: {e}"))?;
                        let vf =
                            Self::encrypt_stream_to_blob(&data_dir, &dek, file, name, mime, parent_id)?;
                        new_files.push(vf);
                    }
                }
            }
        }

        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let manifest = guard
            .manifest
            .as_mut()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?;
        manifest.folders.extend(new_folders);
        manifest.files.extend(new_files);
        let updated = manifest.clone();
        Self::save_manifest(&data_dir, &dek, &updated)?;
        guard.last_activity = Instant::now();
        Ok(updated)
    }

    pub fn import_bytes(
        &self,
        name: String,
        mime_type: String,
        bytes: Vec<u8>,
        folder_id: Option<String>,
    ) -> Result<VaultManifest, String> {
        let (data_dir, dek) = {
            let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            let dek = guard
                .dek
                .as_ref()
                .ok_or_else(|| "Cofre bloqueado.".to_string())?
                .clone();
            (guard.data_dir.clone(), dek)
        };
        let clean_bytes = Zeroizing::new(bytes);
        let vf = Self::encrypt_stream_to_blob(
            &data_dir,
            &dek,
            clean_bytes.as_slice(),
            name,
            mime_type,
            folder_id,
        )?;
        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let manifest = guard
            .manifest
            .as_mut()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?;
        manifest.files.push(vf);
        let updated = manifest.clone();
        Self::save_manifest(&data_dir, &dek, &updated)?;
        guard.last_activity = Instant::now();
        Ok(updated)
    }

    pub fn delete_file(&self, file_id: &str) -> Result<VaultManifest, String> {
        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let data_dir = guard.data_dir.clone();
        let dek = guard
            .dek
            .as_ref()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?
            .clone();
        let manifest = guard
            .manifest
            .as_mut()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?;
        let idx = manifest
            .files
            .iter()
            .position(|f| f.id == file_id)
            .ok_or_else(|| "Arquivo não encontrado.".to_string())?;
        let removed = manifest.files.remove(idx);
        let blob_path = Self::blobs_dir(&data_dir).join(format!("{}.lpb", removed.blob_id));
        remove_file_if_exists(&blob_path)?;
        let updated = manifest.clone();
        Self::save_manifest(&data_dir, &dek, &updated)?;
        guard.last_activity = Instant::now();
        Ok(updated)
    }

    pub fn delete_folder(&self, folder_id: &str) -> Result<VaultManifest, String> {
        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let data_dir = guard.data_dir.clone();
        let dek = guard
            .dek
            .as_ref()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?
            .clone();
        let manifest = guard
            .manifest
            .as_mut()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?;

        // Collect folder_id and all nested descendant folder IDs
        let mut target_folders = vec![folder_id.to_string()];
        let mut changed = true;
        while changed {
            changed = false;
            for f in &manifest.folders {
                if let Some(pid) = &f.parent_id {
                    if target_folders.contains(pid) && !target_folders.contains(&f.id) {
                        target_folders.push(f.id.clone());
                        changed = true;
                    }
                }
            }
        }

        let mut blobs_to_delete = Vec::new();
        manifest.files.retain(|file| {
            if let Some(fid) = &file.folder_id {
                if target_folders.contains(fid) {
                    blobs_to_delete.push(file.blob_id.clone());
                    return false;
                }
            }
            true
        });
        manifest.folders.retain(|f| !target_folders.contains(&f.id));

        for blob_id in blobs_to_delete {
            let blob_path = Self::blobs_dir(&data_dir).join(format!("{blob_id}.lpb"));
            remove_file_if_exists(&blob_path)?;
        }

        let updated = manifest.clone();
        Self::save_manifest(&data_dir, &dek, &updated)?;
        guard.last_activity = Instant::now();
        Ok(updated)
    }

    /// Reads an arbitrary plaintext byte range [start..=end] from an encrypted blob in zeroized RAM.
    pub fn read_blob_range(
        &self,
        file_id: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<(String, u64, Zeroizing<Vec<u8>>), String> {
        let (data_dir, dek, file_meta) = {
            let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            guard.last_activity = Instant::now();
            let dek = guard
                .dek
                .as_ref()
                .ok_or_else(|| "Cofre bloqueado.".to_string())?
                .clone();
            let manifest = guard
                .manifest
                .as_ref()
                .ok_or_else(|| "Cofre bloqueado.".to_string())?;
            let vf = manifest
                .files
                .iter()
                .chain(manifest.note_blobs.iter())
                .find(|f| f.id == file_id)
                .cloned()
                .ok_or_else(|| "Arquivo não encontrado.".to_string())?;
            (guard.data_dir.clone(), dek, vf)
        };

        if file_meta.size_bytes == 0 {
            return Ok((file_meta.mime_type, 0, Zeroizing::new(Vec::new())));
        }

        let clamped_end = end_inclusive.min(file_meta.size_bytes - 1);
        if start > clamped_end {
            return Err("Range out of bounds".to_string());
        }

        let chunk_size = file_meta.chunk_size as u64;
        let prefix_vec = B64
            .decode(&file_meta.nonce_prefix)
            .map_err(|_| "Invalid nonce prefix".to_string())?;
        let prefix: [u8; 16] = prefix_vec
            .try_into()
            .map_err(|_| "Invalid nonce prefix len".to_string())?;

        let blob_path = Self::blobs_dir(&data_dir).join(format!("{}.lpb", file_meta.blob_id));
        let mut f = File::open(&blob_path).map_err(|e| format!("Open blob failed: {e}"))?;

        let first_chunk = start / chunk_size;
        let last_chunk = clamped_end / chunk_size;
        let out_cap = (clamped_end - start + 1) as usize;
        let mut out = Zeroizing::new(Vec::with_capacity(out_cap));

        let disk_stride = chunk_size + POLY1305_TAG_LEN as u64;

        for idx in first_chunk..=last_chunk {
            let chunk_pt_start = idx * chunk_size;
            let chunk_pt_len = (file_meta.size_bytes - chunk_pt_start).min(chunk_size);
            let disk_offset = idx * disk_stride;
            let disk_len = (chunk_pt_len as usize) + POLY1305_TAG_LEN;

            f.seek(SeekFrom::Start(disk_offset))
                .map_err(|e| format!("Seek blob failed: {e}"))?;
            let mut ct_buf = vec![0u8; disk_len];
            f.read_exact(&mut ct_buf)
                .map_err(|e| format!("Read blob chunk failed: {e}"))?;

            let nonce = chunk_nonce(&prefix, idx);
            let aad = chunk_aad(&file_meta.blob_id, idx);
            let pt_chunk = decrypt_aead(&dek, &nonce, &ct_buf, &aad)?;

            let slice_start = if idx == first_chunk {
                (start % chunk_size) as usize
            } else {
                0
            };
            let slice_end = if idx == last_chunk {
                ((clamped_end % chunk_size) as usize) + 1
            } else {
                pt_chunk.len()
            };
            out.extend_from_slice(&pt_chunk[slice_start..slice_end]);
        }

        Ok((file_meta.mime_type, file_meta.size_bytes, out))
    }

    pub fn allocate_unique_export_file(
        dir: &Path,
        safe_name: &str,
    ) -> Result<(PathBuf, File), String> {
        let clean = sanitize_filename(safe_name);
        let p = Path::new(&clean);
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("arquivo");
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty());

        for attempt in 0u32..10_000 {
            let candidate_name = if attempt == 0 {
                clean.clone()
            } else if let Some(e) = ext {
                format!("{stem} ({attempt}).{e}")
            } else {
                format!("{stem} ({attempt})")
            };
            let candidate = dir.join(&candidate_name);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => return Ok((candidate, file)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("Falha ao criar arquivo de exportação: {e}")),
            }
        }
        Err("Muitos arquivos com o mesmo nome na pasta de destino.".to_string())
    }

    fn allocate_unique_export_dir(parent: &Path, safe_name: &str) -> Result<PathBuf, String> {
        let clean = sanitize_filename(safe_name);
        for attempt in 0u32..10_000 {
            let candidate_name = if attempt == 0 {
                clean.clone()
            } else {
                format!("{clean} ({attempt})")
            };
            let candidate = parent.join(&candidate_name);
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("Create export dir failed: {e}")),
            }
        }
        Err("Muitas pastas com o mesmo nome no destino.".to_string())
    }

    pub fn export_file_to_dir(&self, file_id: &str, dest_dir: &str) -> Result<String, String> {
        let dir_path = PathBuf::from(dest_dir);
        if !dir_path.is_dir() {
            return Err("Pasta de destino inválida.".to_string());
        }
        let (data_dir, dek, vf) = {
            let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            let dek = guard
                .dek
                .as_ref()
                .ok_or_else(|| "Cofre bloqueado.".to_string())?
                .clone();
            let manifest = guard
                .manifest
                .as_ref()
                .ok_or_else(|| "Cofre bloqueado.".to_string())?;
            let vf = manifest
                .files
                .iter()
                .chain(manifest.note_blobs.iter())
                .find(|f| f.id == file_id)
                .cloned()
                .ok_or_else(|| "Arquivo não encontrado.".to_string())?;
            (guard.data_dir.clone(), dek, vf)
        };

        let (target_path, out) = Self::allocate_unique_export_file(&dir_path, &vf.name)?;
        if let Err(err) = Self::decrypt_blob_to_file(&data_dir, &dek, &vf, out) {
            let _ = fs::remove_file(&target_path);
            return Err(err);
        }
        Ok(target_path.to_string_lossy().to_string())
    }

    pub fn export_folder_to_dir(&self, folder_id: &str, dest_dir: &str) -> Result<String, String> {
        let dir_path_root = PathBuf::from(dest_dir);
        if !dir_path_root.is_dir() {
            return Err("Pasta de destino inválida.".to_string());
        }
        let (data_dir, dek, manifest) = {
            let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            let dek = guard
                .dek
                .as_ref()
                .ok_or_else(|| "Cofre bloqueado.".to_string())?
                .clone();
            let manifest = guard
                .manifest
                .as_ref()
                .ok_or_else(|| "Cofre bloqueado.".to_string())?
                .clone();
            (guard.data_dir.clone(), dek, manifest)
        };

        let root_folder = manifest
            .folders
            .iter()
            .find(|f| f.id == folder_id)
            .ok_or_else(|| "Pasta não encontrada.".to_string())?;

        let root_dest = Self::allocate_unique_export_dir(&dir_path_root, &root_folder.name)?;

        let mut folder_paths: HashMap<String, PathBuf> = HashMap::new();
        folder_paths.insert(root_folder.id.clone(), root_dest.clone());

        let mut progress = true;
        while progress {
            progress = false;
            for f in &manifest.folders {
                if folder_paths.contains_key(&f.id) {
                    continue;
                }
                if let Some(pid) = &f.parent_id {
                    if let Some(parent_path) = folder_paths.get(pid).cloned() {
                        let this_path = Self::allocate_unique_export_dir(&parent_path, &f.name)?;
                        folder_paths.insert(f.id.clone(), this_path);
                        progress = true;
                    }
                }
            }
        }

        for file in &manifest.files {
            if let Some(fid) = &file.folder_id {
                if let Some(dir_path) = folder_paths.get(fid) {
                    let (out_path, out) = Self::allocate_unique_export_file(dir_path, &file.name)?;
                    if let Err(err) = Self::decrypt_blob_to_file(&data_dir, &dek, file, out) {
                        let _ = fs::remove_file(&out_path);
                        return Err(err);
                    }
                }
            }
        }

        Ok(root_dest.to_string_lossy().to_string())
    }

    fn decrypt_blob_to_file(
        data_dir: &Path,
        dek: &[u8; 32],
        vf: &VaultFile,
        mut out: File,
    ) -> Result<(), String> {
        if vf.size_bytes == 0 {
            out.sync_all().map_err(|e| format!("Sync output failed: {e}"))?;
            return Ok(());
        }

        let prefix_vec = B64
            .decode(&vf.nonce_prefix)
            .map_err(|_| "Invalid nonce prefix".to_string())?;
        let prefix: [u8; 16] = prefix_vec
            .try_into()
            .map_err(|_| "Invalid nonce prefix len".to_string())?;

        let blob_path = Self::blobs_dir(data_dir).join(format!("{}.lpb", vf.blob_id));
        let mut f = File::open(&blob_path).map_err(|e| format!("Open blob failed: {e}"))?;

        let chunk_size = vf.chunk_size as u64;
        let total_chunks = vf.size_bytes.div_ceil(chunk_size);
        for idx in 0..total_chunks {
            let chunk_pt_start = idx * chunk_size;
            let chunk_pt_len = (vf.size_bytes - chunk_pt_start).min(chunk_size) as usize;
            let mut ct_buf = vec![0u8; chunk_pt_len + POLY1305_TAG_LEN];
            f.read_exact(&mut ct_buf)
                .map_err(|e| format!("Read blob chunk failed: {e}"))?;
            let nonce = chunk_nonce(&prefix, idx);
            let aad = chunk_aad(&vf.blob_id, idx);
            let pt = decrypt_aead(dek, &nonce, &ct_buf, &aad)?;
            out.write_all(&pt)
                .map_err(|e| format!("Write output file failed: {e}"))?;
        }
        out.sync_all().map_err(|e| format!("Sync output failed: {e}"))?;
        Ok(())
    }

    /// Requires valid passphrase AND explicit confirmation text before securely shredding all vault data.
    pub fn verify_and_destroy_vault(
        &self,
        passphrase: &str,
        confirmed: bool,
        also_wipe_public: bool,
    ) -> Result<(), String> {
        if !confirmed {
            return Err("Confirmação explícita obrigatória para apagar os dados.".to_string());
        }
        let _auth = self
            .auth_lock
            .lock()
            .map_err(|_| "Auth lock poisoned".to_string())?;
        let data_dir = {
            let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            guard.data_dir.clone()
        };

        // Verify passphrase first; if wrong, refuses and aborts without touching any files.
        let _dek = Self::verify_passphrase_only(&data_dir, passphrase)?;

        // Lock memory and release guard handle first
        {
            let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            guard.dek = None;
            guard.manifest = None;
            guard.guard_handle = None;
        }

        let vault_dir = Self::vault_dir(&data_dir);
        remove_vault_fs_protection(&vault_dir, true);

        let guard_path = vault_dir.join(".lockpad.guard");
        if guard_path.exists() {
            let _ = remove_file_if_exists(&guard_path);
        }

        // Remove wrapped DEK, encrypted manifest, and blobs (cryptographic erasure)
        let blobs_dir = Self::blobs_dir(&data_dir);
        if blobs_dir.exists() {
            let _ = fs::remove_dir_all(&blobs_dir);
        }

        remove_file_if_exists(&Self::manifest_path(&data_dir))?;
        remove_file_if_exists(&Self::meta_path(&data_dir))?;
        if vault_dir.exists() {
            let _ = fs::remove_dir_all(&vault_dir);
        }

        if also_wipe_public {
            remove_file_if_exists(&Self::public_store_path(&data_dir))?;
            let pub_media = Self::public_media_dir(&data_dir);
            if pub_media.exists() {
                let _ = fs::remove_dir_all(&pub_media);
            }
        }

        Ok(())
    }

    pub fn set_note_background_bytes(
        &self,
        note_id: &str,
        is_vault: bool,
        name: String,
        mime_type: String,
        bytes: Vec<u8>,
    ) -> Result<String, String> {
        const MAX_BG_MEDIA_BYTES: usize = 24 * 1024 * 1024;
        if bytes.is_empty() || bytes.len() > MAX_BG_MEDIA_BYTES {
            return Err("Imagem/GIF de fundo inválida ou maior que 24 MiB.".to_string());
        }
        let mime_clean = mime_type.trim().to_ascii_lowercase();
        if !matches!(mime_clean.as_str(), "image/jpeg" | "image/png" | "image/gif") {
            return Err("Formato de fundo não suportado (use PNG, JPEG ou GIF).".to_string());
        }

        if is_vault {
            let (data_dir, dek) = {
                let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
                let dek = guard
                    .dek
                    .as_ref()
                    .ok_or_else(|| "Cofre bloqueado.".to_string())?
                    .clone();
                (guard.data_dir.clone(), dek)
            };
            let vf = Self::encrypt_stream_to_blob(
                &data_dir,
                &dek,
                std::io::Cursor::new(bytes),
                sanitize_filename(&name),
                mime_clean,
                None,
            )?;
            let bg_ref = format!("vault:{}", vf.id);

            let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            let manifest = guard
                .manifest
                .as_mut()
                .ok_or_else(|| "Cofre bloqueado.".to_string())?;
            let old_bg_id = manifest
                .notes
                .iter_mut()
                .find(|n| n.id == note_id)
                .and_then(|n| {
                    let prev = n
                        .background_image
                        .as_deref()
                        .and_then(|s| s.strip_prefix("vault:"))
                        .map(|s| s.to_string());
                    n.background_image = Some(bg_ref.clone());
                    n.updated_at = Utc::now().to_rfc3339();
                    prev
                });
            manifest.note_blobs.push(vf);

            if let Some(old_id) = old_bg_id {
                let still_used = manifest.notes.iter().any(|n| {
                    n.attachments.iter().any(|a| a.id == old_id)
                        || n.background_image.as_deref() == Some(&format!("vault:{old_id}"))
                });
                if !still_used {
                    let mut remove_blob = None;
                    manifest.note_blobs.retain(|b| {
                        if b.id == old_id {
                            remove_blob = Some(b.blob_id.clone());
                            false
                        } else {
                            true
                        }
                    });
                    if let Some(bid) = remove_blob {
                        let _ = remove_file_if_exists(&Self::blobs_dir(&data_dir).join(format!("{bid}.lpb")));
                    }
                }
            }
            let updated = manifest.clone();
            Self::save_manifest(&data_dir, &dek, &updated)?;
            guard.last_activity = Instant::now();
            Ok(bg_ref)
        } else {
            let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            let media_dir = Self::public_media_dir(&guard.data_dir);
            fs::create_dir_all(&media_dir).map_err(|e| format!("Create media dir failed: {e}"))?;
            let stored_name = format!("bg_{}_{}", Uuid::new_v4(), sanitize_filename(&name));
            let dest = media_dir.join(&stored_name);
            fs::write(&dest, &bytes).map_err(|e| format!("Falha ao salvar fundo: {e}"))?;
            let bg_ref = format!("pubmedia:{stored_name}");

            let mut store = Self::load_public_store(&guard.data_dir)?;
            let old_bg_name = store
                .notes
                .iter_mut()
                .find(|n| n.id == note_id)
                .and_then(|n| {
                    let prev = n
                        .background_image
                        .as_deref()
                        .and_then(|s| s.strip_prefix("pubmedia:"))
                        .map(|s| s.to_string());
                    n.background_image = Some(bg_ref.clone());
                    n.updated_at = Utc::now().to_rfc3339();
                    prev
                });
            if let Some(old_name) = old_bg_name {
                let still_used = store.notes.iter().any(|n| {
                    n.attachments.iter().any(|a| a.stored_name == old_name)
                        || n.background_image.as_deref() == Some(&format!("pubmedia:{old_name}"))
                });
                if !still_used {
                    let old_path = media_dir.join(sanitize_filename(&old_name));
                    if old_path.exists() {
                        let _ = fs::remove_file(&old_path);
                    }
                }
            }
            Self::save_public_store(&guard.data_dir, &store)?;
            Ok(bg_ref)
        }
    }

    pub fn attach_public_files(
        &self,
        note_id: &str,
        paths: Vec<String>,
    ) -> Result<Vec<StickyNote>, String> {
        let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let media_dir = Self::public_media_dir(&guard.data_dir);
        fs::create_dir_all(&media_dir).map_err(|e| format!("Create media dir failed: {e}"))?;

        let mut store = Self::load_public_store(&guard.data_dir)?;
        let note = store
            .notes
            .iter_mut()
            .find(|n| n.id == note_id)
            .ok_or_else(|| "Nota não encontrada.".to_string())?;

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
            let safe = sanitize_filename(&name);
            let id = Uuid::new_v4().to_string();
            let stored_name = format!("{id}_{safe}");
            let dest = media_dir.join(&stored_name);
            fs::copy(&p, &dest).map_err(|e| format!("Falha ao anexar arquivo: {e}"))?;
            let size_bytes = fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
            let mime_type = mime_guess::from_path(&p)
                .first_or_octet_stream()
                .essence_str()
                .to_string();
            let kind = classify_mime(&mime_type, &name);

            note.attachments.push(NoteAttachment {
                id,
                name,
                mime_type,
                kind,
                size_bytes,
                stored_name,
            });
        }
        note.updated_at = Utc::now().to_rfc3339();
        Self::save_public_store(&guard.data_dir, &store)?;
        Ok(store.notes)
    }

    pub fn remove_public_attachment(
        &self,
        note_id: &str,
        attachment_id: &str,
    ) -> Result<Vec<StickyNote>, String> {
        let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let mut store = Self::load_public_store(&guard.data_dir)?;
        if let Some(note) = store.notes.iter_mut().find(|n| n.id == note_id) {
            if let Some(pos) = note.attachments.iter().position(|a| a.id == attachment_id) {
                let removed = note.attachments.remove(pos);
                let path = Self::public_media_dir(&guard.data_dir).join(sanitize_filename(&removed.stored_name));
                if path.exists() {
                    let _ = fs::remove_file(&path);
                }
            }
            note.updated_at = Utc::now().to_rfc3339();
            Self::save_public_store(&guard.data_dir, &store)?;
        }
        Ok(store.notes)
    }

    pub fn export_public_attachment(
        &self,
        stored_name: &str,
        original_name: &str,
        dest_dir: &str,
    ) -> Result<String, String> {
        let dir_path = PathBuf::from(dest_dir);
        if !dir_path.is_dir() {
            return Err("Pasta de destino inválida.".to_string());
        }
        let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let src = Self::public_media_dir(&guard.data_dir).join(sanitize_filename(stored_name));
        if !src.is_file() {
            return Err("Arquivo anexo não encontrado.".to_string());
        }
        let (dest, mut out_file) = Self::allocate_unique_export_file(&dir_path, original_name)?;
        let mut src_file =
            File::open(&src).map_err(|e| format!("Falha ao abrir anexo para exportar: {e}"))?;
        if let Err(err) = std::io::copy(&mut src_file, &mut out_file)
            .and_then(|_| out_file.sync_all())
            .map_err(|e| format!("Falha ao exportar anexo: {e}"))
        {
            drop(out_file);
            let _ = fs::remove_file(&dest);
            return Err(err);
        }
        Ok(dest.to_string_lossy().to_string())
    }

    pub fn attach_vault_note_files(
        &self,
        note_id: &str,
        paths: Vec<String>,
    ) -> Result<VaultManifest, String> {
        let (data_dir, dek) = {
            let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            let dek = guard
                .dek
                .as_ref()
                .ok_or_else(|| "Cofre bloqueado.".to_string())?
                .clone();
            (guard.data_dir.clone(), dek)
        };

        let mut new_blobs: Vec<VaultFile> = Vec::new();
        let mut new_atts: Vec<NoteAttachment> = Vec::new();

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
            let mime = mime_guess::from_path(&p)
                .first_or_octet_stream()
                .essence_str()
                .to_string();
            let file = File::open(&p).map_err(|e| format!("Open file failed: {e}"))?;
            let vf = Self::encrypt_stream_to_blob(&data_dir, &dek, file, name, mime, None)?;
            new_atts.push(NoteAttachment {
                id: vf.id.clone(),
                name: vf.name.clone(),
                mime_type: vf.mime_type.clone(),
                kind: vf.kind.clone(),
                size_bytes: vf.size_bytes,
                stored_name: vf.id.clone(),
            });
            new_blobs.push(vf);
        }

        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let manifest = guard
            .manifest
            .as_mut()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?;
        let note = manifest
            .notes
            .iter_mut()
            .find(|n| n.id == note_id)
            .ok_or_else(|| "Nota do cofre não encontrada.".to_string())?;
        note.attachments.extend(new_atts);
        note.updated_at = Utc::now().to_rfc3339();
        manifest.note_blobs.extend(new_blobs);
        let updated = manifest.clone();
        Self::save_manifest(&data_dir, &dek, &updated)?;
        guard.last_activity = Instant::now();
        Ok(updated)
    }

    pub fn remove_vault_note_attachment(
        &self,
        note_id: &str,
        attachment_id: &str,
    ) -> Result<VaultManifest, String> {
        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let data_dir = guard.data_dir.clone();
        let dek = guard
            .dek
            .as_ref()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?
            .clone();
        let manifest = guard
            .manifest
            .as_mut()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?;
        if let Some(note) = manifest.notes.iter_mut().find(|n| n.id == note_id) {
            note.attachments.retain(|a| a.id != attachment_id);
            note.updated_at = Utc::now().to_rfc3339();
        }
        let mut blob_id_to_shred: Option<String> = None;
        manifest.note_blobs.retain(|b| {
            if b.id == attachment_id {
                blob_id_to_shred = Some(b.blob_id.clone());
                false
            } else {
                true
            }
        });
        let updated = manifest.clone();
        Self::save_manifest(&data_dir, &dek, &updated)?;
        if let Some(bid) = blob_id_to_shred {
            let blob_path = Self::blobs_dir(&data_dir).join(format!("{bid}.lpb"));
            let _ = remove_file_if_exists(&blob_path);
        }
        guard.last_activity = Instant::now();
        Ok(updated)
    }

    pub fn get_file_meta(&self, file_id: &str) -> Result<VaultFile, String> {
        let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let manifest = guard
            .manifest
            .as_ref()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?;
        manifest
            .files
            .iter()
            .chain(manifest.note_blobs.iter())
            .find(|f| f.id == file_id)
            .cloned()
            .ok_or_else(|| "Arquivo não encontrado no cofre.".to_string())
    }

    pub fn public_file_path(&self, stored_name: &str) -> Result<PathBuf, String> {
        let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        Ok(Self::public_media_dir(&guard.data_dir).join(sanitize_filename(stored_name)))
    }

    /// Saves a received note (and/or its binary attachments) directly from RAM into the encrypted vault.
    pub fn import_p2p_note_to_vault(
        &self,
        title: String,
        content: String,
        color: String,
        is_checklist: bool,
        checklist: Vec<ChecklistItem>,
        attachments: Vec<(String, String, Zeroizing<Vec<u8>>)>,
    ) -> Result<VaultManifest, String> {
        let (data_dir, dek) = {
            let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
            let dek = guard
                .dek
                .as_ref()
                .ok_or_else(|| "Cofre bloqueado.".to_string())?
                .clone();
            (guard.data_dir.clone(), dek)
        };

        let mut new_blobs: Vec<VaultFile> = Vec::new();
        let mut new_atts: Vec<NoteAttachment> = Vec::new();
        for (name, mime_type, bytes) in attachments {
            let vf = Self::encrypt_stream_to_blob(
                &data_dir,
                &dek,
                bytes.as_slice(),
                name,
                mime_type,
                None,
            )?;
            new_atts.push(NoteAttachment {
                id: vf.id.clone(),
                name: vf.name.clone(),
                mime_type: vf.mime_type.clone(),
                kind: vf.kind.clone(),
                size_bytes: vf.size_bytes,
                stored_name: vf.id.clone(),
            });
            new_blobs.push(vf);
        }

        let now = Utc::now().to_rfc3339();
        let note = StickyNote {
            id: Uuid::new_v4().to_string(),
            title,
            content,
            color,
            background_image: None,
            font_size: None,
            font_family: None,
            attachments: new_atts,
            desktop_widget: false,
            is_checklist,
            checklist,
            pinned: false,
            created_at: now.clone(),
            updated_at: now,
        };

        let mut guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let manifest = guard
            .manifest
            .as_mut()
            .ok_or_else(|| "Cofre bloqueado.".to_string())?;
        manifest.notes.insert(0, note);
        manifest.note_blobs.extend(new_blobs);
        let updated = manifest.clone();
        Self::save_manifest(&data_dir, &dek, &updated)?;
        guard.last_activity = Instant::now();
        Ok(updated)
    }

    /// Saves a received note (and/or its binary attachments) as a normal (public) sticky note.
    pub fn import_p2p_note_to_public(
        &self,
        title: String,
        content: String,
        color: String,
        is_checklist: bool,
        checklist: Vec<ChecklistItem>,
        attachments: Vec<(String, String, Zeroizing<Vec<u8>>)>,
    ) -> Result<Vec<StickyNote>, String> {
        let guard = self.inner.lock().map_err(|_| "Lock poisoned".to_string())?;
        let media_dir = Self::public_media_dir(&guard.data_dir);
        fs::create_dir_all(&media_dir).map_err(|e| format!("Create media dir failed: {e}"))?;
        let mut store = Self::load_public_store(&guard.data_dir)?;

        let mut new_atts: Vec<NoteAttachment> = Vec::new();
        for (name, mime_type, bytes) in attachments {
            let safe = sanitize_filename(&name);
            let id = Uuid::new_v4().to_string();
            let stored_name = format!("{id}_{safe}");
            let dest = media_dir.join(&stored_name);
            fs::write(&dest, bytes.as_slice())
                .map_err(|e| format!("Falha ao gravar anexo recebido: {e}"))?;
            let size_bytes = bytes.len() as u64;
            let kind = classify_mime(&mime_type, &name);
            new_atts.push(NoteAttachment {
                id,
                name,
                mime_type,
                kind,
                size_bytes,
                stored_name,
            });
        }

        let now = Utc::now().to_rfc3339();
        let note = StickyNote {
            id: Uuid::new_v4().to_string(),
            title,
            content,
            color,
            background_image: None,
            font_size: None,
            font_family: None,
            attachments: new_atts,
            desktop_widget: false,
            is_checklist,
            checklist,
            pinned: false,
            created_at: now.clone(),
            updated_at: now,
        };
        store.notes.insert(0, note);
        Self::save_public_store(&guard.data_dir, &store)?;
        Ok(store.notes)
    }
}

pub fn is_default_welcome_note(title: &str) -> bool {
    title == "Bem-vindo ao LockPad"
        || title == "Welcome to LockPad"
        || title == "Bienvenido a LockPad"
}

pub fn default_public_welcome(lang: &str) -> (String, String) {
    match lang {
        "en" => (
            "Welcome to LockPad".to_string(),
            "Your quick sticky notes stay here.\n\nTip: set your master password or passphrase in Settings to unlock your encrypted vault by typing it directly inside any note."
                .to_string(),
        ),
        "es" => (
            "Bienvenido a LockPad".to_string(),
            "Tus notas rápidas quedan aquí.\n\nConsejo: configura tu contraseña o frase maestra en Configuración para desbloquear tu bóveda cifrada escribiéndola directamente en una nota."
                .to_string(),
        ),
        _ => (
            "Bem-vindo ao LockPad".to_string(),
            "Suas anotações rápidas ficam aqui.\n\nDica: configure sua senha ou frase mestre nas Configurações para desbloquear seu cofre criptografado digitando a frase direto em uma nota."
                .to_string(),
        ),
    }
}

fn default_vault_welcome(lang: &str) -> (String, String) {
    match lang {
        "en" => (
            "Secure Vault Activated".to_string(),
            "This space is protected with Argon2id + XChaCha20-Poly1305.\n\nYou can write private notes and attach or drag images, videos, audio, and entire folders here. Everything is encrypted locally before touching disk."
                .to_string(),
        ),
        "es" => (
            "Bóveda Segura Activada".to_string(),
            "Este espacio está protegido con Argon2id + XChaCha20-Poly1305.\n\nPuedes escribir notas privadas y adjuntar o arrastrar imágenes, videos, audios y carpetas enteras aquí. Todo se cifra localmente antes de tocar el disco."
                .to_string(),
        ),
        _ => (
            "Cofre Seguro Ativado".to_string(),
            "Este espaço é protegido com Argon2id + XChaCha20-Poly1305.\n\nVocê pode escrever notas privadas, anexar ou arrastar imagens, vídeos, áudios e pastas inteiras para cá. Tudo é criptografado localmente antes de tocar o disco."
                .to_string(),
        ),
    }
}

#[cfg(target_os = "windows")]
pub fn apply_app_data_protection(data_dir: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    if data_dir.exists() {
        let _ = std::process::Command::new("icacls")
            .args([
                data_dir.to_string_lossy().as_ref(),
                "/deny",
                "*S-1-1-0:(DE,DC)",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    let pub_path = VaultManager::public_store_path(data_dir);
    if pub_path.exists() {
        let _ = std::process::Command::new("icacls")
            .args([
                pub_path.to_string_lossy().as_ref(),
                "/deny",
                "*S-1-1-0:(DE)",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
}

#[cfg(not(target_os = "windows"))]
pub fn apply_app_data_protection(_data_dir: &Path) {}

#[cfg(target_os = "windows")]
pub fn apply_vault_fs_protection(vault_dir: &Path, protect_exe: bool) {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Storage::FileSystem::{
        SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
    };
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    if !vault_dir.as_os_str().is_empty() {
        if let Some(data_dir) = vault_dir.parent() {
            if data_dir.exists() {
                apply_app_data_protection(data_dir);
            }
        }
    }

    if vault_dir.exists() {
        let wide: Vec<u16> = vault_dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
        }
        let _ = std::process::Command::new("icacls")
            .args([
                vault_dir.to_string_lossy().as_ref(),
                "/deny",
                "*S-1-1-0:(DE)",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }

    if protect_exe && !cfg!(test) {
        if let Ok(exe) = std::env::current_exe() {
            let exe_str = exe.to_string_lossy().to_string();
            if !exe_str.contains("\\target\\debug\\build\\") {
                let _ = std::process::Command::new("icacls")
                    .args([&exe_str, "/deny", "*S-1-1-0:(DE)"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn apply_vault_fs_protection(_vault_dir: &Path, _protect_exe: bool) {}

#[cfg(target_os = "windows")]
pub fn remove_vault_fs_protection(vault_dir: &Path, unprotect_exe: bool) {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_NORMAL};
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    if !vault_dir.as_os_str().is_empty() && vault_dir.exists() {
        let _ = std::process::Command::new("icacls")
            .args([
                vault_dir.to_string_lossy().as_ref(),
                "/remove:d",
                "*S-1-1-0",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let wide: Vec<u16> = vault_dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_NORMAL);
        }
    }

    if !vault_dir.as_os_str().is_empty() {
        if let Some(data_dir) = vault_dir.parent() {
            if !data_dir.as_os_str().is_empty() && data_dir.exists() {
                let pub_path = VaultManager::public_store_path(data_dir);
                if pub_path.exists() {
                    let _ = std::process::Command::new("icacls")
                        .args([
                            pub_path.to_string_lossy().as_ref(),
                            "/remove:d",
                            "*S-1-1-0",
                        ])
                        .creation_flags(CREATE_NO_WINDOW)
                        .output();
                }
                let _ = std::process::Command::new("icacls")
                    .args([
                        data_dir.to_string_lossy().as_ref(),
                        "/remove:d",
                        "*S-1-1-0",
                    ])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
            }
        }
    }

    if unprotect_exe && !cfg!(test) {
        if let Ok(exe) = std::env::current_exe() {
            let exe_str = exe.to_string_lossy().to_string();
            if !exe_str.contains("\\target\\debug\\build\\") {
                let _ = std::process::Command::new("icacls")
                    .args([&exe_str, "/remove:d", "*S-1-1-0"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn remove_vault_fs_protection(_vault_dir: &Path, _unprotect_exe: bool) {}

pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            _ => c,
        })
        .collect::<String>()
        .trim_matches(|c| c == '.' || c == ' ')
        .to_string();

    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return "arquivo".to_string();
    }

    let upper = cleaned.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or("");
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if reserved.contains(&stem) {
        return format!("_{cleaned}");
    }
    cleaned
}

pub fn classify_mime(mime: &str, name: &str) -> String {
    let lower_mime = mime.to_lowercase();
    let lower_name = name.to_lowercase();
    if lower_mime.starts_with("image/") {
        "image".to_string()
    } else if lower_mime.starts_with("video/") {
        "video".to_string()
    } else if lower_mime.starts_with("audio/") {
        "audio".to_string()
    } else if lower_mime.contains("pdf")
        || lower_mime.starts_with("text/")
        || lower_name.ends_with(".md")
        || lower_name.ends_with(".txt")
        || lower_name.ends_with(".docx")
    {
        "document".to_string()
    } else {
        "other".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_full_lifecycle_notes_folders_blobs_and_destroy() {
        let dir = std::env::temp_dir().join(format!("lockpad_vault_test_{}", Uuid::new_v4()));
        let vm = VaultManager::new(dir.clone()).unwrap();

        assert!(!vm.status().unwrap().exists);
        vm.setup_vault("frase-ultra-secreta").unwrap();
        assert!(vm.status().unwrap().exists);
        assert!(vm.status().unwrap().unlocked);

        // Lock wipes RAM keys
        vm.lock();
        assert!(!vm.status().unwrap().unlocked);
        assert!(vm.get_manifest().is_err());

        // Progressive 15s backoff after 3 failed attempts; Recovery Key unlocks even during cooldown
        assert_eq!(vm.try_unlock("errada1").unwrap_err(), "WRONG_PASS");
        assert_eq!(vm.try_unlock("errada2").unwrap_err(), "WRONG_PASS");
        assert_eq!(vm.try_unlock("errada3").unwrap_err(), "LOCKOUT:15");
        assert!(vm.try_unlock("frase-ultra-secreta").unwrap_err().starts_with("LOCKOUT:"));
        assert!(!vm.status().unwrap().unlocked);

        // Stealth check works cleanly without unlocking on wrong phrase
        assert!(!vm.stealth_check_and_unlock("nota comum do dia").unwrap());
        {
            // Clear temporary lockout meta for the stealth & lifecycle test below
            let guard = vm.inner.lock().unwrap();
            let mut meta = VaultManager::load_meta(&guard.data_dir).unwrap().unwrap();
            meta.failed_attempts = 0;
            meta.lockout_until = 0;
            VaultManager::save_meta(&guard.data_dir, &meta).unwrap();
        }
        assert!(vm.stealth_check_and_unlock("frase-ultra-secreta").unwrap());
        assert!(vm.status().unwrap().unlocked);

        // Background GIF/image stored out-of-line in vault: ref instead of inline base64
        let m_bg = vm.get_manifest().unwrap();
        let bg_note_id = m_bg.notes[0].id.clone();
        let bg_ref = vm
            .set_note_background_bytes(
                &bg_note_id,
                true,
                "anim.gif".to_string(),
                "image/gif".to_string(),
                b"GIF89a-test-bytes".to_vec(),
            )
            .unwrap();
        assert!(bg_ref.starts_with("vault:"));
        assert_eq!(
            vm.get_manifest().unwrap().notes[0].background_image.as_deref(),
            Some(bg_ref.as_str())
        );

        // Create folder & import multi-chunk bytes (> 256 KiB)
        let m = vm.create_folder(None, "Documentos".to_string()).unwrap();
        let fid = m.folders[0].id.clone();

        let big_payload: Vec<u8> = (0..(CHUNK_SIZE * 2 + 1234)).map(|i| (i % 251) as u8).collect();
        let m2 = vm
            .import_bytes(
                "video_fake.mp4".to_string(),
                "video/mp4".to_string(),
                big_payload.clone(),
                Some(fid),
            )
            .unwrap();
        let file_id = m2.files[0].id.clone();

        // Range read across chunk boundary
        let start = (CHUNK_SIZE - 50) as u64;
        let end = (CHUNK_SIZE + 500) as u64;
        let (_mime, total, slice) = vm.read_blob_range(&file_id, start, end).unwrap();
        assert_eq!(total as usize, big_payload.len());
        assert_eq!(slice.as_slice(), &big_payload[(start as usize)..=(end as usize)]);

        // Collision-safe export must auto-rename ("video_fake (1).mp4") instead of overwriting
        let export_dir = std::env::temp_dir().join(format!("lockpad_exp_col_{}", Uuid::new_v4()));
        fs::create_dir_all(&export_dir).unwrap();
        let exported_first = vm
            .export_file_to_dir(&file_id, &export_dir.to_string_lossy())
            .unwrap();
        let exported_second = vm
            .export_file_to_dir(&file_id, &export_dir.to_string_lossy())
            .unwrap();
        assert_ne!(exported_first, exported_second);
        assert!(exported_first.ends_with("video_fake.mp4"));
        assert!(exported_second.ends_with("video_fake (1).mp4"));
        assert_eq!(fs::read(&exported_first).unwrap(), big_payload);
        assert_eq!(fs::read(&exported_second).unwrap(), big_payload);
        let _ = fs::remove_dir_all(&export_dir);

        // Attach & remove encrypted files on a vault sticky note
        let mut m3 = vm.get_manifest().unwrap();
        let note_id = m3.notes[0].id.clone();
        let tmp_media = std::env::temp_dir().join(format!("lockpad_att_{}.mp3", Uuid::new_v4()));
        fs::write(&tmp_media, b"fake-mp3-payload-12345").unwrap();
        m3 = vm
            .attach_vault_note_files(&note_id, vec![tmp_media.to_string_lossy().to_string()])
            .unwrap();
        assert_eq!(m3.notes[0].attachments.len(), 1);
        assert_eq!(m3.note_blobs.len(), 2);
        let att_id = m3.notes[0].attachments[0].id.clone();
        let (_amime, atot, adata) = vm.read_blob_range(&att_id, 0, 21).unwrap();
        assert_eq!(atot, 22);
        assert_eq!(adata.as_slice(), b"fake-mp3-payload-12345");
        let mut m4 = vm.remove_vault_note_attachment(&note_id, &att_id).unwrap();
        assert!(m4.notes[0].attachments.is_empty());
        assert_eq!(m4.note_blobs.len(), 1);
        m4.notes[0].background_image = None;
        let m5 = vm.save_notes(m4.notes.clone()).unwrap();
        assert!(m5.note_blobs.is_empty());
        let _ = fs::remove_file(&tmp_media);

        // Destroy requires right passphrase & confirmation
        assert!(vm.verify_and_destroy_vault("errada", true, false).is_err());
        assert!(vm
            .verify_and_destroy_vault("frase-ultra-secreta", false, false)
            .is_err());
        vm.verify_and_destroy_vault("frase-ultra-secreta", true, true)
            .unwrap();
        assert!(!vm.status().unwrap().exists);

        // Destroying with short passphrase (< 8 chars) refuses setup cleanly
        assert!(vm.setup_vault("1234").is_err());

        // Test onboarding recovery key safeguard flow + localized welcome notes + AppData protection
        let rec_key = VaultManager::generate_recovery_key();
        let (_, pt_body) = default_public_welcome("pt");
        assert!(pt_body.contains("senha ou frase mestre"));
        let (_, es_body) = default_public_welcome("es");
        assert!(es_body.contains("contraseña o frase maestra"));
        let mut store = vm.complete_onboarding(&rec_key, "en").unwrap();
        assert!(store.preferences.onboarding_completed);
        assert!(store.preferences.recovery_pubkey.is_some());
        assert_eq!(store.notes[0].title, "Welcome to LockPad");
        assert!(store.notes[0].content.contains("master password or passphrase"));

        // Saving public notes in-place continues working while Windows NTFS (DE) blocks external delete
        store.notes[0].title = "Updated".to_string();
        VaultManager::save_public_store(&dir, &store).unwrap();

        vm.setup_vault("senha-esquecida").unwrap();
        assert_eq!(vm.get_manifest().unwrap().notes[0].title, "Secure Vault Activated");
        #[cfg(target_os = "windows")]
        {
            assert!(fs::remove_file(VaultManager::public_store_path(&dir)).is_err());
            assert!(fs::remove_dir_all(&dir).is_err());
        }
        vm.lock();
        // Escalate past 60s (7 wrong tries -> LOCKOUT:75) and verify Recovery Key still unlocks immediately
        for expected in [
            "WRONG_PASS",
            "WRONG_PASS",
            "LOCKOUT:15",
            "LOCKOUT:30",
            "LOCKOUT:45",
            "LOCKOUT:60",
            "LOCKOUT:75",
        ] {
            let err = {
                if expected.starts_with("LOCKOUT:") && expected != "LOCKOUT:15" {
                    let g = vm.inner.lock().unwrap();
                    let mut m = VaultManager::load_meta(&g.data_dir).unwrap().unwrap();
                    m.lockout_until = 0;
                    VaultManager::save_meta(&g.data_dir, &m).unwrap();
                }
                vm.try_unlock("senha-errada-loop").unwrap_err()
            };
            assert_eq!(err, expected);
        }
        assert!(vm.status().unwrap().lockout_remaining_secs > 60);
        // Unlock & destroy using ONLY the 24-char recovery key EVEN WHILE locked out > 60s
        assert!(vm.try_unlock(&rec_key).unwrap());
        vm.lock();
        vm.verify_and_destroy_vault(&rec_key, true, true).unwrap();
        assert!(!vm.status().unwrap().exists);

        fs::remove_dir_all(&dir).unwrap();
    }
}
