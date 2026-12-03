export interface ChecklistItem {
  id: string;
  text: string;
  checked: boolean;
  bold?: boolean;
  italic?: boolean;
  strike?: boolean;
  underline?: boolean;
}

export type NoteColor =
  | "indigo"
  | "sky"
  | "emerald"
  | "amber"
  | "rose"
  | "violet"
  | "teal"
  | "orange"
  | "pink"
  | "slate";

export interface NoteAttachment {
  id: string;
  name: string;
  mime_type: string;
  kind: VaultFileKind;
  size_bytes: number;
  stored_name: string;
}

export interface StickyNote {
  id: string;
  title: string;
  content: string;
  color: NoteColor;
  background_image?: string | null;
  font_size?: number | null;
  font_family?: string | null;
  attachments?: NoteAttachment[];
  desktop_widget?: boolean;
  is_checklist: boolean;
  checklist: ChecklistItem[];
  pinned: boolean;
  created_at: string;
  updated_at: string;
}

export type Language = "pt" | "en" | "es";

export interface AppPreferences {
  theme: "dark" | "light";
  language?: Language;
  always_on_top: boolean;
  auto_lock_seconds: number;
  screen_protect: boolean;
  stealth_trigger_enabled: boolean;
  protect_public_notes_on_wipe: boolean;
  onboarding_completed?: boolean;
  launch_on_startup?: boolean;
}

export interface PublicStore {
  notes: StickyNote[];
  preferences: AppPreferences;
}

export interface VaultFolder {
  id: string;
  parent_id: string | null;
  name: string;
  created_at: string;
}

export type VaultFileKind = "image" | "video" | "audio" | "document" | "other";

export interface VaultFile {
  id: string;
  folder_id: string | null;
  name: string;
  mime_type: string;
  kind: VaultFileKind;
  size_bytes: number;
  blob_id: string;
  chunk_size: number;
  nonce_prefix: string;
  created_at: string;
}

export interface VaultManifest {
  notes: StickyNote[];
  folders: VaultFolder[];
  files: VaultFile[];
  note_blobs?: VaultFile[];
}

export interface VaultStatus {
  exists: boolean;
  unlocked: boolean;
  failed_attempts: number;
  lockout_remaining_secs: number;
  screen_protect_active: boolean;
  note_count: number | null;
  file_count: number | null;
  folder_count: number | null;
}

export interface UpdateCheckResult {
  current_version: string;
  latest_version: string;
  update_available: boolean;
  release_url: string;
  download_url: string | null;
  asset_name: string | null;
  notes: string;
}

export interface P2pChatMessage {
  id: string;
  sender: string;
  from_self: boolean;
  text: string;
  timestamp: string;
}

export interface P2pAttachmentInfo {
  id: string;
  name: string;
  mime_type: string;
  kind: string;
  size_bytes: number;
}

export interface P2pTransferItem {
  id: string;
  direction: "in" | "out";
  kind: "note" | "file";
  title: string;
  note_content: string;
  color: string;
  is_checklist: boolean;
  checklist: ChecklistItem[];
  attachments: P2pAttachmentInfo[];
  size_bytes: number;
  bytes_transferred: number;
  done: boolean;
  source_is_vault: boolean;
  saved_to: "public" | "vault" | "exported" | "vault_protected" | null;
}

export interface DiscoveredPeer {
  id: string;
  name: string;
  ip: string;
  port: number;
}

export interface SavedP2pConversation {
  id: string;
  peer_name: string;
  last_room_code: string;
  mode: "online" | "lan";
  created_at: string;
  updated_at: string;
  messages: P2pChatMessage[];
  transfers: P2pTransferItem[];
}

export interface P2pSnapshot {
  status: "idle" | "hosting" | "connecting" | "reconnecting" | "connected";
  mode: "online" | "lan";
  device_name: string;
  port: number;
  local_ips: string[];
  pairing_code: string;
  peer_name: string | null;
  sas_code: string | null;
  error: string | null;
  reconnect_prompt_room: string | null;
  reconnect_prompt_is_host: boolean;
  discovered_peers: DiscoveredPeer[];
  messages: P2pChatMessage[];
  transfers: P2pTransferItem[];
  conversations: SavedP2pConversation[];
}

export interface SignalPollResult {
  id: string;
  role: string;
  payload_json: string;
}
