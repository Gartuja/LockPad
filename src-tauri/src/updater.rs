use crate::crypto::{create_new_private_file, ensure_private_dir};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use subtle::ConstantTimeEq;

const GITHUB_REPO: &str = "Gartuja/LockPad";
const MAX_UPDATE_DOWNLOAD_BYTES: u64 = 200 * 1024 * 1024;
const MAX_CHECKSUM_FILE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_url: String,
    pub download_url: Option<String>,
    pub asset_name: Option<String>,
    pub notes: String,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    body: Option<String>,
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubTag {
    name: String,
}

fn parse_semver(v: &str) -> (u64, u64, u64) {
    let trimmed = v.trim().trim_start_matches(['v', 'V']);
    let mut parts = trimmed.split('.').map(|p| {
        p.chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u64>()
            .unwrap_or(0)
    });
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn is_newer(latest: &str, current: &str) -> bool {
    parse_semver(latest) > parse_semver(current)
}

fn is_allowed_github_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
    {
        return false;
    }
    let Some(host) = parsed.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    let path_lower = parsed.path().to_ascii_lowercase();
    if host == "github.com" {
        return path_lower.starts_with("/gartuja/lockpad/releases");
    }
    if host == "api.github.com" {
        return path_lower.starts_with("/repos/gartuja/lockpad/");
    }
    matches!(
        host.as_str(),
        "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "github-releases.githubusercontent.com"
    )
}

fn is_nsis_installed_windows() -> bool {
    #[cfg(target_os = "windows")]
    {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                return dir.join("uninstall.exe").exists();
            }
        }
    }
    false
}

fn pick_platform_asset(assets: &[GithubAsset]) -> Option<&GithubAsset> {
    #[cfg(target_os = "windows")]
    {
        let installed_via_nsis = is_nsis_installed_windows();
        if installed_via_nsis {
            if let Some(setup) = assets.iter().find(|a| {
                let n = a.name.to_lowercase();
                n.ends_with(".exe")
                    && n.contains("setup")
                    && is_allowed_github_url(&a.browser_download_url)
            }) {
                return Some(setup);
            }
        }
        assets
            .iter()
            .find(|a| {
                let n = a.name.to_lowercase();
                n.ends_with(".zip")
                    && (n.contains("win") || n.contains("x64"))
                    && is_allowed_github_url(&a.browser_download_url)
            })
            .or_else(|| {
                assets.iter().find(|a| {
                    let n = a.name.to_lowercase();
                    n.ends_with(".exe")
                        && !n.contains("setup")
                        && is_allowed_github_url(&a.browser_download_url)
                })
            })
            .or_else(|| {
                assets.iter().find(|a| {
                    let n = a.name.to_lowercase();
                    (n.ends_with(".zip") || n.ends_with(".exe"))
                        && is_allowed_github_url(&a.browser_download_url)
                })
            })
    }

    #[cfg(target_os = "linux")]
    {
        assets
            .iter()
            .find(|a| {
                let n = a.name.to_lowercase();
                n.ends_with(".appimage") && is_allowed_github_url(&a.browser_download_url)
            })
            .or_else(|| {
                assets.iter().find(|a| {
                    let n = a.name.to_lowercase();
                    n.ends_with(".zip")
                        && n.contains("linux")
                        && is_allowed_github_url(&a.browser_download_url)
                })
            })
            .or_else(|| {
                assets.iter().find(|a| {
                    let n = a.name.to_lowercase();
                    n.ends_with(".deb") && is_allowed_github_url(&a.browser_download_url)
                })
            })
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        assets
            .iter()
            .find(|a| is_allowed_github_url(&a.browser_download_url))
    }
}

pub fn check_github_update(current_version: &str) -> Result<UpdateCheckResult, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(format!("LockPad/{current_version}"))
        .timeout(std::time::Duration::from_secs(12))
        .build()
        .map_err(|e| format!("Erro ao inicializar cliente HTTP: {e}"))?;

    let release_api = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    let resp = client
        .get(&release_api)
        .send()
        .map_err(|e| format!("Falha ao consultar GitHub: {e}"))?;

    if resp.status().is_success() {
        let rel: GithubRelease = resp
            .json()
            .map_err(|e| format!("Resposta inválida do GitHub: {e}"))?;
        let latest = rel.tag_name.trim_start_matches(['v', 'V']).to_string();
        let chosen_asset = pick_platform_asset(&rel.assets);

        let safe_release_url = if is_allowed_github_url(&rel.html_url) {
            rel.html_url
        } else {
            format!("https://github.com/{GITHUB_REPO}/releases")
        };

        return Ok(UpdateCheckResult {
            current_version: current_version.to_string(),
            latest_version: latest.clone(),
            update_available: is_newer(&latest, current_version),
            release_url: safe_release_url,
            download_url: chosen_asset.map(|a| a.browser_download_url.clone()),
            asset_name: chosen_asset.map(|a| a.name.clone()),
            notes: rel.body.unwrap_or_default(),
        });
    }

    let tags_api = format!("https://api.github.com/repos/{GITHUB_REPO}/tags");
    let tags_resp = client
        .get(&tags_api)
        .send()
        .map_err(|e| format!("Falha ao consultar tags do GitHub: {e}"))?;

    if tags_resp.status().is_success() {
        let tags: Vec<GithubTag> = tags_resp
            .json()
            .map_err(|e| format!("Resposta inválida de tags: {e}"))?;
        if let Some(first) = tags.first() {
            let latest = first.name.trim_start_matches(['v', 'V']).to_string();
            return Ok(UpdateCheckResult {
                current_version: current_version.to_string(),
                latest_version: latest.clone(),
                update_available: is_newer(&latest, current_version),
                release_url: format!("https://github.com/{GITHUB_REPO}/releases"),
                download_url: None,
                asset_name: None,
                notes: String::new(),
            });
        }
    }

    Ok(UpdateCheckResult {
        current_version: current_version.to_string(),
        latest_version: current_version.to_string(),
        update_available: false,
        release_url: format!("https://github.com/{GITHUB_REPO}/releases"),
        download_url: None,
        asset_name: None,
        notes: "Nenhuma release publicada no GitHub ainda.".to_string(),
    })
}

fn parse_sha256_hex(raw: &str) -> Option<[u8; 32]> {
    let hex_str = raw.trim().strip_prefix("sha256:").unwrap_or(raw.trim());
    if hex_str.len() != 64 || !hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex_str[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn find_sha256_in_checksums_text(text: &str, asset_name: &str) -> Option<[u8; 32]> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash_tok) = parts.next() else {
            continue;
        };
        let Some(file_tok) = parts.next() else {
            continue;
        };
        let clean_name = file_tok.trim_start_matches('*');
        if clean_name == asset_name
            || clean_name.rsplit(['/', '\\']).next() == Some(asset_name)
        {
            if let Some(parsed) = parse_sha256_hex(hash_tok) {
                return Some(parsed);
            }
        }
    }
    None
}

fn read_response_capped(
    client: &reqwest::blocking::Client,
    url: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, String> {
    if !is_allowed_github_url(url) {
        return Err("URL bloqueada por não pertencer ao repositório oficial.".to_string());
    }
    let resp = client
        .get(url)
        .send()
        .map_err(|e| format!("Erro ao baixar atualização: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Download falhou com status {}", resp.status()));
    }
    let final_url = resp.url().as_str().to_string();
    if !is_allowed_github_url(&final_url) {
        return Err(format!(
            "Redirecionamento para domínio não confiável bloqueado: {final_url}"
        ));
    }
    if let Some(len) = resp.content_length() {
        if len > max_bytes {
            return Err("Arquivo excede o tamanho máximo permitido de atualização.".to_string());
        }
    }
    let mut payload = Vec::new();
    resp.take(max_bytes + 1)
        .read_to_end(&mut payload)
        .map_err(|e| format!("Falha ao ler bytes da atualização: {e}"))?;
    if payload.len() as u64 > max_bytes {
        return Err("Arquivo excede o tamanho máximo permitido de atualização.".to_string());
    }
    Ok(payload)
}

fn copy_zip_entry_capped<R: Read>(entry: R, dest: &Path) -> Result<(), String> {
    let mut out = create_new_private_file(dest)?;
    let written = std::io::copy(&mut entry.take(MAX_UPDATE_DOWNLOAD_BYTES + 1), &mut out)
        .map_err(|e| format!("Erro ao extrair arquivo de atualização: {e}"))?;
    if written > MAX_UPDATE_DOWNLOAD_BYTES {
        drop(out);
        let _ = fs::remove_file(dest);
        return Err("Arquivo extraído excede o limite de tamanho (possível Zip Bomb).".to_string());
    }
    out.sync_all()
        .map_err(|e| format!("Erro ao sincronizar arquivo extraído: {e}"))
}

#[cfg(target_os = "windows")]
fn validate_safe_win_path(p: &Path) -> Result<String, String> {
    let s = p.to_string_lossy().to_string();
    if s.is_empty()
        || s.chars()
            .any(|c| matches!(c, '"' | '%' | '!' | '^' | '&' | '|' | '<' | '>' | '\r' | '\n'))
    {
        return Err("Caminho local contém caracteres inseguros para o atualizador.".to_string());
    }
    Ok(s)
}

fn resolve_official_asset_and_sha256(
    client: &reqwest::blocking::Client,
    download_url: &str,
) -> Result<(String, [u8; 32]), String> {
    let release_api = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    let rel: GithubRelease = client
        .get(&release_api)
        .send()
        .map_err(|e| format!("Falha ao consultar release oficial: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Release oficial indisponível: {e}"))?
        .json()
        .map_err(|e| format!("Resposta inválida do GitHub: {e}"))?;

    let asset = rel
        .assets
        .iter()
        .find(|a| a.browser_download_url == download_url)
        .ok_or_else(|| {
            "URL de atualização não corresponde a nenhum pacote oficial da release atual."
                .to_string()
        })?;

    if let Some(ref dig) = asset.digest {
        if let Some(parsed) = parse_sha256_hex(dig) {
            return Ok((asset.name.clone(), parsed));
        }
    }

    for sum_asset in &rel.assets {
        let lower = sum_asset.name.to_ascii_lowercase();
        if (lower.contains("sha256") || lower.ends_with(".sha256"))
            && is_allowed_github_url(&sum_asset.browser_download_url)
        {
            if let Ok(raw) =
                read_response_capped(client, &sum_asset.browser_download_url, MAX_CHECKSUM_FILE_BYTES)
            {
                let text = String::from_utf8_lossy(&raw);
                if let Some(parsed) = find_sha256_in_checksums_text(&text, &asset.name) {
                    return Ok((asset.name.clone(), parsed));
                }
            }
        }
    }

    Err("A release não possui checksum SHA-256 verificável; atualização bloqueada por segurança.".to_string())
}

pub fn download_and_install_update(
    current_version: &str,
    download_url: &str,
) -> Result<String, String> {
    if !is_allowed_github_url(download_url) {
        return Err("URL de atualização bloqueada por não pertencer ao repositório oficial.".to_string());
    }

    let current_exe =
        std::env::current_exe().map_err(|e| format!("Erro ao localizar executável atual: {e}"))?;

    let client = reqwest::blocking::Client::builder()
        .user_agent(format!("LockPad/{current_version}"))
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| format!("Erro ao inicializar download: {e}"))?;

    let (official_name, expected_sha256) =
        resolve_official_asset_and_sha256(&client, download_url)?;

    let payload = read_response_capped(&client, download_url, MAX_UPDATE_DOWNLOAD_BYTES)?;
    if payload.len() < 1024 {
        return Err("Arquivo de atualização corrompido ou vazio.".to_string());
    }

    let actual_sha256: [u8; 32] = Sha256::digest(&payload).into();
    if actual_sha256.ct_eq(&expected_sha256).unwrap_u8() != 1 {
        return Err(
            "Falha na verificação SHA-256 da atualização! O arquivo pode ter sido adulterado."
                .to_string(),
        );
    }

    let update_dir = std::env::temp_dir().join(format!("lockpad_update_{}", uuid::Uuid::new_v4()));
    ensure_private_dir(&update_dir)?;

    #[cfg(target_os = "windows")]
    {
        crate::vault::remove_vault_fs_protection(std::path::Path::new(""), true);
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let lower_name = official_name.to_lowercase();
        let is_setup_exe = lower_name.ends_with(".exe") && lower_name.contains("setup");

        if is_setup_exe {
            let setup_path: PathBuf = update_dir.join("LockPad_setup_new.exe");
            fs::write(&setup_path, &payload).map_err(|e| format!("Erro ao gravar instalador: {e}"))?;

            let pid_str = std::process::id().to_string();
            let setup_str = validate_safe_win_path(&setup_path)?;
            let target_str = validate_safe_win_path(&current_exe)?;
            let dir_str = validate_safe_win_path(&update_dir)?;
            let bat_path = update_dir.join("apply_setup.cmd");
            let bat_str = validate_safe_win_path(&bat_path)?;

            // Static batch script using positional args only (%~1..%~4)
            let script = "@echo off\r\n\
                 chcp 65001 >NUL\r\n\
                 :waitloop\r\n\
                 tasklist /FI \"PID eq %~1\" 2>NUL | find /I \"%~1\" >NUL\r\n\
                 if not errorlevel 1 (\r\n\
                   timeout /t 1 /nobreak >NUL\r\n\
                   goto waitloop\r\n\
                 )\r\n\
                 icacls \"%~2\" /remove:d *S-1-1-0 >NUL 2>&1\r\n\
                 call \"%~3\" /S\r\n\
                 start \"\" \"%~2\"\r\n\
                 rmdir /S /Q \"%~4\" 2>NUL\r\n";
            fs::write(&bat_path, script.as_bytes())
                .map_err(|e| format!("Erro ao criar script de atualização: {e}"))?;

            std::process::Command::new("cmd.exe")
                .args(["/C", &bat_str, &pid_str, &target_str, &setup_str, &dir_str])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("Falha ao iniciar instalador de atualização: {e}"))?;
        } else {
            let staged_exe: PathBuf = update_dir.join("LockPad_new.exe");
            let staged_dll: PathBuf = update_dir.join("WebView2Loader_new.dll");
            let mut has_dll = false;

            if lower_name.ends_with(".zip") {
                let cursor = std::io::Cursor::new(&payload);
                let mut archive =
                    zip::ZipArchive::new(cursor).map_err(|e| format!("ZIP inválido: {e}"))?;
                let mut found = false;
                for i in 0..archive.len() {
                    let entry = archive
                        .by_index(i)
                        .map_err(|e| format!("Erro ao ler item do ZIP: {e}"))?;
                    let name = entry.name().to_lowercase();
                    if name.ends_with(".exe")
                        && !name.contains("setup")
                        && !name.contains('/')
                        && !name.contains('\\')
                    {
                        copy_zip_entry_capped(entry, &staged_exe)?;
                        found = true;
                    } else if name == "webview2loader.dll" {
                        copy_zip_entry_capped(entry, &staged_dll)?;
                        has_dll = true;
                    }
                }
                if !found {
                    return Err("Nenhum executável encontrado dentro do pacote ZIP.".to_string());
                }
            } else if lower_name.ends_with(".exe") {
                fs::write(&staged_exe, &payload).map_err(|e| format!("Erro ao gravar exe: {e}"))?;
            } else {
                return Err("Formato de pacote de atualização não suportado.".to_string());
            }

            let pid_str = std::process::id().to_string();
            let target_str = validate_safe_win_path(&current_exe)?;
            let target_dll = current_exe
                .parent()
                .map(|p| p.join("WebView2Loader.dll"))
                .unwrap_or_else(|| PathBuf::from("WebView2Loader.dll"));
            let target_dll_str = validate_safe_win_path(&target_dll)?;
            let staged_str = validate_safe_win_path(&staged_exe)?;
            let staged_dll_str = if has_dll {
                validate_safe_win_path(&staged_dll)?
            } else {
                String::new()
            };
            let dir_str = validate_safe_win_path(&update_dir)?;
            let bat_path = update_dir.join("apply_update.cmd");
            let bat_str = validate_safe_win_path(&bat_path)?;

            // Retry loop ensures WebView2 subprocesses release file lock before replacing; positional args only.
            let script = "@echo off\r\n\
                 chcp 65001 >NUL\r\n\
                 :waitloop\r\n\
                 tasklist /FI \"PID eq %~1\" 2>NUL | find /I \"%~1\" >NUL\r\n\
                 if not errorlevel 1 (\r\n\
                   timeout /t 1 /nobreak >NUL\r\n\
                   goto waitloop\r\n\
                 )\r\n\
                 icacls \"%~2\" /remove:d *S-1-1-0 >NUL 2>&1\r\n\
                 set tries=0\r\n\
                 :replaceloop\r\n\
                 set /a tries+=1\r\n\
                 del /F /Q \"%~2\" >NUL 2>&1\r\n\
                 move /Y \"%~3\" \"%~2\" >NUL 2>&1\r\n\
                 if errorlevel 1 (\r\n\
                   if %tries% LSS 15 (\r\n\
                     timeout /t 1 /nobreak >NUL\r\n\
                     goto replaceloop\r\n\
                   )\r\n\
                 )\r\n\
                 if not \"%~5\"==\"\" move /Y \"%~5\" \"%~6\" >NUL 2>&1\r\n\
                 start \"\" \"%~2\"\r\n\
                 rmdir /S /Q \"%~4\" 2>NUL\r\n";
            fs::write(&bat_path, script.as_bytes())
                .map_err(|e| format!("Erro ao criar script de atualização: {e}"))?;

            std::process::Command::new("cmd.exe")
                .args([
                    "/C",
                    &bat_str,
                    &pid_str,
                    &target_str,
                    &staged_str,
                    &dir_str,
                    &staged_dll_str,
                    &target_dll_str,
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("Falha ao iniciar processo de atualização: {e}"))?;
        }
    }

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;

        let lower_name = official_name.to_lowercase();
        let pid_str = std::process::id().to_string();

        if lower_name.ends_with(".deb") {
            let deb_path = update_dir.join("lockpad_new.deb");
            fs::write(&deb_path, &payload).map_err(|e| format!("Erro ao gravar .deb: {e}"))?;
            let sh_path = update_dir.join("apply_deb.sh");
            // Positional args prevent shell injection even with quotes/metacharacters in paths
            let script = "#!/bin/sh\n\
                 while kill -0 \"$1\" 2>/dev/null; do sleep 0.3; done\n\
                 pkexec dpkg -i -- \"$2\" && nohup lockpad >/dev/null 2>&1 &\n\
                 rm -rf -- \"$3\"\n";
            fs::write(&sh_path, script.as_bytes())
                .map_err(|e| format!("Erro ao criar script .deb: {e}"))?;
            fs::set_permissions(&sh_path, fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("Erro ao dar permissão ao script: {e}"))?;
            std::process::Command::new("sh")
                .arg(&sh_path)
                .arg(&pid_str)
                .arg(&deb_path)
                .arg(&update_dir)
                .spawn()
                .map_err(|e| format!("Falha ao iniciar atualização .deb: {e}"))?;
        } else {
            let target_bin = std::env::var_os("APPIMAGE")
                .map(PathBuf::from)
                .unwrap_or(current_exe);
            let staged_bin = update_dir.join("lockpad_new");

            if lower_name.ends_with(".zip") {
                let cursor = std::io::Cursor::new(&payload);
                let mut archive =
                    zip::ZipArchive::new(cursor).map_err(|e| format!("ZIP inválido: {e}"))?;
                let mut found = false;
                for i in 0..archive.len() {
                    let entry = archive
                        .by_index(i)
                        .map_err(|e| format!("Erro ao ler item do ZIP: {e}"))?;
                    let name = entry.name().to_lowercase();
                    if (name.ends_with("lockpad") || name.ends_with(".appimage"))
                        && !name.contains('/')
                    {
                        copy_zip_entry_capped(entry, &staged_bin)?;
                        found = true;
                        break;
                    }
                }
                if !found {
                    return Err("Nenhum binário Linux encontrado dentro do pacote ZIP.".to_string());
                }
            } else {
                fs::write(&staged_bin, &payload)
                    .map_err(|e| format!("Erro ao gravar binário: {e}"))?;
            }

            fs::set_permissions(&staged_bin, fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("Erro ao aplicar permissão executável: {e}"))?;

            let sh_path = update_dir.join("apply_update.sh");
            let script = "#!/bin/sh\n\
                 while kill -0 \"$1\" 2>/dev/null; do sleep 0.3; done\n\
                 rm -f -- \"$2\"\n\
                 mv -f -- \"$3\" \"$2\"\n\
                 chmod +x -- \"$2\"\n\
                 nohup \"$2\" >/dev/null 2>&1 &\n\
                 rm -rf -- \"$4\"\n";
            fs::write(&sh_path, script.as_bytes())
                .map_err(|e| format!("Erro ao criar script de atualização: {e}"))?;
            fs::set_permissions(&sh_path, fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("Erro ao dar permissão ao script: {e}"))?;

            std::process::Command::new("sh")
                .arg(&sh_path)
                .arg(&pid_str)
                .arg(&target_bin)
                .arg(&staged_bin)
                .arg(&update_dir)
                .spawn()
                .map_err(|e| format!("Falha ao iniciar processo de atualização: {e}"))?;
        }
    }

    Ok("Atualização baixada e verificada via SHA-256. Reiniciando LockPad...".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_and_url_allowlist_work() {
        assert!(is_newer("1.8.0", "1.7.0"));
        assert!(is_newer("v2.0.0", "1.9.9"));
        assert!(!is_newer("1.7.0", "1.7.0"));
        assert!(!is_newer("1.6.0", "1.7.0"));

        assert!(is_allowed_github_url(
            "https://github.com/Gartuja/LockPad/releases/download/v1.7.0/LockPad-v1.7.0-win64.zip"
        ));
        assert!(is_allowed_github_url(
            "https://objects.githubusercontent.com/github-production-release-asset-2e65be/abc"
        ));
        assert!(is_allowed_github_url(
            "https://release-assets.githubusercontent.com/github-production-release-asset/123"
        ));
        assert!(!is_allowed_github_url("https://evil.com/LockPad.exe"));
        assert!(!is_allowed_github_url("https://evil.com?.githubusercontent.com/a.exe"));
        assert!(!is_allowed_github_url("https://evil.com#@a.githubusercontent.com/a.exe"));
        assert!(!is_allowed_github_url("https://user@raw.githubusercontent.com/a/b"));
        assert!(!is_allowed_github_url("https://raw.githubusercontent.com/Evil/Repo/main/a.exe"));
        assert!(!is_allowed_github_url("http://github.com/Gartuja/LockPad/releases"));
        assert!(!is_allowed_github_url(
            "https://github.com/OtherUser/OtherRepo/releases/download/v1/a.exe"
        ));

        let sums = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  LockPad-v2.2.5-win64.zip\n";
        assert!(find_sha256_in_checksums_text(sums, "LockPad-v2.2.5-win64.zip").is_some());
        assert!(find_sha256_in_checksums_text(sums, "other.zip").is_none());
    }

    #[test]
    #[ignore]
    fn live_github_release_check_and_redirect() {
        let res = check_github_update("1.6.0").expect("check_github_update failed");
        println!("Live release check: {:?}", res);
        assert!(res.update_available);
        let url = res.download_url.expect("expected release download_url");
        let client = reqwest::blocking::Client::builder()
            .user_agent("LockPad/1.6.0")
            .build()
            .unwrap();
        let head = client.head(&url).send().expect("HEAD download failed");
        let final_url = head.url().as_str().to_string();
        println!("Redirect final URL: {}", final_url);
        assert!(head.status().is_success());
        assert!(is_allowed_github_url(&final_url));
    }
}
