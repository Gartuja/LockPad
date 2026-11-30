# LockPad

**LockPad** is a desktop sticky notes application with a **encrypted vault** hidden behind a discreet passphrase trigger. Built with **React + TypeScript + Tauri v2 (Rust)**, it looks and behaves like a clean glassmorphic sticky-notes app while protecting private notes, images, videos, and entire folder trees with modern authenticated cryptography.

---

## Features

### Sticky Notes & Desktop Experience
- **Light & Dark Themes**: Translucent glassmorphic interface with instant switching between Dark and Light modes.
- **Rich Notes & Checklists**: Write formatted notes (`Bold`, `Italic`, `Strikethrough`, `Underline`) or convert any note into an interactive To-Do checklist.
- **Full Per-Note Customization**:
  - **10 Color Themes**: Full-card color tinting with matching accent strips across both Dark and Light modes.
  - **15 Font Styles**: Visual font selector rendered in each typeface with Windows & Linux font fallbacks.
  - **Adjustable Text Size**: Per-note font sizing from `11px` to `26px` (`AA`).
  - **Custom Image & GIF Backgrounds**: Personalize any note with `JPEG`, `PNG`, or animated `GIF` backgrounds with automatic readability scrims.
  - **File & Media Attachments on Any Note (Normal & Vault)**: Attach images, GIFs, videos, audio clips, and arbitrary documents directly to both regular sticky notes and encrypted vault sticky notes (stored as XChaCha20-Poly1305 encrypted blobs inside the vault) with inline playback/preview and export.
- **Floating Notes, Always-On-Top Overlay & Desktop Widget Mode**:
  - Drag any note outside the main LockPad window (or click detach) to float it independently on your desktop with real-time sync.
  - Pin any note as an **Always-On-Top Overlay** — protected against Windows **"Show Desktop" (`Win+D`)** so pinned notes remain visible.
  - Or switch a note to **Desktop Widget Mode (Rainmeter-style)** so it sits directly on the desktop behind open application windows while staying visible after `Win+D`.
- **Protected Vault Folder & Executable Deletion Lock**:
  - Active vault folders (`vault/`) are marked hidden/system with Windows NTFS `(DE)` deny permissions and a locked `.lockpad.guard` file handle while running.
  - The LockPad executable is also protected against accidental/unauthorized deletion or moving to the Recycle Bin until authenticated with your vault passphrase or 24-character recovery key.
- **End-to-End Encrypted P2P Sharing & Chat**:
  - Connect two LockPad computers over the **Internet (Zero-Config Room Code `LP-XXXX-YYYY` via WebRTC DataChannel & blind E2EE signaling)** or over LAN, VPN (Tailscale, ZeroTier, Radmin), and direct `IP:Port#PIN` with automatic LAN beacon discovery.
  - Ephemeral **X25519** key exchange + **SHA-256** transcript binding + **6-digit SAS** fingerprint verification + **XChaCha20-Poly1305** encrypted packets with monotonic sequence AAD.
  - Real-time RAM-only **encrypted chat**, plus chunked encrypted transfer of **normal notes, secret vault notes, vault files, and local files**. Recipients choose on arrival whether to save into a **Normal Note**, stream directly **RAM-to-Vault** (`XChaCha20-Poly1305`), or export to a folder.
- **System Tray & Safe Exit**:
  - Minimize sends LockPad to the system tray (notification area).
  - Closing the main window prompts for confirmation before exiting and locks the vault.

### Stealth Encrypted Vault & Security Architecture
- **Discreet Passphrase Trigger**:
  - Set up a master passphrase in **Settings** — it is never stored on disk.
  - Type your passphrase directly into any regular sticky note (desktop or main window) or press `Ctrl+Shift+K` to unlock the hidden **LockPad Vault**.
  - On match, the passphrase text is immediately stripped from the public note before persistence.
- **Modern Cryptography (Rust Native)**:
  - **Key Derivation**: **Argon2id** (`64 MiB` memory, `3` iterations, `4` lanes) with a 32-byte random salt to derive a KEK wrapping a random 256-bit Data Encryption Key (DEK).
  - **Authenticated Encryption**: **XChaCha20-Poly1305** with unique 192-bit nonces and Associated Authenticated Data (AAD) for `vault.meta`, `manifest.enc`, and every file chunk.
  - **Memory Hygiene**: Keys and plaintext passphrases are wrapped in `Zeroizing` and wiped from RAM when locking (`Ctrl+Shift+L`), on auto-lock timeout, or on exit.
  - **Brute-Force Resistance**: Exponential lockout delays after repeated failed explicit attempts plus rate-limiting on the stealth trigger.

## Building from Source

### Prerequisites
- **Common**: Node.js 20+, Rust toolchain (`stable`)
- **Windows**: Microsoft Edge WebView2 Runtime
- **Linux (Debian / Ubuntu)**:
  ```bash
  sudo apt-get update
  sudo apt-get install -y libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf
