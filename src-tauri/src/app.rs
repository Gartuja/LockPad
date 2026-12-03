use crate::models::{AppPreferences, PublicStore, StickyNote, VaultManifest, VaultStatus};
use crate::p2p::{signal_poll, signal_post, P2pManager, P2pSnapshot, SignalPollResult};
use crate::updater::{self, UpdateCheckResult};
use crate::vault::VaultManager;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use zeroize::Zeroizing;

const MAX_AUTHORIZED_PATHS: usize = 256;

struct AppRuntime {
    vault: Arc<VaultManager>,
    p2p: Arc<P2pManager>,
    auto_lock_seconds: AtomicU64,
    screen_protect_pref: AtomicBool,
    uninstall_gate_mode: bool,
    pinned_overlays: Mutex<HashSet<String>>,
    desktop_widgets: Mutex<HashSet<String>>,
    allowed_read_paths: Mutex<Vec<PathBuf>>,
    allowed_export_dirs: Mutex<Vec<PathBuf>>,
}

impl AppRuntime {
    fn register_read_paths(&self, paths: &[PathBuf]) {
        let Ok(mut allowed) = self.allowed_read_paths.lock() else {
            return;
        };
        for p in paths {
            if let Ok(canon) = std::fs::canonicalize(p) {
                if !allowed.iter().any(|existing| existing == &canon) {
                    if allowed.len() >= MAX_AUTHORIZED_PATHS {
                        allowed.remove(0);
                    }
                    allowed.push(canon);
                }
            }
        }
    }

    fn register_export_dir(&self, dir: &Path) {
        let Ok(mut allowed) = self.allowed_export_dirs.lock() else {
            return;
        };
        if let Ok(canon) = std::fs::canonicalize(dir) {
            if canon.is_dir() && !allowed.iter().any(|existing| existing == &canon) {
                if allowed.len() >= MAX_AUTHORIZED_PATHS {
                    allowed.remove(0);
                }
                allowed.push(canon);
            }
        }
    }

    fn authorize_read_paths(&self, paths: &[String]) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        let allowed = self
            .allowed_read_paths
            .lock()
            .map_err(|_| "Lock poisoned".to_string())?;
        for raw in paths {
            let p = Path::new(raw);
            let Ok(canon) = std::fs::canonicalize(p) else {
                return Err("Caminho inválido ou inacessível.".to_string());
            };
            let ok = allowed
                .iter()
                .any(|base| &canon == base || (base.is_dir() && canon.starts_with(base)));
            if !ok {
                return Err("Acesso ao caminho não autorizado pelo usuário.".to_string());
            }
        }
        Ok(())
    }

    fn authorize_export_dir(&self, dest_dir: &str) -> Result<String, String> {
        let p = Path::new(dest_dir);
        if std::fs::symlink_metadata(p)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true)
        {
            return Err("Pasta de destino inválida.".to_string());
        }
        let Ok(canon) = std::fs::canonicalize(p) else {
            return Err("Pasta de destino inválida.".to_string());
        };
        if !canon.is_dir() {
            return Err("Pasta de destino inválida.".to_string());
        }
        let allowed = self
            .allowed_export_dirs
            .lock()
            .map_err(|_| "Lock poisoned".to_string())?;
        if allowed.iter().any(|d| d == &canon) {
            Ok(canon.to_string_lossy().to_string())
        } else {
            Err("Pasta de exportação não autorizada pelo usuário.".to_string())
        }
    }
}

fn trigger_intrusion_lockdown(app: &AppHandle, runtime: &Arc<AppRuntime>, code: &str) {
    runtime.vault.lock();
    close_vault_popouts(app);
    sync_screen_protection(app, runtime);
    let _ = app.emit("intrusion-detected", code);
}

fn check_vault_intrusion(app: &AppHandle, state: &Arc<AppRuntime>, err: &str) {
    let is_tamper = err.contains("integridade")
        || err.contains("verificação criptográfica")
        || err.contains("Authentication or decryption failed")
        || err.contains("Corrupted")
        || err.contains("Invalid DEK");
    if is_tamper {
        trigger_intrusion_lockdown(app, state, "TAMPER_DETECTED");
    } else if err.starts_with("LOCKOUT:") {
        let unlocked = state.vault.status().map(|s| s.unlocked).unwrap_or(false);
        if unlocked {
            trigger_intrusion_lockdown(app, state, err);
        }
    }
}

fn validated_webview_origin(
    request: &tauri::http::Request<Vec<u8>>,
) -> Result<Option<&'static str>, ()> {
    let Some(origin_hdr) = request.headers().get("origin").and_then(|v| v.to_str().ok()) else {
        // Non-CORS same-origin element loads (<img>, <video>, <audio>) often omit Origin;
        // omit Access-Control-Allow-Origin rather than fabricating a trusted origin header.
        return Ok(None);
    };
    match origin_hdr {
        "http://tauri.localhost" => Ok(Some("http://tauri.localhost")),
        "https://tauri.localhost" => Ok(Some("https://tauri.localhost")),
        "tauri://localhost" => Ok(Some("tauri://localhost")),
        "http://localhost:1420" => Ok(Some("http://localhost:1420")),
        "http://127.0.0.1:1420" => Ok(Some("http://127.0.0.1:1420")),
        _ => Err(()),
    }
}

fn has_path_traversal(raw: &str) -> bool {
    raw.contains('\\') || raw.contains('\0') || raw.split('/').any(|seg| seg == "..")
}

#[cfg(target_os = "windows")]
fn ensure_overlay_visible(window: &tauri::WebviewWindow) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SW_SHOWNOACTIVATE,
    };
    if let Ok(hwnd) = window.hwnd() {
        let h = hwnd.0 as HWND;
        unsafe {
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_SHOWNOACTIVATE);
            }
            SetWindowPos(
                h,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

#[cfg(target_os = "windows")]
fn apply_desktop_widget_mode(window: &tauri::WebviewWindow, enable: bool) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SetWindowLongPtrW, SetWindowPos, GWLP_HWNDPARENT, HWND_BOTTOM,
        HWND_NOTOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    };
    if let Ok(hwnd) = window.hwnd() {
        let h = hwnd.0 as HWND;
        unsafe {
            if enable {
                let progman_cls: [u16; 8] = [
                    b'P' as u16,
                    b'r' as u16,
                    b'o' as u16,
                    b'g' as u16,
                    b'm' as u16,
                    b'a' as u16,
                    b'n' as u16,
                    0,
                ];
                let progman = FindWindowW(progman_cls.as_ptr(), std::ptr::null());
                if !progman.is_null() {
                    SetWindowLongPtrW(h, GWLP_HWNDPARENT, progman as _);
                }
                SetWindowPos(
                    h,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            } else {
                SetWindowLongPtrW(h, GWLP_HWNDPARENT, 0);
                SetWindowPos(
                    h,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn ensure_desktop_widget_visible(window: &tauri::WebviewWindow) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsIconic, SetWindowPos, ShowWindow, HWND_BOTTOM, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE,
    };
    if let Ok(hwnd) = window.hwnd() {
        let h = hwnd.0 as HWND;
        unsafe {
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_SHOWNOACTIVATE);
            }
            if GetForegroundWindow() != h {
                SetWindowPos(
                    h,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn apply_desktop_widget_mode(_window: &tauri::WebviewWindow, _enable: bool) {}

#[cfg(not(target_os = "windows"))]
fn ensure_desktop_widget_visible(_window: &tauri::WebviewWindow) {}

#[cfg(target_os = "windows")]
fn is_desktop_foreground() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return true;
        }
        let mut buf = [0u16; 64];
        let len = GetClassNameW(fg, buf.as_mut_ptr(), buf.len() as i32);
        if len <= 0 {
            return false;
        }
        let cls = String::from_utf16_lossy(&buf[..len as usize]);
        cls == "WorkerW" || cls == "Progman"
    }
}

#[cfg(not(target_os = "windows"))]
fn ensure_overlay_visible(_window: &tauri::WebviewWindow) {}

#[cfg(not(target_os = "windows"))]
fn is_desktop_foreground() -> bool {
    false
}

#[cfg(target_os = "windows")]
fn apply_rounded_corners(window: &tauri::WebviewWindow) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    if let Ok(hwnd) = window.hwnd() {
        let pref = DWMWCP_ROUND as u32;
        unsafe {
            DwmSetWindowAttribute(
                hwnd.0 as HWND,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                &pref as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn apply_rounded_corners(_window: &tauri::WebviewWindow) {}

#[cfg(target_os = "windows")]
fn apply_window_capture_protection(window: &tauri::WebviewWindow, enable: bool) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    };
    if let Ok(hwnd) = window.hwnd() {
        let affinity = if enable { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
        let ok = unsafe { SetWindowDisplayAffinity(hwnd.0 as HWND, affinity) };
        return ok != 0;
    }
    false
}

#[cfg(not(target_os = "windows"))]
fn apply_window_capture_protection(_window: &tauri::WebviewWindow, _enable: bool) -> bool {
    false
}

fn sync_screen_protection(app: &AppHandle, runtime: &AppRuntime) {
    let unlocked = runtime.vault.status().map(|s| s.unlocked).unwrap_or(false);
    let should_protect = unlocked && runtime.screen_protect_pref.load(Ordering::Relaxed);
    let mut main_active = false;
    if let Some(win) = app.get_webview_window("main") {
        main_active = apply_window_capture_protection(&win, should_protect);
    }
    for (label, win) in app.webview_windows() {
        if label.starts_with("note-vault-") {
            let _ = apply_window_capture_protection(&win, should_protect);
        }
    }
    if let Ok(mut guard) = runtime.vault.inner.lock() {
        guard.screen_protect_active = should_protect && main_active;
    }
}

#[tauri::command]
fn is_uninstall_gate_mode(state: State<Arc<AppRuntime>>) -> bool {
    state.uninstall_gate_mode
}

#[tauri::command]
fn get_public_store(state: State<Arc<AppRuntime>>) -> Result<PublicStore, String> {
    let guard = state
        .vault
        .inner
        .lock()
        .map_err(|_| "Lock poisoned".to_string())?;
    let store = VaultManager::load_public_store(&guard.data_dir)?;
    state
        .auto_lock_seconds
        .store(store.preferences.auto_lock_seconds, Ordering::Relaxed);
    state
        .screen_protect_pref
        .store(store.preferences.screen_protect, Ordering::Relaxed);
    Ok(store)
}

#[tauri::command]
fn save_public_notes(
    notes: Vec<StickyNote>,
    state: State<Arc<AppRuntime>>,
) -> Result<(), String> {
    let guard = state
        .vault
        .inner
        .lock()
        .map_err(|_| "Lock poisoned".to_string())?;
    let mut store = VaultManager::load_public_store(&guard.data_dir)?;
    let mut referenced: HashSet<String> = notes
        .iter()
        .flat_map(|n| n.attachments.iter().map(|a| a.stored_name.clone()))
        .collect();
    for n in &notes {
        if let Some(bg) = n.background_image.as_deref() {
            if let Some(stored) = bg.strip_prefix("pubmedia:") {
                referenced.insert(stored.to_string());
            }
        }
    }
    let media_dir = VaultManager::public_media_dir(&guard.data_dir);
    if media_dir.exists() {
        if let Ok(entries) = std::fs::read_dir(&media_dir) {
            for ent in entries.flatten() {
                let p = ent.path();
                if p.is_file() {
                    if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                        if !referenced.contains(name) {
                            let _ = std::fs::remove_file(&p);
                        }
                    }
                }
            }
        }
    }
    store.notes = notes;
    VaultManager::save_public_store(&guard.data_dir, &store)
}

#[cfg(target_os = "windows")]
fn apply_launch_on_startup(enable: bool) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val_name: Vec<u16> = "LockPad"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let mut hkey: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(format!(
            "Falha ao configurar inicialização com o Windows ({status})."
        ));
    }

    let res = if enable {
        let exe = std::env::current_exe()
            .map_err(|e| format!("Falha ao localizar executável do LockPad: {e}"))?;
        let cmd_wide: Vec<u16> = format!("\"{}\"", exe.to_string_lossy())
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let byte_len = (cmd_wide.len() * std::mem::size_of::<u16>()) as u32;
        let s = unsafe {
            RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_SZ,
                cmd_wide.as_ptr() as *const u8,
                byte_len,
            )
        };
        if s != 0 {
            Err(format!(
                "Falha ao gravar inicialização automática ({s})."
            ))
        } else {
            Ok(())
        }
    } else {
        let s = unsafe { RegDeleteValueW(hkey, val_name.as_ptr()) };
        if s != 0 && s != ERROR_FILE_NOT_FOUND {
            Err(format!(
                "Falha ao remover inicialização automática ({s})."
            ))
        } else {
            Ok(())
        }
    };

    unsafe {
        RegCloseKey(hkey);
    }
    res
}

#[cfg(target_os = "linux")]
fn apply_launch_on_startup(enable: bool) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    let config_root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .ok_or_else(|| "Diretório de configuração do usuário indisponível.".to_string())?;
    let autostart_dir = config_root.join("autostart");
    let desktop_file = autostart_dir.join("lockpad.desktop");

    if enable {
        let exe = std::env::current_exe()
            .map_err(|e| format!("Falha ao localizar executável do LockPad: {e}"))?;
        std::fs::create_dir_all(&autostart_dir)
            .map_err(|e| format!("Falha ao criar pasta autostart: {e}"))?;
        let escaped_exe = exe.to_string_lossy().replace('"', "\\\"");
        let content = format!(
            "[Desktop Entry]\nType=Application\nName=LockPad\nExec=\"{escaped_exe}\"\nX-GNOME-Autostart-enabled=true\n"
        );
        std::fs::write(&desktop_file, content)
            .map_err(|e| format!("Falha ao gravar autostart .desktop: {e}"))?;
    } else if desktop_file.exists() {
        std::fs::remove_file(&desktop_file)
            .map_err(|e| format!("Falha ao remover autostart .desktop: {e}"))?;
    }
    Ok(())
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn apply_launch_on_startup(_enable: bool) -> Result<(), String> {
    Ok(())
}

#[tauri::command]
fn save_preferences(
    app: AppHandle,
    preferences: AppPreferences,
    state: State<Arc<AppRuntime>>,
) -> Result<(), String> {
    apply_launch_on_startup(preferences.launch_on_startup)?;

    state
        .auto_lock_seconds
        .store(preferences.auto_lock_seconds, Ordering::Relaxed);
    state
        .screen_protect_pref
        .store(preferences.screen_protect, Ordering::Relaxed);

    {
        let guard = state
            .vault
            .inner
            .lock()
            .map_err(|_| "Lock poisoned".to_string())?;
        let mut store = VaultManager::load_public_store(&guard.data_dir)?;
        if store.notes.len() == 1 && crate::vault::is_default_welcome_note(&store.notes[0].title) {
            let (title, content) = crate::vault::default_public_welcome(&preferences.language);
            store.notes[0].title = title;
            store.notes[0].content = content;
        }
        store.preferences = preferences.clone();
        VaultManager::save_public_store(&guard.data_dir, &store)?;
    }

    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_always_on_top(preferences.always_on_top);
    }
    sync_screen_protection(&app, &state);
    Ok(())
}

#[tauri::command]
fn get_vault_status(state: State<Arc<AppRuntime>>) -> Result<VaultStatus, String> {
    state.vault.status()
}

#[tauri::command]
fn generate_recovery_key() -> String {
    VaultManager::generate_recovery_key().to_string()
}

#[tauri::command]
fn complete_onboarding(
    recovery_key: String,
    language: String,
    state: State<Arc<AppRuntime>>,
) -> Result<PublicStore, String> {
    let key = Zeroizing::new(recovery_key);
    state.vault.complete_onboarding(&key, &language)
}

#[tauri::command]
fn setup_vault(
    app: AppHandle,
    passphrase: String,
    state: State<Arc<AppRuntime>>,
) -> Result<VaultStatus, String> {
    let pass = Zeroizing::new(passphrase);
    let status = state.vault.setup_vault(&pass)?;
    sync_screen_protection(&app, &state);
    state.vault.status().or(Ok(status))
}

#[tauri::command]
fn try_unlock_vault(
    app: AppHandle,
    passphrase: String,
    state: State<Arc<AppRuntime>>,
) -> Result<bool, String> {
    let pass = Zeroizing::new(passphrase);
    match state.vault.try_unlock(&pass) {
        Ok(ok) => {
            if ok {
                sync_screen_protection(&app, &state);
            }
            Ok(ok)
        }
        Err(err) => {
            check_vault_intrusion(&app, state.inner(), &err);
            Err(err)
        }
    }
}

#[tauri::command]
fn stealth_try_unlock(
    app: AppHandle,
    candidate: String,
    state: State<Arc<AppRuntime>>,
) -> Result<bool, String> {
    let cand = Zeroizing::new(candidate);
    let ok = state.vault.stealth_check_and_unlock(&cand)?;
    if ok {
        sync_screen_protection(&app, &state);
    }
    Ok(ok)
}

fn close_vault_popouts(app: &AppHandle) {
    for (label, win) in app.webview_windows() {
        if label.starts_with("note-vault-") {
            let _ = win.close();
        }
    }
}

#[tauri::command]
fn lock_vault(app: AppHandle, state: State<Arc<AppRuntime>>) -> Result<VaultStatus, String> {
    state.vault.lock();
    close_vault_popouts(&app);
    sync_screen_protection(&app, &state);
    state.vault.status()
}

#[tauri::command]
fn minimize_window(window: tauri::WebviewWindow) -> Result<(), String> {
    window.hide().map_err(|e| format!("Hide to tray failed: {e}"))
}

#[tauri::command]
fn show_main_window(app: AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

#[tauri::command]
fn exit_app(app: AppHandle, state: State<Arc<AppRuntime>>) {
    state.vault.lock();
    close_vault_popouts(&app);
    app.exit(0);
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn open_note_window(
    app: AppHandle,
    note_id: String,
    is_vault: bool,
    x: Option<f64>,
    y: Option<f64>,
    pinned: bool,
    desktop_widget: bool,
    theme: String,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<(), String> {
    if is_vault {
        let unlocked = state.vault.status().map(|s| s.unlocked).unwrap_or(false);
        if !unlocked {
            return Err("Cofre bloqueado.".to_string());
        }
    }

    let pinned = pinned && !desktop_widget;
    let prefix = if is_vault { "note-vault-" } else { "note-pub-" };
    let safe_id: String = note_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe_id.is_empty() {
        return Err("ID da nota inválido.".to_string());
    }
    let label = format!("{prefix}{safe_id}");

    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.set_always_on_top(pinned);
        let _ = existing.set_skip_taskbar(pinned || desktop_widget);
        apply_desktop_widget_mode(&existing, desktop_widget);
        let _ = existing.unminimize();
        let _ = existing.set_focus();
        return Ok(());
    }

    let is_light = theme == "light";
    let url = format!(
        "index.html?popout={}&vault={}&theme={}",
        safe_id,
        if is_vault { "1" } else { "0" },
        if is_light { "light" } else { "dark" }
    );

    let bg = if is_light {
        tauri::window::Color(238, 244, 255, 255)
    } else {
        tauri::window::Color(15, 27, 66, 255)
    };

    let mut builder =
        tauri::WebviewWindowBuilder::new(&app, &label, tauri::WebviewUrl::App(url.into()))
            .title("LockPad — Nota")
            .inner_size(400.0, 310.0)
            .min_inner_size(340.0, 240.0)
            .resizable(true)
            .decorations(false)
            .transparent(false)
            .shadow(true)
            .skip_taskbar(pinned || desktop_widget)
            .background_color(bg)
            .always_on_top(pinned);

    if let (Some(px), Some(py)) = (x, y) {
        builder = builder.position(px, py);
    }

    let win = builder
        .build()
        .map_err(|e| format!("Failed to open note window: {e}"))?;

    if pinned {
        if let Ok(mut overlays) = state.pinned_overlays.lock() {
            overlays.insert(label.clone());
        }
        ensure_overlay_visible(&win);
    } else if desktop_widget {
        if let Ok(mut widgets) = state.desktop_widgets.lock() {
            widgets.insert(label.clone());
        }
        apply_desktop_widget_mode(&win, true);
        ensure_desktop_widget_visible(&win);
    }

    let app_for_event = app.clone();
    let note_id_for_event = note_id.clone();
    let label_for_event = label.clone();
    win.on_window_event(move |event| {
        if let tauri::WindowEvent::Destroyed = event {
            let rt = app_for_event.state::<Arc<AppRuntime>>();
            if let Ok(mut overlays) = rt.pinned_overlays.lock() {
                overlays.remove(&label_for_event);
            }
            if let Ok(mut widgets) = rt.desktop_widgets.lock() {
                widgets.remove(&label_for_event);
            }
            let _ = app_for_event.emit("note-popout-closed", &note_id_for_event);
        }
    });

    apply_rounded_corners(&win);
    if is_vault && state.screen_protect_pref.load(Ordering::Relaxed) {
        apply_window_capture_protection(&win, true);
    }
    Ok(())
}

#[tauri::command]
fn set_note_window_pinned(
    app: AppHandle,
    note_id: String,
    is_vault: bool,
    pinned: bool,
    state: State<Arc<AppRuntime>>,
) -> Result<(), String> {
    let prefix = if is_vault { "note-vault-" } else { "note-pub-" };
    let safe_id: String = note_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe_id.is_empty() {
        return Err("ID da nota inválido.".to_string());
    }
    let label = format!("{prefix}{safe_id}");
    if let Ok(mut overlays) = state.pinned_overlays.lock() {
        if pinned {
            overlays.insert(label.clone());
        } else {
            overlays.remove(&label);
        }
    }
    if pinned {
        if let Ok(mut widgets) = state.desktop_widgets.lock() {
            widgets.remove(&label);
        }
    }
    if let Some(win) = app.get_webview_window(&label) {
        if pinned {
            apply_desktop_widget_mode(&win, false);
        }
        let _ = win.set_skip_taskbar(pinned);
        win.set_always_on_top(pinned)
            .map_err(|e| format!("Failed to set always on top: {e}"))?;
        if pinned {
            ensure_overlay_visible(&win);
        }
    }
    Ok(())
}

#[tauri::command]
fn set_note_window_desktop_widget(
    app: AppHandle,
    note_id: String,
    is_vault: bool,
    desktop_widget: bool,
    state: State<Arc<AppRuntime>>,
) -> Result<(), String> {
    let prefix = if is_vault { "note-vault-" } else { "note-pub-" };
    let safe_id: String = note_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe_id.is_empty() {
        return Err("ID da nota inválido.".to_string());
    }
    let label = format!("{prefix}{safe_id}");
    if let Ok(mut widgets) = state.desktop_widgets.lock() {
        if desktop_widget {
            widgets.insert(label.clone());
        } else {
            widgets.remove(&label);
        }
    }
    if desktop_widget {
        if let Ok(mut overlays) = state.pinned_overlays.lock() {
            overlays.remove(&label);
        }
    }
    if let Some(win) = app.get_webview_window(&label) {
        if desktop_widget {
            let _ = win.set_always_on_top(false);
            let _ = win.set_skip_taskbar(true);
            apply_desktop_widget_mode(&win, true);
            ensure_desktop_widget_visible(&win);
        } else {
            apply_desktop_widget_mode(&win, false);
            let _ = win.set_skip_taskbar(false);
        }
    }
    Ok(())
}

#[tauri::command]
fn close_note_window(app: AppHandle, note_id: String, is_vault: bool) {
    let prefix = if is_vault { "note-vault-" } else { "note-pub-" };
    let safe_id: String = note_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let label = format!("{prefix}{safe_id}");
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.close();
    }
}

#[tauri::command]
fn touch_vault_activity(state: State<Arc<AppRuntime>>) {
    state.vault.touch_activity();
}

#[tauri::command]
fn change_passphrase(
    app: AppHandle,
    current_passphrase: String,
    new_passphrase: String,
    state: State<Arc<AppRuntime>>,
) -> Result<(), String> {
    let cur = Zeroizing::new(current_passphrase);
    let nxt = Zeroizing::new(new_passphrase);
    if let Err(err) = state.vault.change_passphrase(&cur, &nxt) {
        check_vault_intrusion(&app, state.inner(), &err);
        return Err(err);
    }
    Ok(())
}

#[tauri::command]
fn get_vault_manifest(state: State<Arc<AppRuntime>>) -> Result<VaultManifest, String> {
    state.vault.get_manifest()
}

#[tauri::command]
fn save_vault_notes(
    notes: Vec<StickyNote>,
    state: State<Arc<AppRuntime>>,
) -> Result<VaultManifest, String> {
    state.vault.save_notes(notes)
}

#[tauri::command]
fn create_vault_folder(
    parent_id: Option<String>,
    name: String,
    state: State<Arc<AppRuntime>>,
) -> Result<VaultManifest, String> {
    state.vault.create_folder(parent_id, name)
}

#[tauri::command]
fn rename_vault_folder(
    folder_id: String,
    name: String,
    state: State<Arc<AppRuntime>>,
) -> Result<VaultManifest, String> {
    state.vault.rename_folder(&folder_id, name)
}

#[tauri::command]
fn delete_vault_folder(
    folder_id: String,
    state: State<Arc<AppRuntime>>,
) -> Result<VaultManifest, String> {
    state.vault.delete_folder(&folder_id)
}

#[tauri::command]
async fn pick_authorized_paths(
    app: AppHandle,
    multiple: bool,
    directory: bool,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<Vec<String>, String> {
    let app_clone = app.clone();
    let picked: Vec<PathBuf> = tauri::async_runtime::spawn_blocking(move || {
        let builder = app_clone.dialog().file();
        if directory {
            if multiple {
                builder
                    .blocking_pick_folders()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|fp| fp.into_path().ok())
                    .collect()
            } else {
                builder
                    .blocking_pick_folder()
                    .and_then(|fp| fp.into_path().ok())
                    .into_iter()
                    .collect()
            }
        } else if multiple {
            builder
                .blocking_pick_files()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|fp| fp.into_path().ok())
                .collect()
        } else {
            builder
                .blocking_pick_file()
                .and_then(|fp| fp.into_path().ok())
                .into_iter()
                .collect()
        }
    })
    .await
    .map_err(|e| format!("Falha ao abrir seletor: {e}"))?;

    state.register_read_paths(&picked);
    Ok(picked
        .into_iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect())
}

#[tauri::command]
async fn pick_authorized_export_dir(
    app: AppHandle,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<Option<String>, String> {
    let app_clone = app.clone();
    let picked: Option<PathBuf> = tauri::async_runtime::spawn_blocking(move || {
        app_clone
            .dialog()
            .file()
            .blocking_pick_folder()
            .and_then(|fp| fp.into_path().ok())
    })
    .await
    .map_err(|e| format!("Falha ao abrir seletor de pasta: {e}"))?;

    if let Some(ref dir) = picked {
        state.register_export_dir(dir);
    }
    Ok(picked.map(|p| p.to_string_lossy().to_string()))
}

#[tauri::command]
fn import_vault_paths(
    paths: Vec<String>,
    folder_id: Option<String>,
    state: State<Arc<AppRuntime>>,
) -> Result<VaultManifest, String> {
    state.authorize_read_paths(&paths)?;
    state.vault.import_paths(paths, folder_id)
}

#[tauri::command]
fn import_vault_bytes(
    name: String,
    mime_type: String,
    bytes: Vec<u8>,
    folder_id: Option<String>,
    state: State<Arc<AppRuntime>>,
) -> Result<VaultManifest, String> {
    state
        .vault
        .import_bytes(name, mime_type, bytes, folder_id)
}

#[tauri::command]
fn delete_vault_file(
    file_id: String,
    state: State<Arc<AppRuntime>>,
) -> Result<VaultManifest, String> {
    state.vault.delete_file(&file_id)
}

#[tauri::command]
fn export_vault_file(
    file_id: String,
    dest_dir: String,
    state: State<Arc<AppRuntime>>,
) -> Result<String, String> {
    let authorized_dir = state.authorize_export_dir(&dest_dir)?;
    state.vault.export_file_to_dir(&file_id, &authorized_dir)
}

#[tauri::command]
fn export_vault_folder(
    folder_id: String,
    dest_dir: String,
    state: State<Arc<AppRuntime>>,
) -> Result<String, String> {
    let authorized_dir = state.authorize_export_dir(&dest_dir)?;
    state.vault.export_folder_to_dir(&folder_id, &authorized_dir)
}

#[tauri::command]
fn set_note_background_media(
    note_id: String,
    is_vault: bool,
    name: String,
    mime_type: String,
    bytes: Vec<u8>,
    state: State<Arc<AppRuntime>>,
) -> Result<String, String> {
    state
        .vault
        .set_note_background_bytes(&note_id, is_vault, name, mime_type, bytes)
}

#[tauri::command]
fn attach_public_files(
    note_id: String,
    paths: Vec<String>,
    state: State<Arc<AppRuntime>>,
) -> Result<Vec<StickyNote>, String> {
    state.authorize_read_paths(&paths)?;
    state.vault.attach_public_files(&note_id, paths)
}

#[tauri::command]
fn remove_public_attachment(
    note_id: String,
    attachment_id: String,
    state: State<Arc<AppRuntime>>,
) -> Result<Vec<StickyNote>, String> {
    state.vault.remove_public_attachment(&note_id, &attachment_id)
}

#[tauri::command]
fn export_public_attachment(
    stored_name: String,
    original_name: String,
    dest_dir: String,
    state: State<Arc<AppRuntime>>,
) -> Result<String, String> {
    let authorized_dir = state.authorize_export_dir(&dest_dir)?;
    state
        .vault
        .export_public_attachment(&stored_name, &original_name, &authorized_dir)
}

#[tauri::command]
fn attach_vault_note_files(
    note_id: String,
    paths: Vec<String>,
    state: State<Arc<AppRuntime>>,
) -> Result<VaultManifest, String> {
    state.authorize_read_paths(&paths)?;
    state.vault.attach_vault_note_files(&note_id, paths)
}

#[tauri::command]
fn remove_vault_note_attachment(
    note_id: String,
    attachment_id: String,
    state: State<Arc<AppRuntime>>,
) -> Result<VaultManifest, String> {
    state
        .vault
        .remove_vault_note_attachment(&note_id, &attachment_id)
}

#[tauri::command]
fn p2p_get_state(state: State<Arc<AppRuntime>>) -> P2pSnapshot {
    state.p2p.snapshot()
}

#[tauri::command]
fn p2p_start_host(
    device_name: Option<String>,
    preferred_port: Option<u16>,
    state: State<Arc<AppRuntime>>,
) -> Result<P2pSnapshot, String> {
    state.p2p.start_host(device_name, preferred_port)
}

#[tauri::command]
fn p2p_connect(
    host: String,
    port: u16,
    pairing_code: String,
    device_name: Option<String>,
    state: State<Arc<AppRuntime>>,
) -> Result<P2pSnapshot, String> {
    state
        .p2p
        .connect_to_peer(host, port, pairing_code, device_name)
}

#[tauri::command]
fn p2p_disconnect(clear_history: bool, state: State<Arc<AppRuntime>>) -> P2pSnapshot {
    state.p2p.stop_session(clear_history);
    state.p2p.snapshot()
}

#[tauri::command]
fn p2p_start_online_host(
    device_name: Option<String>,
    existing_room: Option<String>,
    state: State<Arc<AppRuntime>>,
) -> P2pSnapshot {
    state.p2p.start_online_host(device_name, existing_room)
}

#[tauri::command]
fn p2p_start_online_connect(
    room_code: String,
    device_name: Option<String>,
    state: State<Arc<AppRuntime>>,
) -> Result<P2pSnapshot, String> {
    state.p2p.start_online_connect(room_code, device_name)
}

#[tauri::command]
fn p2p_mark_reconnecting(state: State<Arc<AppRuntime>>) -> P2pSnapshot {
    state.p2p.mark_reconnecting()
}

#[tauri::command]
fn p2p_webrtc_drop_fallback(was_host: bool, error: String, state: State<Arc<AppRuntime>>) {
    state.p2p.webrtc_drop_fallback(was_host, error);
}

#[tauri::command]
fn p2p_dismiss_reconnect(state: State<Arc<AppRuntime>>) -> P2pSnapshot {
    state.p2p.dismiss_reconnect_prompt()
}

#[tauri::command]
fn p2p_delete_conversation(conv_id: String, state: State<Arc<AppRuntime>>) -> P2pSnapshot {
    state.p2p.delete_conversation(conv_id)
}

#[tauri::command]
async fn p2p_signal_post(
    room_code: String,
    role: String,
    payload_json: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || signal_post(room_code, role, payload_json))
        .await
        .map_err(|e| format!("Signaling task failed: {e}"))?
}

#[tauri::command]
async fn p2p_signal_poll(
    room_code: String,
    expected_role: String,
    seen_ids: Vec<String>,
) -> Result<Option<SignalPollResult>, String> {
    tauri::async_runtime::spawn_blocking(move || signal_poll(room_code, expected_role, seen_ids))
        .await
        .map_err(|e| format!("Signaling poll task failed: {e}"))?
}

#[tauri::command]
fn p2p_webrtc_channel_open(
    i_am_host: bool,
    room_code: String,
    state: State<Arc<AppRuntime>>,
) -> Result<Vec<u8>, String> {
    state.p2p.webrtc_channel_open(i_am_host, room_code)
}

#[tauri::command]
fn p2p_webrtc_recv_packet(packet: Vec<u8>, state: State<Arc<AppRuntime>>) -> Result<(), String> {
    state.p2p.webrtc_recv_packet(packet)
}

#[tauri::command]
fn p2p_webrtc_closed(state: State<Arc<AppRuntime>>) {
    state.p2p.webrtc_channel_closed();
}

#[tauri::command]
fn p2p_webrtc_set_error(error: String, state: State<Arc<AppRuntime>>) {
    state.p2p.webrtc_set_error(error);
}

#[tauri::command]
fn p2p_send_chat(text: String, state: State<Arc<AppRuntime>>) -> Result<P2pSnapshot, String> {
    state.p2p.send_chat(text)
}

#[tauri::command]
fn p2p_send_note(
    note: StickyNote,
    from_vault: bool,
    state: State<Arc<AppRuntime>>,
) -> Result<P2pSnapshot, String> {
    if from_vault {
        let unlocked = state.vault.status().map(|s| s.unlocked).unwrap_or(false);
        if !unlocked {
            return Err("Cofre bloqueado.".to_string());
        }
    }
    state.p2p.send_note(note, from_vault)
}

#[tauri::command]
fn p2p_send_files(paths: Vec<String>, state: State<Arc<AppRuntime>>) -> Result<P2pSnapshot, String> {
    state.authorize_read_paths(&paths)?;
    state.p2p.send_local_files(paths)
}

#[tauri::command]
fn p2p_send_vault_file(
    file_id: String,
    state: State<Arc<AppRuntime>>,
) -> Result<P2pSnapshot, String> {
    state.p2p.send_vault_file(file_id)
}

#[tauri::command]
fn p2p_save_to_public(
    transfer_id: String,
    state: State<Arc<AppRuntime>>,
) -> Result<Vec<StickyNote>, String> {
    state.p2p.save_incoming_to_public(&transfer_id)
}

#[tauri::command]
fn p2p_save_to_vault(
    transfer_id: String,
    state: State<Arc<AppRuntime>>,
) -> Result<VaultManifest, String> {
    state.p2p.save_incoming_to_vault(&transfer_id)
}

#[tauri::command]
fn p2p_export_file(
    transfer_id: String,
    dest_dir: String,
    state: State<Arc<AppRuntime>>,
) -> Result<String, String> {
    let authorized_dir = state.authorize_export_dir(&dest_dir)?;
    state
        .p2p
        .export_incoming_to_dir(&transfer_id, &authorized_dir)
}

#[tauri::command]
fn verify_and_destroy_vault(
    app: AppHandle,
    passphrase: String,
    confirmed: bool,
    also_wipe_public: bool,
    state: State<Arc<AppRuntime>>,
) -> Result<(), String> {
    let pass = Zeroizing::new(passphrase);
    if let Err(err) = state
        .vault
        .verify_and_destroy_vault(&pass, confirmed, also_wipe_public)
    {
        check_vault_intrusion(&app, state.inner(), &err);
        return Err(err);
    }
    if also_wipe_public {
        state.p2p.wipe_all_history();
    }
    close_vault_popouts(&app);
    if let Ok(mut overlays) = state.pinned_overlays.lock() {
        overlays.retain(|l| !l.starts_with("note-vault-"));
    }
    if let Ok(mut widgets) = state.desktop_widgets.lock() {
        widgets.retain(|l| !l.starts_with("note-vault-"));
    }
    sync_screen_protection(&app, &state);
    Ok(())
}

#[tauri::command]
async fn check_for_updates(app: AppHandle) -> Result<UpdateCheckResult, String> {
    let version = app.package_info().version.to_string();
    tauri::async_runtime::spawn_blocking(move || updater::check_github_update(&version))
        .await
        .map_err(|e| format!("Erro na tarefa de atualização: {e}"))?
}

#[tauri::command]
async fn install_github_update(
    app: AppHandle,
    download_url: String,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<String, String> {
    let version = app.package_info().version.to_string();
    let msg = tauri::async_runtime::spawn_blocking(move || {
        updater::download_and_install_update(&version, &download_url)
    })
    .await
    .map_err(|e| format!("Erro ao baixar atualização: {e}"))??;

    state.vault.lock();
    close_vault_popouts(&app);
    let app_clone = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(450));
        app_clone.exit(0);
    });
    Ok(msg)
}

#[tauri::command]
fn complete_uninstall_gate(allow_uninstall: bool) {
    if allow_uninstall {
        let _ = apply_launch_on_startup(false);
        std::process::exit(0);
    } else {
        std::process::exit(1);
    }
}

const MAX_PROTOCOL_RANGE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_FULL_MEDIA_BYTES: u64 = 64 * 1024 * 1024;

fn parse_range_header(header: &str, total: u64) -> Option<(u64, u64)> {
    let spec = header.strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    if total == 0 {
        return None;
    }
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let clamped_suffix = suffix.min(MAX_PROTOCOL_RANGE_BYTES);
        let start = total.saturating_sub(clamped_suffix);
        return Some((start, total - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    let end: u64 = if end_s.is_empty() {
        start
            .saturating_add(1024 * 1024 - 1)
            .min(total - 1)
    } else {
        end_s
            .parse::<u64>()
            .ok()?
            .min(start.saturating_add(MAX_PROTOCOL_RANGE_BYTES - 1))
            .min(total - 1)
    };
    if start > end || start >= total {
        return None;
    }
    Some((start, end))
}

fn sanitize_http_mime(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty()
        && trimmed.len() <= 128
        && trimmed.contains('/')
        && !trimmed
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b == b'\r' || b == b'\n')
        && tauri::http::HeaderValue::from_str(trimmed).is_ok()
    {
        trimmed.to_string()
    } else {
        "application/octet-stream".to_string()
    }
}

fn build_http_response(
    status: u16,
    mime: Option<&str>,
    allowed_origin: Option<&str>,
    content_range: Option<String>,
    no_store: bool,
    accept_ranges: bool,
    body: Vec<u8>,
) -> tauri::http::Response<Vec<u8>> {
    let body_len = body.len();
    let mut builder = tauri::http::Response::builder().status(status);
    if let Some(m) = mime {
        builder = builder.header("Content-Type", sanitize_http_mime(m));
    }
    if let Some(origin) = allowed_origin {
        builder = builder.header("Access-Control-Allow-Origin", origin);
    }
    if let Some(cr) = content_range {
        builder = builder.header("Content-Range", cr);
    }
    if no_store {
        builder = builder.header("Cache-Control", "no-store, no-cache, must-revalidate");
    }
    if accept_ranges {
        builder = builder
            .header("Accept-Ranges", "bytes")
            .header("Content-Length", body_len.to_string());
    }
    builder
        .body(body)
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}

fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn extract_blob_id(uri_path: &str) -> String {
    let decoded = percent_decode_path(uri_path);
    let trimmed = decoded.trim_start_matches('/');
    trimmed
        .strip_prefix("blob/")
        .unwrap_or(trimmed)
        .to_string()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let uninstall_gate_mode = std::env::args().any(|a| a == "--uninstall-gate");

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) =
                    event
                {
                    let runtime = window.app_handle().state::<Arc<AppRuntime>>();
                    runtime.register_read_paths(paths);
                }
            }
        })
        .register_uri_scheme_protocol("vault", |ctx, request| {
            let app = ctx.app_handle();
            let runtime = app.state::<Arc<AppRuntime>>();

            let Ok(allowed_origin) = validated_webview_origin(&request) else {
                return build_http_response(403, None, None, None, true, false, b"Forbidden".to_vec());
            };

            let uri_path = request.uri().path();
            let raw_path = percent_decode_path(uri_path);
            if has_path_traversal(uri_path) || has_path_traversal(&raw_path) {
                trigger_intrusion_lockdown(app, &runtime, "Vault path traversal");
                return build_http_response(403, None, None, None, true, false, b"Forbidden".to_vec());
            }

            let file_id = extract_blob_id(request.uri().path());
            if file_id.is_empty() {
                return build_http_response(404, None, None, None, true, false, b"Not found".to_vec());
            }

            let range_hdr = request
                .headers()
                .get("range")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());

            // Check file total size first via manifest
            let file_meta = {
                let guard = match runtime.vault.inner.lock() {
                    Ok(g) => g,
                    Err(_) => {
                        return build_http_response(500, None, None, None, true, false, Vec::new());
                    }
                };
                if guard.dek.is_none() {
                    return build_http_response(
                        401,
                        None,
                        None,
                        None,
                        true,
                        false,
                        b"Vault locked".to_vec(),
                    );
                }
                guard.manifest.as_ref().and_then(|m| {
                    m.files
                        .iter()
                        .chain(m.note_blobs.iter())
                        .find(|f| f.id == file_id)
                        .cloned()
                })
            };

            let Some(vf) = file_meta else {
                return build_http_response(404, None, None, None, true, false, b"Not found".to_vec());
            };

            let total = vf.size_bytes;
            if total == 0 {
                return build_http_response(
                    200,
                    Some(&vf.mime_type),
                    allowed_origin,
                    None,
                    true,
                    true,
                    Vec::new(),
                );
            }

            if let Some(rh) = range_hdr {
                if let Some((start, end)) = parse_range_header(&rh, total) {
                    if let Ok((mime, total_len, mut data)) =
                        runtime.vault.read_blob_range(&file_id, start, end)
                    {
                        let body = std::mem::take(&mut *data);
                        return build_http_response(
                            206,
                            Some(&mime),
                            allowed_origin,
                            Some(format!("bytes {start}-{end}/{total_len}")),
                            true,
                            true,
                            body,
                        );
                    }
                }
                return build_http_response(
                    416,
                    None,
                    None,
                    Some(format!("bytes */{total}")),
                    true,
                    false,
                    Vec::new(),
                );
            }

            if total > MAX_FULL_MEDIA_BYTES {
                let end = (MAX_PROTOCOL_RANGE_BYTES - 1).min(total - 1);
                return match runtime.vault.read_blob_range(&file_id, 0, end) {
                    Ok((mime, total_len, mut data)) => {
                        let body = std::mem::take(&mut *data);
                        build_http_response(
                            206,
                            Some(&mime),
                            allowed_origin,
                            Some(format!("bytes 0-{end}/{total_len}")),
                            true,
                            true,
                            body,
                        )
                    }
                    Err(_) => build_http_response(500, None, None, None, true, false, Vec::new()),
                };
            }

            match runtime.vault.read_blob_range(&file_id, 0, total - 1) {
                Ok((mime, _total_len, mut data)) => {
                    let body = std::mem::take(&mut *data);
                    build_http_response(
                        200,
                        Some(&mime),
                        allowed_origin,
                        None,
                        true,
                        true,
                        body,
                    )
                }
                Err(_) => build_http_response(500, None, None, None, true, false, Vec::new()),
            }
        })
        .register_uri_scheme_protocol("pubmedia", |ctx, request| {
            use std::io::{Read, Seek, SeekFrom};
            let app = ctx.app_handle();
            let runtime = app.state::<Arc<AppRuntime>>();

            let Ok(allowed_origin) = validated_webview_origin(&request) else {
                return build_http_response(403, None, None, None, false, false, b"Forbidden".to_vec());
            };

            let uri_path = request.uri().path();
            let raw_decoded = percent_decode_path(uri_path);
            if has_path_traversal(uri_path) || has_path_traversal(&raw_decoded) {
                trigger_intrusion_lockdown(app, &runtime, "Public media path traversal");
                return build_http_response(403, None, None, None, false, false, b"Forbidden".to_vec());
            }

            let raw_name = extract_blob_id(request.uri().path());
            if raw_name.is_empty() {
                return build_http_response(404, None, None, None, false, false, b"Not found".to_vec());
            }
            let safe_name = crate::vault::sanitize_filename(&raw_name);
            let data_dir = match runtime.vault.inner.lock() {
                Ok(g) => g.data_dir.clone(),
                Err(_) => {
                    return build_http_response(500, None, None, None, false, false, Vec::new());
                }
            };
            let file_path = VaultManager::public_media_dir(&data_dir).join(&safe_name);
            let mut f = match std::fs::File::open(&file_path) {
                Ok(f) => f,
                Err(_) => {
                    return build_http_response(404, None, None, None, false, false, b"Not found".to_vec());
                }
            };
            let total = f.metadata().map(|m| m.len()).unwrap_or(0);
            let mime = mime_guess::from_path(&file_path)
                .first_or_octet_stream()
                .essence_str()
                .to_string();

            if total == 0 {
                return build_http_response(
                    200,
                    Some(&mime),
                    allowed_origin,
                    None,
                    false,
                    true,
                    Vec::new(),
                );
            }

            let range_hdr = request
                .headers()
                .get("range")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());

            if let Some(rh) = range_hdr {
                if let Some((start, end)) = parse_range_header(&rh, total) {
                    let len = (end - start + 1) as usize;
                    let mut buf = vec![0u8; len];
                    if f.seek(SeekFrom::Start(start)).is_ok() && f.read_exact(&mut buf).is_ok() {
                        return build_http_response(
                            206,
                            Some(&mime),
                            allowed_origin,
                            Some(format!("bytes {start}-{end}/{total}")),
                            false,
                            true,
                            buf,
                        );
                    }
                }
                return build_http_response(
                    416,
                    None,
                    None,
                    Some(format!("bytes */{total}")),
                    false,
                    false,
                    Vec::new(),
                );
            }

            if total > MAX_FULL_MEDIA_BYTES {
                let len = MAX_PROTOCOL_RANGE_BYTES.min(total) as usize;
                let mut buf = vec![0u8; len];
                return match f.read_exact(&mut buf) {
                    Ok(()) => build_http_response(
                        206,
                        Some(&mime),
                        allowed_origin,
                        Some(format!("bytes 0-{}/{total}", len - 1)),
                        false,
                        true,
                        buf,
                    ),
                    Err(_) => build_http_response(500, None, None, None, false, false, Vec::new()),
                };
            }

            let mut buf = Vec::with_capacity(total as usize);
            match f.read_to_end(&mut buf) {
                Ok(_) => build_http_response(
                    200,
                    Some(&mime),
                    allowed_origin,
                    None,
                    false,
                    true,
                    buf,
                ),
                Err(_) => build_http_response(500, None, None, None, false, false, Vec::new()),
            }
        })
        .setup(move |app| {
            let data_dir = app
                .path()
                .app_local_data_dir()
                .map_err(|e| format!("Failed to resolve local data dir: {e}"))?;
            let vault = Arc::new(
                VaultManager::new(data_dir.clone())
                    .map_err(|e| format!("Failed to initialize vault: {e}"))?,
            );
            let p2p = P2pManager::new(vault.clone())
                .map_err(|e| format!("Failed to initialize P2P manager: {e}"))?;
            p2p.set_app_handle(app.handle().clone());
            if !uninstall_gate_mode {
                p2p.ensure_lan_discovery();
            }

            let prefs = VaultManager::load_public_store(&data_dir)
                .map(|s| s.preferences)
                .unwrap_or_default();

            let runtime = Arc::new(AppRuntime {
                vault,
                p2p,
                auto_lock_seconds: AtomicU64::new(prefs.auto_lock_seconds),
                screen_protect_pref: AtomicBool::new(prefs.screen_protect),
                uninstall_gate_mode,
                pinned_overlays: Mutex::new(HashSet::new()),
                desktop_widgets: Mutex::new(HashSet::new()),
                allowed_read_paths: Mutex::new(Vec::new()),
                allowed_export_dirs: Mutex::new(Vec::new()),
            });

            if uninstall_gate_mode {
                // If no vault exists, allow uninstallation immediately
                if let Ok(st) = runtime.vault.status() {
                    if !st.exists {
                        std::process::exit(0);
                    }
                }
                if let Some(win) = app.get_webview_window("main") {
                    apply_rounded_corners(&win);
                    let _ = win.set_title("LockPad — Verificação de Desinstalação");
                    let _ = win.set_always_on_top(true);
                }
            } else {
                if prefs.launch_on_startup {
                    let _ = apply_launch_on_startup(true);
                }
                if let Some(win) = app.get_webview_window("main") {
                    apply_rounded_corners(&win);
                    let _ = win.set_always_on_top(prefs.always_on_top);
                }

                // System Tray (minimize to background notification area)
                use tauri::menu::{MenuBuilder, MenuItemBuilder};
                use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

                let show_item = MenuItemBuilder::with_id("tray_show", "Abrir LockPad")
                    .build(app)?;
                let quit_item = MenuItemBuilder::with_id("tray_quit", "Fechar LockPad")
                    .build(app)?;
                let tray_menu = MenuBuilder::new(app)
                    .items(&[&show_item, &quit_item])
                    .build()?;

                let mut tray_builder = TrayIconBuilder::new()
                    .tooltip("LockPad")
                    .menu(&tray_menu)
                    .show_menu_on_left_click(false)
                    .on_menu_event(|app, event| match event.id().as_ref() {
                        "tray_show" => {
                            if let Some(win) = app.get_webview_window("main") {
                                let _ = win.show();
                                let _ = win.unminimize();
                                let _ = win.set_focus();
                            }
                        }
                        "tray_quit" => {
                            let state = app.state::<Arc<AppRuntime>>();
                            state.vault.lock();
                            close_vault_popouts(app);
                            app.exit(0);
                        }
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            let app = tray.app_handle();
                            if let Some(win) = app.get_webview_window("main") {
                                let _ = win.show();
                                let _ = win.unminimize();
                                let _ = win.set_focus();
                            }
                        }
                    });

                if let Some(icon) = app.default_window_icon().cloned() {
                    tray_builder = tray_builder.icon(icon);
                }
                let _ = tray_builder.build(app)?;
            }

            // Spawn auto-lock & overlay desktop-survival watchdog thread
            let handle = app.handle().clone();
            let runtime_bg = runtime.clone();
            std::thread::spawn(move || {
                let mut tick: u64 = 0;
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(350));
                    tick = tick.wrapping_add(1);

                    // Keep pinned overlay notes visible even after Win+D / "Show Desktop"
                    let overlay_labels: Vec<String> = runtime_bg
                        .pinned_overlays
                        .lock()
                        .map(|s| s.iter().cloned().collect())
                        .unwrap_or_default();
                    if !overlay_labels.is_empty() && is_desktop_foreground() {
                        for label in &overlay_labels {
                            if let Some(win) = handle.get_webview_window(label) {
                                ensure_overlay_visible(&win);
                            }
                        }
                    }

                    // Keep Rainmeter-style desktop widget notes pinned to desktop behind other windows
                    let widget_labels: Vec<String> = runtime_bg
                        .desktop_widgets
                        .lock()
                        .map(|s| s.iter().cloned().collect())
                        .unwrap_or_default();
                    if !widget_labels.is_empty() {
                        for label in &widget_labels {
                            if let Some(win) = handle.get_webview_window(label) {
                                ensure_desktop_widget_visible(&win);
                            }
                        }
                    }

                    // Check auto-lock every ~5s
                    if !tick.is_multiple_of(14) {
                        continue;
                    }
                    let timeout = runtime_bg.auto_lock_seconds.load(Ordering::Relaxed);
                    if timeout == 0 {
                        continue;
                    }
                    let mut locked_now = false;
                    if let Ok(mut guard) = runtime_bg.vault.inner.lock() {
                        if guard.dek.is_some() && guard.last_activity.elapsed().as_secs() >= timeout
                        {
                            guard.dek = None;
                            guard.manifest = None;
                            locked_now = true;
                        }
                    }
                    if locked_now {
                        close_vault_popouts(&handle);
                        sync_screen_protection(&handle, &runtime_bg);
                        let _ = handle.emit("vault-auto-locked", ());
                    }
                }
            });

            app.manage(runtime);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            is_uninstall_gate_mode,
            get_public_store,
            save_public_notes,
            save_preferences,
            get_vault_status,
            generate_recovery_key,
            complete_onboarding,
            setup_vault,
            try_unlock_vault,
            stealth_try_unlock,
            lock_vault,
            touch_vault_activity,
            change_passphrase,
            get_vault_manifest,
            save_vault_notes,
            create_vault_folder,
            rename_vault_folder,
            delete_vault_folder,
            pick_authorized_paths,
            pick_authorized_export_dir,
            import_vault_paths,
            import_vault_bytes,
            delete_vault_file,
            export_vault_file,
            export_vault_folder,
            verify_and_destroy_vault,
            complete_uninstall_gate,
            minimize_window,
            show_main_window,
            exit_app,
            open_note_window,
            set_note_window_pinned,
            set_note_window_desktop_widget,
            close_note_window,
            set_note_background_media,
            attach_public_files,
            remove_public_attachment,
            export_public_attachment,
            attach_vault_note_files,
            remove_vault_note_attachment,
            p2p_get_state,
            p2p_start_host,
            p2p_connect,
            p2p_disconnect,
            p2p_start_online_host,
            p2p_start_online_connect,
            p2p_mark_reconnecting,
            p2p_webrtc_drop_fallback,
            p2p_dismiss_reconnect,
            p2p_delete_conversation,
            p2p_signal_post,
            p2p_signal_poll,
            p2p_webrtc_channel_open,
            p2p_webrtc_recv_packet,
            p2p_webrtc_closed,
            p2p_webrtc_set_error,
            p2p_send_chat,
            p2p_send_note,
            p2p_send_files,
            p2p_send_vault_file,
            p2p_save_to_public,
            p2p_save_to_vault,
            p2p_export_file,
            check_for_updates,
            install_github_update,
        ])
        .run(tauri::generate_context!())
        .expect("error while running LockPad");
}

#[cfg(test)]
mod app_tests {
    use super::{
        extract_blob_id, has_path_traversal, percent_decode_path, sanitize_http_mime,
        validated_webview_origin, AppRuntime,
    };
    use crate::p2p::P2pManager;
    use crate::vault::VaultManager;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, AtomicU64};
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    #[test]
    fn extract_blob_id_decodes_windows_convert_file_src_paths() {
        assert_eq!(
            extract_blob_id("/blob%2F123_Crazy%20frog%20Bass.mp3"),
            "123_Crazy frog Bass.mp3"
        );
        assert_eq!(
            extract_blob_id("/blob/456_habbo-habboween.gif"),
            "456_habbo-habboween.gif"
        );
    }

    #[test]
    fn percent_decode_handles_multibyte_utf8_after_percent_without_panicking() {
        assert_eq!(percent_decode_path("/blob/%é"), "/blob/%é");
        assert_eq!(percent_decode_path("/blob/%aé"), "/blob/%aé");
        assert_eq!(percent_decode_path("/blob/%"), "/blob/%");
        assert_eq!(percent_decode_path("/blob/%GG"), "/blob/%GG");
        assert_eq!(percent_decode_path("/blob/caf%C3%A9"), "/blob/café");
    }

    #[test]
    fn path_traversal_guard_catches_escape_sequences_without_false_positives() {
        assert!(has_path_traversal("/blob/../../etc/passwd"));
        assert!(has_path_traversal("/blob/../secret"));
        assert!(has_path_traversal(".."));
        assert!(has_path_traversal("/.."));
        assert!(has_path_traversal("..\\vault.meta"));
        assert!(has_path_traversal("abc\0def"));
        assert!(!has_path_traversal("/blob/123_foto-limpa.png"));
        assert!(!has_path_traversal("/blob/123_ferias..2026.png"));
        assert!(!has_path_traversal("/blob/v1..v2/nota..final.txt"));
    }

    #[test]
    fn origin_validator_omits_cors_header_when_missing_and_blocks_untrusted() {
        let no_origin = tauri::http::Request::builder()
            .uri("vault://localhost/blob/test")
            .body(Vec::new())
            .unwrap();
        assert_eq!(validated_webview_origin(&no_origin), Ok(None));

        let valid_origin = tauri::http::Request::builder()
            .uri("vault://localhost/blob/test")
            .header("origin", "http://tauri.localhost")
            .body(Vec::new())
            .unwrap();
        assert_eq!(
            validated_webview_origin(&valid_origin),
            Ok(Some("http://tauri.localhost"))
        );

        let bad_origin = tauri::http::Request::builder()
            .uri("vault://localhost/blob/test")
            .header("origin", "https://evil.example")
            .body(Vec::new())
            .unwrap();
        assert_eq!(validated_webview_origin(&bad_origin), Err(()));
    }

    #[test]
    fn mime_header_sanitizer_blocks_crlf_and_invalid_values() {
        assert_eq!(sanitize_http_mime("video/mp4"), "video/mp4");
        assert_eq!(
            sanitize_http_mime("text/plain\r\nX-Injected: evil"),
            "application/octet-stream"
        );
        assert_eq!(sanitize_http_mime("not-a-mime"), "application/octet-stream");
    }

    #[test]
    fn path_authorization_restricts_arbitrary_reads_and_exports() {
        let base = std::env::temp_dir().join(format!("lp_auth_{}", Uuid::new_v4()));
        let auth_dir = base.join("picked_dir");
        let export_dir = base.join("export_dir");
        let secret_file = base.join("unpicked_secret.txt");
        let picked_file = base.join("picked.txt");
        let child_file = auth_dir.join("inside.txt");
        let sibling_dir = base.join("picked_dir_extra");
        let sibling_file = sibling_dir.join("outside.txt");

        std::fs::create_dir_all(&auth_dir).unwrap();
        std::fs::create_dir_all(&export_dir).unwrap();
        std::fs::create_dir_all(&sibling_dir).unwrap();
        std::fs::write(&secret_file, b"secret").unwrap();
        std::fs::write(&picked_file, b"ok").unwrap();
        std::fs::write(&child_file, b"inside").unwrap();
        std::fs::write(&sibling_file, b"outside").unwrap();

        let vault_dir = base.join("vault_data");
        let vault = Arc::new(VaultManager::new(vault_dir).unwrap());
        let p2p = P2pManager::new(vault.clone()).unwrap();
        let runtime = AppRuntime {
            vault,
            p2p,
            auto_lock_seconds: AtomicU64::new(0),
            screen_protect_pref: AtomicBool::new(true),
            uninstall_gate_mode: false,
            pinned_overlays: Mutex::new(HashSet::new()),
            desktop_widgets: Mutex::new(HashSet::new()),
            allowed_read_paths: Mutex::new(Vec::new()),
            allowed_export_dirs: Mutex::new(Vec::new()),
        };

        assert!(runtime
            .authorize_read_paths(&[secret_file.to_string_lossy().to_string()])
            .is_err());
        assert!(runtime
            .authorize_export_dir(&export_dir.to_string_lossy())
            .is_err());

        runtime.register_read_paths(&[picked_file.clone(), auth_dir.clone()]);
        runtime.register_export_dir(&export_dir);

        assert!(runtime
            .authorize_read_paths(&[picked_file.to_string_lossy().to_string()])
            .is_ok());
        assert!(runtime
            .authorize_read_paths(&[child_file.to_string_lossy().to_string()])
            .is_ok());
        assert!(runtime
            .authorize_read_paths(&[auth_dir.to_string_lossy().to_string()])
            .is_ok());
        assert!(runtime
            .authorize_read_paths(&[sibling_file.to_string_lossy().to_string()])
            .is_err());
        assert!(runtime
            .authorize_read_paths(&[secret_file.to_string_lossy().to_string()])
            .is_err());
        assert!(runtime
            .authorize_export_dir(&export_dir.to_string_lossy())
            .is_ok());
        assert!(runtime
            .authorize_export_dir(&auth_dir.to_string_lossy())
            .is_err());

        let _ = std::fs::remove_dir_all(&base);
    }
}
