import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import type {
  AppPreferences,
  P2pSnapshot,
  PublicStore,
  SignalPollResult,
  StickyNote,
  UpdateCheckResult,
  VaultManifest,
  VaultStatus,
} from "./types";

export const api = {
  isUninstallGateMode: () => invoke<boolean>("is_uninstall_gate_mode"),
  getPublicStore: () => invoke<PublicStore>("get_public_store"),
  savePublicNotes: (notes: StickyNote[]) => invoke<void>("save_public_notes", { notes }),
  savePreferences: (preferences: AppPreferences) =>
    invoke<void>("save_preferences", { preferences }),
  getVaultStatus: () => invoke<VaultStatus>("get_vault_status"),
  generateRecoveryKey: () => invoke<string>("generate_recovery_key"),
  completeOnboarding: (recoveryKey: string, language: string) =>
    invoke<PublicStore>("complete_onboarding", { recoveryKey, language }),
  setupVault: (passphrase: string) => invoke<VaultStatus>("setup_vault", { passphrase }),
  tryUnlockVault: (passphrase: string) =>
    invoke<boolean>("try_unlock_vault", { passphrase }),
  stealthTryUnlock: (candidate: string) =>
    invoke<boolean>("stealth_try_unlock", { candidate }),
  lockVault: () => invoke<VaultStatus>("lock_vault"),
  touchVaultActivity: () => invoke<void>("touch_vault_activity"),
  changePassphrase: (currentPassphrase: string, newPassphrase: string) =>
    invoke<void>("change_passphrase", { currentPassphrase, newPassphrase }),
  getVaultManifest: () => invoke<VaultManifest>("get_vault_manifest"),
  saveVaultNotes: (notes: StickyNote[]) =>
    invoke<VaultManifest>("save_vault_notes", { notes }),
  createVaultFolder: (parentId: string | null, name: string) =>
    invoke<VaultManifest>("create_vault_folder", { parentId, name }),
  renameVaultFolder: (folderId: string, name: string) =>
    invoke<VaultManifest>("rename_vault_folder", { folderId, name }),
  deleteVaultFolder: (folderId: string) =>
    invoke<VaultManifest>("delete_vault_folder", { folderId }),
  pickAuthorizedPaths: (multiple: boolean, directory = false) =>
    invoke<string[]>("pick_authorized_paths", { multiple, directory }),
  pickAuthorizedExportDir: () =>
    invoke<string | null>("pick_authorized_export_dir"),
  importVaultPaths: (paths: string[], folderId: string | null) =>
    invoke<VaultManifest>("import_vault_paths", { paths, folderId }),
  importVaultBytes: (
    name: string,
    mimeType: string,
    bytes: number[],
    folderId: string | null
  ) => invoke<VaultManifest>("import_vault_bytes", { name, mimeType, bytes, folderId }),
  deleteVaultFile: (fileId: string) =>
    invoke<VaultManifest>("delete_vault_file", { fileId }),
  exportVaultFile: (fileId: string, destDir: string) =>
    invoke<string>("export_vault_file", { fileId, destDir }),
  exportVaultFolder: (folderId: string, destDir: string) =>
    invoke<string>("export_vault_folder", { folderId, destDir }),
  verifyAndDestroyVault: (
    passphrase: string,
    confirmed: boolean,
    alsoWipePublic: boolean
  ) =>
    invoke<void>("verify_and_destroy_vault", {
      passphrase,
      confirmed,
      alsoWipePublic,
    }),
  completeUninstallGate: (allowUninstall: boolean) =>
    invoke<void>("complete_uninstall_gate", { allowUninstall }),
  minimizeWindow: () => invoke<void>("minimize_window"),
  showMainWindow: () => invoke<void>("show_main_window"),
  exitApp: () => invoke<void>("exit_app"),
  openNoteWindow: (
    noteId: string,
    isVault: boolean,
    x: number | null,
    y: number | null,
    pinned: boolean,
    desktopWidget: boolean,
    theme: string
  ) =>
    invoke<void>("open_note_window", {
      noteId,
      isVault,
      x,
      y,
      pinned,
      desktopWidget,
      theme,
    }),
  setNoteWindowPinned: (noteId: string, isVault: boolean, pinned: boolean) =>
    invoke<void>("set_note_window_pinned", { noteId, isVault, pinned }),
  setNoteWindowDesktopWidget: (
    noteId: string,
    isVault: boolean,
    desktopWidget: boolean
  ) =>
    invoke<void>("set_note_window_desktop_widget", {
      noteId,
      isVault,
      desktopWidget,
    }),
  closeNoteWindow: (noteId: string, isVault: boolean) =>
    invoke<void>("close_note_window", { noteId, isVault }),
  setNoteBackgroundMedia: (
    noteId: string,
    isVault: boolean,
    name: string,
    mimeType: string,
    bytes: number[]
  ) =>
    invoke<string>("set_note_background_media", {
      noteId,
      isVault,
      name,
      mimeType,
      bytes,
    }),
  attachPublicFiles: (noteId: string, paths: string[]) =>
    invoke<StickyNote[]>("attach_public_files", { noteId, paths }),
  removePublicAttachment: (noteId: string, attachmentId: string) =>
    invoke<StickyNote[]>("remove_public_attachment", { noteId, attachmentId }),
  exportPublicAttachment: (
    storedName: string,
    originalName: string,
    destDir: string
  ) =>
    invoke<string>("export_public_attachment", {
      storedName,
      originalName,
      destDir,
    }),
  attachVaultNoteFiles: (noteId: string, paths: string[]) =>
    invoke<VaultManifest>("attach_vault_note_files", { noteId, paths }),
  removeVaultNoteAttachment: (noteId: string, attachmentId: string) =>
    invoke<VaultManifest>("remove_vault_note_attachment", {
      noteId,
      attachmentId,
    }),
  p2pGetState: () => invoke<P2pSnapshot>("p2p_get_state"),
  p2pStartHost: (deviceName?: string, preferredPort?: number) =>
    invoke<P2pSnapshot>("p2p_start_host", { deviceName, preferredPort }),
  p2pConnect: (
    host: string,
    port: number,
    pairingCode: string,
    deviceName?: string
  ) =>
    invoke<P2pSnapshot>("p2p_connect", {
      host,
      port,
      pairingCode,
      deviceName,
    }),
  p2pDisconnect: (clearHistory: boolean) =>
    invoke<P2pSnapshot>("p2p_disconnect", { clearHistory }),
  p2pStartOnlineHost: (deviceName?: string, existingRoom?: string) =>
    invoke<P2pSnapshot>("p2p_start_online_host", { deviceName, existingRoom }),
  p2pStartOnlineConnect: (roomCode: string, deviceName?: string) =>
    invoke<P2pSnapshot>("p2p_start_online_connect", { roomCode, deviceName }),
  p2pMarkReconnecting: () => invoke<P2pSnapshot>("p2p_mark_reconnecting"),
  p2pWebrtcDropFallback: (wasHost: boolean, error: string) =>
    invoke<void>("p2p_webrtc_drop_fallback", { wasHost, error }),
  p2pDismissReconnect: () => invoke<P2pSnapshot>("p2p_dismiss_reconnect"),
  p2pDeleteConversation: (convId: string) =>
    invoke<P2pSnapshot>("p2p_delete_conversation", { convId }),
  p2pSignalPost: (roomCode: string, role: string, payloadJson: string) =>
    invoke<void>("p2p_signal_post", { roomCode, role, payloadJson }),
  p2pSignalPoll: (roomCode: string, expectedRole: string, seenIds: string[]) =>
    invoke<SignalPollResult | null>("p2p_signal_poll", {
      roomCode,
      expectedRole,
      seenIds,
    }),
  p2pWebrtcChannelOpen: (iAmHost: boolean, roomCode: string) =>
    invoke<number[]>("p2p_webrtc_channel_open", { iAmHost, roomCode }),
  p2pWebrtcRecvPacket: (packet: number[]) =>
    invoke<void>("p2p_webrtc_recv_packet", { packet }),
  p2pWebrtcClosed: () => invoke<void>("p2p_webrtc_closed"),
  p2pWebrtcSetError: (error: string) =>
    invoke<void>("p2p_webrtc_set_error", { error }),
  p2pSendChat: (text: string) => invoke<P2pSnapshot>("p2p_send_chat", { text }),
  p2pSendNote: (note: StickyNote, fromVault: boolean) =>
    invoke<P2pSnapshot>("p2p_send_note", { note, fromVault }),
  p2pSendFiles: (paths: string[]) =>
    invoke<P2pSnapshot>("p2p_send_files", { paths }),
  p2pSendVaultFile: (fileId: string) =>
    invoke<P2pSnapshot>("p2p_send_vault_file", { fileId }),
  p2pSaveToPublic: (transferId: string) =>
    invoke<StickyNote[]>("p2p_save_to_public", { transferId }),
  p2pSaveToVault: (transferId: string) =>
    invoke<VaultManifest>("p2p_save_to_vault", { transferId }),
  p2pExportFile: (transferId: string, destDir: string) =>
    invoke<string>("p2p_export_file", { transferId, destDir }),
  checkForUpdates: () => invoke<UpdateCheckResult>("check_for_updates"),
  installGithubUpdate: (downloadUrl: string) =>
    invoke<string>("install_github_update", { downloadUrl }),
};

export function vaultBlobUrl(fileId: string): string {
  // convertFileSrc handles Windows http://vault.localhost vs vault:// scheme cleanly across Tauri v2
  return convertFileSrc(`blob/${fileId}`, "vault");
}

export function pubmediaUrl(storedName: string): string {
  return convertFileSrc(`blob/${storedName}`, "pubmedia");
}

export function formatBytes(bytes: number): string {
  if (bytes === 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  const i = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const val = bytes / Math.pow(1024, i);
  return `${val >= 10 || i === 0 ? val.toFixed(0) : val.toFixed(1)} ${units[i]}`;
}
