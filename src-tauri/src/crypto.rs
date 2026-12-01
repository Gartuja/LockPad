use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use rand::RngCore;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

const AAD_RECOVERY_DEK: &[u8] = b"lockpad-v1-recovery-dek";
const RECOVERY_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub const ARGON2_DEFAULT_M_KIB: u32 = 131_072; // 128 MiB
pub const ARGON2_DEFAULT_T_COST: u32 = 4;      // 4 iterations
pub const ARGON2_DEFAULT_P_COST: u32 = 4;      // 4 lanes
pub const ARGON2_LEGACY_M_KIB: u32 = 65_536;   // 64 MiB (legacy vaults & recovery KDF)
pub const ARGON2_LEGACY_T_COST: u32 = 3;
pub const ARGON2_LEGACY_P_COST: u32 = 4;

pub const CHUNK_SIZE: usize = 256 * 1024; // 256 KiB plaintext per chunk
pub const POLY1305_TAG_LEN: usize = 16;

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

/// Derives a 256-bit Key Encryption Key (KEK) from a passphrase and 32-byte salt
/// using configurable Argon2id parameters (enforcing minimum safe work factor).
pub fn derive_kek_with_params(
    passphrase: &str,
    salt: &[u8; 32],
    m_kib: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<Zeroizing<[u8; 32]>, String> {
    let safe_m = m_kib.max(ARGON2_LEGACY_M_KIB);
    let safe_t = t_cost.max(ARGON2_LEGACY_T_COST);
    let safe_p = p_cost.max(1);
    let params = Params::new(safe_m, safe_t, safe_p, Some(32))
        .map_err(|e| format!("Argon2 params error: {e}"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, &mut *key)
        .map_err(|e| format!("Key derivation failed: {e}"))?;
    Ok(key)
}

/// Derives a 256-bit KEK using legacy/recovery Argon2id defaults (64 MiB, 3 iterations, 4 lanes).
pub fn derive_kek(passphrase: &str, salt: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>, String> {
    derive_kek_with_params(
        passphrase,
        salt,
        ARGON2_LEGACY_M_KIB,
        ARGON2_LEGACY_T_COST,
        ARGON2_LEGACY_P_COST,
    )
}

pub fn encrypt_aead(
    key: &[u8; 32],
    nonce: &[u8; 24],
    plaintext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, String> {
    let cipher = XChaCha20Poly1305::new(key.into());
    cipher
        .encrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| "Encryption failure".to_string())
}

pub fn decrypt_aead(
    key: &[u8; 32],
    nonce: &[u8; 24],
    ciphertext: &[u8],
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>, String> {
    let cipher = XChaCha20Poly1305::new(key.into());
    let pt = cipher
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| "Authentication or decryption failed".to_string())?;
    Ok(Zeroizing::new(pt))
}

/// Builds a unique 24-byte nonce from a 16-byte per-file prefix and 8-byte chunk index.
pub fn chunk_nonce(prefix: &[u8; 16], chunk_idx: u64) -> [u8; 24] {
    let mut nonce = [0u8; 24];
    nonce[..16].copy_from_slice(prefix);
    nonce[16..].copy_from_slice(&chunk_idx.to_le_bytes());
    nonce
}

/// Binds each chunk to its blob ID and index so chunks cannot be reordered or swapped.
pub fn chunk_aad(blob_id: &str, chunk_idx: u64) -> Vec<u8> {
    let mut aad = Vec::with_capacity(blob_id.len() + 16);
    aad.extend_from_slice(b"lockpad-blob-v1:");
    aad.extend_from_slice(blob_id.as_bytes());
    aad.push(b':');
    aad.extend_from_slice(&chunk_idx.to_le_bytes());
    aad
}

/// Restricts a newly created directory to owner-only access on Unix systems.
pub fn ensure_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("Failed to create dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Opens a brand-new private file with 0o600 permissions on Unix (no umask exposure or symlink overwrite).
pub fn create_new_private_file(path: &Path) -> Result<fs::File, String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .map_err(|e| format!("Failed to create private file: {e}"))
}

/// Atomic file write: creates an exclusive sibling temp file (0o600 on Unix), flushes, and renames.
pub fn atomic_write(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let tmp_name = format!(
        "{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("lockpad"),
        uuid::Uuid::new_v4()
    );
    let tmp_path = path.with_file_name(tmp_name);
    {
        let mut f = create_new_private_file(&tmp_path)?;
        if let Err(e) = f.write_all(data).and_then(|_| f.sync_all()) {
            drop(f);
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Failed to write/sync temp file: {e}"));
        }
    }
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("Failed to replace target file: {e}")
    })?;
    Ok(())
}

/// Generates a random 24-character recovery key formatted in 6 groups of 4.
pub fn generate_recovery_key_24() -> Zeroizing<String> {
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(29);
    for i in 0..24 {
        if i > 0 && i % 4 == 0 {
            out.push('-');
        }
        let idx = (rng.next_u32() as usize) % RECOVERY_ALPHABET.len();
        out.push(RECOVERY_ALPHABET[idx] as char);
    }
    Zeroizing::new(out)
}

pub fn normalize_recovery_key(key: &str) -> Zeroizing<String> {
    let norm: String = key
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(|c| c.to_uppercase())
        .collect();
    Zeroizing::new(norm)
}

fn derive_recovery_secret(recovery_key: &str, salt: &[u8; 32]) -> Result<StaticSecret, String> {
    let norm = normalize_recovery_key(recovery_key);
    if norm.len() < 16 {
        return Err("Chave de recuperação inválida.".to_string());
    }
    let bytes = derive_kek(&norm, salt)?;
    Ok(StaticSecret::from(*bytes))
}

pub fn recovery_pubkey_from_key(
    recovery_key: &str,
    salt: &[u8; 32],
) -> Result<[u8; 32], String> {
    let secret = derive_recovery_secret(recovery_key, salt)?;
    let pubkey = PublicKey::from(&secret);
    Ok(pubkey.to_bytes())
}

pub type WrappedRecoveryDek = ([u8; 32], [u8; 24], Vec<u8>);

pub fn wrap_dek_with_recovery_pubkey(
    dek: &[u8; 32],
    pubkey_bytes: &[u8; 32],
) -> Result<WrappedRecoveryDek, String> {
    let eph_priv = StaticSecret::from(random_bytes::<32>());
    let eph_pub = PublicKey::from(&eph_priv);
    let recipient_pub = PublicKey::from(*pubkey_bytes);
    let shared = eph_priv.diffie_hellman(&recipient_pub);
    let nonce = random_bytes::<24>();
    let wrapped = encrypt_aead(shared.as_bytes(), &nonce, dek, AAD_RECOVERY_DEK)?;
    Ok((eph_pub.to_bytes(), nonce, wrapped))
}

pub fn unwrap_dek_with_recovery_key(
    recovery_key: &str,
    salt: &[u8; 32],
    ephemeral_pub: &[u8; 32],
    nonce: &[u8; 24],
    wrapped_dek: &[u8],
) -> Result<Zeroizing<[u8; 32]>, String> {
    let secret = derive_recovery_secret(recovery_key, salt)?;
    let eph_pub = PublicKey::from(*ephemeral_pub);
    let shared = secret.diffie_hellman(&eph_pub);
    let pt = decrypt_aead(shared.as_bytes(), nonce, wrapped_dek, AAD_RECOVERY_DEK)?;
    let arr: [u8; 32] = pt
        .as_slice()
        .try_into()
        .map_err(|_| "Invalid DEK length".to_string())?;
    Ok(Zeroizing::new(arr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_key_24_wraps_and_unwraps_dek() {
        let key = generate_recovery_key_24();
        assert_eq!(normalize_recovery_key(&key).len(), 24);
        let salt = random_bytes::<32>();
        let pubkey = recovery_pubkey_from_key(&key, &salt).unwrap();

        let dek = Zeroizing::new(random_bytes::<32>());
        let (eph_pub, nonce, wrapped) = wrap_dek_with_recovery_pubkey(&dek, &pubkey).unwrap();

        // Works with or without dashes and lowercase
        let no_dashes = normalize_recovery_key(&key).to_lowercase();
        let recovered =
            unwrap_dek_with_recovery_key(&no_dashes, &salt, &eph_pub, &nonce, &wrapped).unwrap();
        assert_eq!(recovered.as_ref(), dek.as_ref());

        // Wrong recovery key fails
        let wrong = generate_recovery_key_24();
        assert!(
            unwrap_dek_with_recovery_key(&wrong, &salt, &eph_pub, &nonce, &wrapped).is_err()
        );
    }

    #[test]
    fn aead_roundtrip_and_tamper_detection() {
        let salt = random_bytes::<32>();
        let kek = derive_kek("minha-frase-secreta-forte", &salt).unwrap();
        let nonce = random_bytes::<24>();
        let aad = b"lockpad-test-aad";
        let secret = b"Dados altamente secretos no cofre";

        let ct = encrypt_aead(&kek, &nonce, secret, aad).unwrap();
        assert_ne!(ct.as_slice(), secret);

        let pt = decrypt_aead(&kek, &nonce, &ct, aad).unwrap();
        assert_eq!(pt.as_slice(), secret);

        // Wrong passphrase fails
        let wrong_kek = derive_kek("outra-frase", &salt).unwrap();
        assert!(decrypt_aead(&wrong_kek, &nonce, &ct, aad).is_err());

        // Wrong AAD fails
        assert!(decrypt_aead(&kek, &nonce, &ct, b"wrong-aad").is_err());

        // Tampered ciphertext fails
        let mut tampered = ct.clone();
        tampered[0] ^= 0xFF;
        assert!(decrypt_aead(&kek, &nonce, &tampered, aad).is_err());
    }

    #[test]
    fn chunk_nonce_and_aad_are_unique_per_index() {
        let prefix = random_bytes::<16>();
        let n0 = chunk_nonce(&prefix, 0);
        let n1 = chunk_nonce(&prefix, 1);
        assert_ne!(n0, n1);
        assert_ne!(chunk_aad("blob-1", 0), chunk_aad("blob-1", 1));
        assert_ne!(chunk_aad("blob-1", 0), chunk_aad("blob-2", 0));
    }

    #[test]
    fn argon2_custom_params_derive_distinct_keys() {
        let salt = random_bytes::<32>();
        let k_legacy = derive_kek("minha-senha-longa-123", &salt).unwrap();
        let k_strong = derive_kek_with_params(
            "minha-senha-longa-123",
            &salt,
            ARGON2_DEFAULT_M_KIB,
            ARGON2_DEFAULT_T_COST,
            ARGON2_DEFAULT_P_COST,
        )
        .unwrap();
        assert_ne!(k_legacy.as_slice(), k_strong.as_slice());
    }
}
