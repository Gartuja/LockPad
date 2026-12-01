import React, { useEffect, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import {
  ArrowLeft,
  Check,
  Copy,
  Download,
  Globe,
  Lock,
  MessageSquare,
  Paperclip,
  RefreshCw,
  Send,
  ShieldCheck,
  StickyNote as StickyIcon,
  Trash2,
  Wifi,
  X,
} from "lucide-react";
import { ShareSignalIcon } from "./Icons";
import { api, formatBytes } from "../api";
import { getStrings } from "../i18n";
import {
  joinOnlineRoom,
  startOnlineHostRoom,
  stopWebrtcTransport,
} from "../utils/webrtcP2p";
import type {
  Language,
  P2pSnapshot,
  P2pTransferItem,
  StickyNote,
  VaultManifest,
  VaultStatus,
} from "../types";

interface ShareModalProps {
  lang?: Language;
  snapshot: P2pSnapshot;
  publicNotes: StickyNote[];
  vaultStatus: VaultStatus;
  vaultManifest: VaultManifest | null;
  onSnapshotUpdate: (snap: P2pSnapshot) => void;
  onPublicNotesUpdated: (notes: StickyNote[]) => void;
  onVaultManifestUpdated: (manifest: VaultManifest) => void;
  onRequestUnlockVault: () => void;
  onClose: () => void;
}

export const ShareModal: React.FC<ShareModalProps> = ({
  lang,
  snapshot,
  publicNotes,
  vaultStatus,
  vaultManifest,
  onSnapshotUpdate,
  onPublicNotesUpdated,
  onVaultManifestUpdated,
  onRequestUnlockVault,
  onClose,
}) => {
  const t = getStrings(lang);
  const [transportTab, setTransportTab] = useState<"online" | "lan">(
    snapshot.mode || "online"
  );
  const [connTab, setConnTab] = useState<"host" | "join">("host");
  const [activeTab, setActiveTab] = useState<"chat" | "send" | "inbox">("chat");
  const [historyTab, setHistoryTab] = useState<"chat" | "files">("chat");
  const [selectedConvId, setSelectedConvId] = useState<string | null>(null);
  const [deviceName, setDeviceName] = useState(snapshot.device_name || "LockPad-PC");
  const [roomInput, setRoomInput] = useState("");
  const [hostInput, setHostInput] = useState("");
  const [portInput, setPortInput] = useState("47382");
  const [pinInput, setPinInput] = useState("");
  const [chatText, setChatText] = useState("");
  const [copied, setCopied] = useState(false);
  const [copiedRoom, setCopiedRoom] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const chatEndRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    chatEndRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [snapshot.messages.length, activeTab, selectedConvId, historyTab]);

  useEffect(() => {
    if (snapshot.status === "connected") {
      setSelectedConvId(null);
      setActiveTab("chat");
    }
  }, [snapshot.status]);

  useEffect(() => {
    if (snapshot.status === "hosting" || snapshot.status === "connecting") {
      setTransportTab(snapshot.mode || "online");
    }
  }, [snapshot.status, snapshot.mode]);

  const handleInvitePasteOrChange = (val: string) => {
    const trimmed = val.trim();
    const match = trimmed.match(/^([^:#\s]+):(\d+)#([A-Za-z0-9-]+)$/);
    if (match) {
      setHostInput(match[1]);
      setPortInput(match[2]);
      setPinInput(match[3].toUpperCase());
      return;
    }
    setHostInput(val);
  };

  const handleStartOnlineHost = async (existingRoom?: string) => {
    setError(null);
    setBusy(true);
    try {
      await startOnlineHostRoom(deviceName, existingRoom);
      const s = await api.p2pGetState();
      onSnapshotUpdate(s);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleJoinOnline = async (e?: React.FormEvent, overrideRoom?: string) => {
    e?.preventDefault();
    setError(null);
    setBusy(true);
    try {
      const code = (overrideRoom ?? roomInput).trim().toUpperCase();
      if (!overrideRoom) setRoomInput(code);
      await joinOnlineRoom(code, deviceName);
      const s = await api.p2pGetState();
      onSnapshotUpdate(s);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleRetrySameRoom = async () => {
    const room = snapshot.reconnect_prompt_room;
    if (!room) return;
    if (snapshot.reconnect_prompt_is_host) {
      await handleStartOnlineHost(room);
    } else {
      await handleJoinOnline(undefined, room);
    }
  };

  const handleCopyRoomCode = async () => {
    try {
      await navigator.clipboard.writeText(snapshot.pairing_code);
      setCopiedRoom(true);
      setTimeout(() => setCopiedRoom(false), 1800);
    } catch {
      // Ignore
    }
  };

  const handleStartHost = async () => {
    setError(null);
    setBusy(true);
    try {
      stopWebrtcTransport();
      const s = await api.p2pStartHost(deviceName);
      onSnapshotUpdate(s);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleConnect = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    setBusy(true);
    try {
      stopWebrtcTransport();
      const p = parseInt(portInput, 10) || 47382;
      const s = await api.p2pConnect(hostInput, p, pinInput, deviceName);
      onSnapshotUpdate(s);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleCopyInvite = async (ip: string) => {
    const invite = `${ip}:${snapshot.port}#${snapshot.pairing_code}`;
    try {
      await navigator.clipboard.writeText(invite);
      setCopied(true);
      setTimeout(() => setCopied(false), 1800);
    } catch {
      // Ignore
    }
  };

  const handleSendChat = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!chatText.trim()) return;
    setError(null);
    try {
      const s = await api.p2pSendChat(chatText);
      onSnapshotUpdate(s);
      setChatText("");
    } catch (err) {
      setError(String(err));
    }
  };

  const handleSendLocalFiles = async () => {
    setError(null);
    try {
      const sel = await open({ multiple: true });
      if (!sel) return;
      const paths = Array.isArray(sel) ? sel : [sel];
      const s = await api.p2pSendFiles(paths);
      onSnapshotUpdate(s);
      setActiveTab("inbox");
    } catch (err) {
      setError(String(err));
    }
  };

  const handleSendNote = async (note: StickyNote, fromVault: boolean) => {
    setError(null);
    try {
      const s = await api.p2pSendNote(note, fromVault);
      onSnapshotUpdate(s);
      setActiveTab("inbox");
    } catch (err) {
      setError(String(err));
    }
  };

  const handleSendVaultFile = async (fileId: string) => {
    setError(null);
    try {
      const s = await api.p2pSendVaultFile(fileId);
      onSnapshotUpdate(s);
      setActiveTab("inbox");
    } catch (err) {
      setError(String(err));
    }
  };

  const handleSavePublic = async (transferId: string) => {
    setError(null);
    try {
      const notes = await api.p2pSaveToPublic(transferId);
      onPublicNotesUpdated(notes);
    } catch (err) {
      setError(String(err));
    }
  };

  const handleSaveVault = async (transferId: string) => {
    setError(null);
    if (!vaultStatus.unlocked) {
      onRequestUnlockVault();
      return;
    }
    try {
      const manifest = await api.p2pSaveToVault(transferId);
      onVaultManifestUpdated(manifest);
    } catch (err) {
      setError(String(err));
    }
  };

  const handleExport = async (transferId: string) => {
    setError(null);
    try {
      const dir = await open({ directory: true, multiple: false });
      if (!dir || Array.isArray(dir)) return;
      await api.p2pExportFile(transferId, dir);
    } catch (err) {
      setError(String(err));
    }
  };

  const handleDeleteConversation = async (convId: string) => {
    setError(null);
    const s = await api.p2pDeleteConversation(convId);
    onSnapshotUpdate(s);
    if (selectedConvId === convId) {
      setSelectedConvId(null);
    }
  };

  const isConnected = snapshot.status === "connected";
  const isReconnecting = snapshot.status === "reconnecting";
  const isSessionView = isConnected || isReconnecting;
  const allVaultFiles = vaultManifest
    ? [...vaultManifest.files, ...(vaultManifest.note_blobs ?? [])]
    : [];
  const pendingInCount = snapshot.transfers.filter(
    (tr) => tr.direction === "in" && tr.done && !tr.saved_to
  ).length;

  const selectedSavedConv = selectedConvId
    ? snapshot.conversations.find((c) => c.id === selectedConvId) ?? null
    : null;

  const formatConvDate = (iso: string) => {
    try {
      const d = new Date(iso);
      return d.toLocaleString(undefined, {
        day: "2-digit",
        month: "2-digit",
        hour: "2-digit",
        minute: "2-digit",
      });
    } catch {
      return iso;
    }
  };

  const renderTransferList = (transfers: P2pTransferItem[]) => {
    if (transfers.length === 0) {
      return (
        <div
          style={{
            fontSize: 11.5,
            color: "var(--text-muted)",
            textAlign: "center",
            padding: 18,
          }}
        >
          {t.p2pNoTransfers}
        </div>
      );
    }
    return transfers.map((tr) => {
      const pct =
        tr.size_bytes > 0
          ? Math.min(100, Math.round((tr.bytes_transferred / tr.size_bytes) * 100))
          : 100;
      return (
        <div
          key={tr.id}
          className="setting-row"
          style={{ flexDirection: "column", alignItems: "stretch", gap: 6 }}
        >
          <div
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 8,
            }}
          >
            <strong
              style={{
                fontSize: 12.5,
                overflow: "hidden",
                textOverflow: "ellipsis",
                whiteSpace: "nowrap",
              }}
            >
              {tr.direction === "out" ? "↑ " : "↓ "}
              {tr.title}
            </strong>
            <span
              style={{
                fontSize: 10.5,
                color: tr.source_is_vault ? "var(--vault-accent)" : "var(--text-muted)",
              }}
            >
              {tr.source_is_vault ? t.p2pFromVaultBadge : t.p2pFromNormalBadge}
            </span>
          </div>

          <div
            style={{
              fontSize: 11,
              color: "var(--text-muted)",
              display: "flex",
              justifyContent: "space-between",
            }}
          >
            <span>
              {tr.attachments.length > 0
                ? `${tr.attachments.length} arq. • ${formatBytes(tr.size_bytes)}`
                : tr.kind}
            </span>
            <span>
              {tr.done
                ? tr.direction === "out"
                  ? t.p2pSentTag
                  : `${pct}%`
                : `${t.p2pReceiving} ${pct}%`}
            </span>
          </div>

          {tr.done && (tr.direction === "in" || tr.attachments.length > 0) && (
            <div style={{ display: "flex", flexWrap: "wrap", gap: 6, marginTop: 2 }}>
              {tr.saved_to ? (
                <span className="success-banner" style={{ padding: "4px 8px", fontSize: 11 }}>
                  ✓{" "}
                  {tr.saved_to === "vault_protected"
                    ? t.p2pVaultProtectedTag
                    : tr.saved_to === "vault"
                    ? t.p2pSavedVaultTag
                    : tr.saved_to === "public"
                    ? t.p2pSavedNormalTag
                    : t.p2pExportedTag}
                </span>
              ) : (
                <>
                  {tr.direction === "in" && (
                    <>
                      <button
                        className="btn"
                        style={{ padding: "5px 9px", fontSize: 11.5 }}
                        onClick={() => handleSavePublic(tr.id)}
                      >
                        <StickyIcon size={12} /> {t.p2pSaveNormal}
                      </button>
                      <button
                        className="btn btn-primary"
                        style={{ padding: "5px 9px", fontSize: 11.5 }}
                        onClick={() => handleSaveVault(tr.id)}
                      >
                        <ShieldCheck size={12} /> {t.p2pSaveVault}
                      </button>
                    </>
                  )}
                  {tr.attachments.length > 0 && (
                    <button
                      className="btn"
                      style={{ padding: "5px 9px", fontSize: 11.5 }}
                      onClick={() => handleExport(tr.id)}
                    >
                      <Download size={12} /> {t.p2pExportFolder}
                    </button>
                  )}
                </>
              )}
            </div>
          )}
        </div>
      );
    });
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card"
        style={{ maxWidth: 480, minHeight: 460 }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-header">
          <div className="modal-title">
            <span
              style={{
                color: isConnected ? "#10b981" : "var(--accent)",
                display: "inline-flex",
              }}
            >
              <ShareSignalIcon size={18} />
            </span>
            {t.p2pTitle}
          </div>
          <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
            {snapshot.status !== "idle" && (
              <button
                className="btn"
                style={{ padding: "5px 9px", fontSize: 11.5 }}
                onClick={() => {
                  stopWebrtcTransport();
                  void api.p2pDisconnect(true).then(onSnapshotUpdate);
                }}
              >
                {snapshot.status === "hosting" ? t.p2pStopHost : t.p2pDisconnect}
              </button>
            )}
            <button className="icon-btn" onClick={onClose}>
              <X size={17} />
            </button>
          </div>
        </div>

        {(error || (snapshot.error && !snapshot.reconnect_prompt_room)) && (
          <div className="alert-banner">{error || snapshot.error}</div>
        )}

        {/* Retry Prompt when an unexpected connection drop persists after auto-reconnect */}
        {!isSessionView && snapshot.reconnect_prompt_room && (
          <div
            className="setting-row"
            style={{
              flexDirection: "column",
              alignItems: "stretch",
              gap: 8,
              borderColor: "rgba(248, 113, 113, 0.45)",
              background: "rgba(239, 68, 68, 0.1)",
            }}
          >
            <div style={{ fontSize: 12.5, lineHeight: 1.45 }}>
              <strong>{t.p2pRetryTitle}</strong>{" "}
              <span style={{ fontFamily: "monospace", fontWeight: 700 }}>
                ({snapshot.reconnect_prompt_room})
              </span>
              {snapshot.error && (
                <div style={{ fontSize: 11.5, color: "var(--text-muted)", marginTop: 2 }}>
                  {snapshot.error}
                </div>
              )}
            </div>
            <div style={{ display: "flex", gap: 8 }}>
              <button
                type="button"
                className="btn btn-primary"
                style={{ flex: 1, fontSize: 12 }}
                disabled={busy}
                onClick={handleRetrySameRoom}
              >
                <RefreshCw size={13} /> {t.p2pRetryBtn}
              </button>
              <button
                type="button"
                className="btn"
                style={{ fontSize: 12 }}
                onClick={() => void api.p2pDismissReconnect().then(onSnapshotUpdate)}
              >
                {t.p2pDismissBtn}
              </button>
            </div>
          </div>
        )}

        {/* Reconnecting Banner */}
        {isReconnecting && (
          <div
            className="alert-banner"
            style={{
              borderColor: "rgba(99, 140, 255, 0.5)",
              background: "var(--accent-soft)",
              color: "var(--text-primary)",
              display: "flex",
              alignItems: "center",
              gap: 8,
            }}
          >
            <RefreshCw size={14} />
            <span>
              {t.p2pReconnecting}{" "}
              <strong style={{ fontFamily: "monospace" }}>{snapshot.pairing_code}</strong>
            </span>
          </div>
        )}

        {/* Connected Banner + SAS fingerprint */}
        {isConnected && (
          <div
            className="success-banner"
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 8,
            }}
          >
            <span style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
              <ShieldCheck size={14} />
              <strong>
                {t.p2pConnectedWith} {snapshot.peer_name}
              </strong>
            </span>
            {snapshot.sas_code && (
              <span
                style={{
                  fontFamily: "monospace",
                  fontSize: 12,
                  fontWeight: 700,
                  padding: "2px 8px",
                  borderRadius: 6,
                  background: "rgba(0,0,0,0.22)",
                }}
              >
                {t.p2pSasLabel}: {snapshot.sas_code}
              </span>
            )}
          </div>
        )}

        {/* Saved Encrypted Conversation Detail View */}
        {!isSessionView && selectedSavedConv ? (
          <div style={{ display: "flex", flexDirection: "column", gap: 10, flex: 1 }}>
            <div
              className="setting-row"
              style={{ padding: "8px 10px", justifyContent: "space-between" }}
            >
              <button
                type="button"
                className="btn"
                style={{ padding: "5px 9px", fontSize: 11.5 }}
                onClick={() => setSelectedConvId(null)}
              >
                <ArrowLeft size={13} /> {t.p2pBackBtn}
              </button>
              <div style={{ textAlign: "center", overflow: "hidden", flex: 1 }}>
                <div style={{ fontSize: 13, fontWeight: 700 }}>
                  {selectedSavedConv.peer_name}
                </div>
                <div style={{ fontSize: 10.5, color: "var(--text-muted)" }}>
                  {selectedSavedConv.last_room_code || selectedSavedConv.mode.toUpperCase()} ·{" "}
                  {formatConvDate(selectedSavedConv.updated_at)}
                </div>
              </div>
              <button
                type="button"
                className="btn btn-danger"
                style={{ padding: "5px 9px", fontSize: 11.5 }}
                title={t.p2pDeleteConv}
                onClick={() => handleDeleteConversation(selectedSavedConv.id)}
              >
                <Trash2 size={13} />
              </button>
            </div>

            <div style={{ display: "flex", gap: 6 }}>
              <button
                type="button"
                className={`btn ${historyTab === "chat" ? "btn-primary" : ""}`}
                style={{ flex: 1, padding: "6px 8px", fontSize: 12 }}
                onClick={() => setHistoryTab("chat")}
              >
                <MessageSquare size={13} /> {t.p2pChatTab} (
                {selectedSavedConv.messages.length})
              </button>
              <button
                type="button"
                className={`btn ${historyTab === "files" ? "btn-primary" : ""}`}
                style={{ flex: 1, padding: "6px 8px", fontSize: 12 }}
                onClick={() => setHistoryTab("files")}
              >
                <Download size={13} /> {t.p2pHistoryFilesTab} (
                {selectedSavedConv.transfers.length})
              </button>
            </div>

            {historyTab === "chat" ? (
              <div className="p2p-chat-box" style={{ height: 260 }}>
                {selectedSavedConv.messages.length === 0 ? (
                  <div
                    style={{
                      fontSize: 11.5,
                      color: "var(--text-muted)",
                      textAlign: "center",
                      padding: 18,
                    }}
                  >
                    {t.p2pEmptyChat}
                  </div>
                ) : (
                  selectedSavedConv.messages.map((m) => (
                    <div
                      key={m.id}
                      className={`p2p-msg ${m.from_self ? "self" : "peer"}`}
                    >
                      <div className="p2p-msg-meta">{m.sender}</div>
                      <div>{m.text}</div>
                    </div>
                  ))
                )}
              </div>
            ) : (
              <div
                style={{
                  display: "flex",
                  flexDirection: "column",
                  gap: 8,
                  maxHeight: 260,
                  overflowY: "auto",
                }}
              >
                {renderTransferList(selectedSavedConv.transfers)}
              </div>
            )}
          </div>
        ) : !isSessionView ? (
          /* Main Setup Screen + Saved Encrypted Conversations List */
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <div className="field-group">
              <label className="field-label">{t.p2pDeviceName}</label>
              <input
                className="field-input"
                value={deviceName}
                onChange={(e) => setDeviceName(e.target.value)}
                maxLength={32}
              />
            </div>

            <div style={{ display: "flex", gap: 6 }}>
              <button
                type="button"
                className={`btn ${transportTab === "online" ? "btn-primary" : ""}`}
                style={{ flex: 1, fontSize: 12, padding: "7px 8px" }}
                onClick={() => setTransportTab("online")}
              >
                <Globe size={13} /> {t.p2pOnlineModeTab}
              </button>
              <button
                type="button"
                className={`btn ${transportTab === "lan" ? "btn-primary" : ""}`}
                style={{ flex: 1, fontSize: 12, padding: "7px 8px" }}
                onClick={() => setTransportTab("lan")}
              >
                <Wifi size={13} /> {t.p2pLanModeTab}
              </button>
            </div>

            <div style={{ display: "flex", gap: 6 }}>
              <button
                type="button"
                className={`btn ${connTab === "host" ? "btn-primary" : ""}`}
                style={{ flex: 1 }}
                onClick={() => setConnTab("host")}
              >
                {t.p2pHostTab}
              </button>
              <button
                type="button"
                className={`btn ${connTab === "join" ? "btn-primary" : ""}`}
                style={{ flex: 1 }}
                onClick={() => setConnTab("join")}
              >
                {t.p2pJoinTab}
              </button>
            </div>

            {transportTab === "online" ? (
              connTab === "host" ? (
                <div
                  className="setting-row"
                  style={{ flexDirection: "column", alignItems: "stretch", gap: 10 }}
                >
                  {!(snapshot.status === "hosting" && snapshot.mode === "online") ? (
                    <button
                      className="btn btn-primary"
                      disabled={busy}
                      onClick={() => handleStartOnlineHost()}
                    >
                      <Globe size={14} /> {t.p2pStartOnlineHost}
                    </button>
                  ) : (
                    <>
                      <div
                        style={{
                          fontSize: 12,
                          color: "var(--vault-accent)",
                          fontWeight: 600,
                        }}
                      >
                        ● {t.p2pWaitingOnlinePeer}
                      </div>
                      <div
                        style={{
                          display: "flex",
                          alignItems: "center",
                          justifyContent: "space-between",
                          gap: 8,
                          padding: "10px 12px",
                          borderRadius: 10,
                          background: "var(--input-bg)",
                          border: "1px solid var(--card-border)",
                        }}
                      >
                        <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
                          <span style={{ fontSize: 11, color: "var(--text-muted)" }}>
                            {t.p2pRoomCodeLabel}:
                          </span>
                          <strong
                            style={{
                              fontFamily: "monospace",
                              fontSize: 19,
                              letterSpacing: "0.1em",
                            }}
                          >
                            {snapshot.pairing_code}
                          </strong>
                        </div>
                        <button
                          type="button"
                          className="btn btn-primary"
                          style={{ padding: "6px 12px", fontSize: 12 }}
                          onClick={handleCopyRoomCode}
                        >
                          {copiedRoom ? <Check size={13} /> : <Copy size={13} />}
                          {copiedRoom ? t.p2pRoomCodeCopied : t.p2pCopyRoomCode}
                        </button>
                      </div>
                    </>
                  )}
                </div>
              ) : (
                <form
                  onSubmit={(e) => handleJoinOnline(e)}
                  className="setting-row"
                  style={{ flexDirection: "column", alignItems: "stretch", gap: 8 }}
                >
                  <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                    {t.p2pJoinRoomLabel}
                  </span>
                  <input
                    className="field-input"
                    style={{
                      fontFamily: "monospace",
                      fontSize: 16,
                      letterSpacing: "0.08em",
                      textTransform: "uppercase",
                    }}
                    placeholder={t.p2pRoomPlaceholder}
                    value={roomInput}
                    onChange={(e) => setRoomInput(e.target.value.toUpperCase())}
                  />
                  <button
                    type="submit"
                    className="btn btn-primary"
                    disabled={
                      busy ||
                      snapshot.status === "connecting" ||
                      roomInput.trim().length < 6
                    }
                  >
                    <Lock size={14} />
                    {snapshot.status === "connecting" ? t.p2pConnecting : t.p2pConnectBtn}
                  </button>
                </form>
              )
            ) : connTab === "host" ? (
              <div
                className="setting-row"
                style={{ flexDirection: "column", alignItems: "stretch", gap: 10 }}
              >
                {!(snapshot.status === "hosting" && snapshot.mode === "lan") ? (
                  <button
                    className="btn btn-primary"
                    disabled={busy}
                    onClick={handleStartHost}
                  >
                    <Wifi size={14} /> {t.p2pStartHost}
                  </button>
                ) : (
                  <>
                    <div
                      style={{
                        fontSize: 12,
                        color: "var(--vault-accent)",
                        fontWeight: 600,
                      }}
                    >
                      ● {t.p2pWaitingPeer} {snapshot.port}...
                    </div>
                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        justifyContent: "space-between",
                        padding: "8px 10px",
                        borderRadius: 8,
                        background: "var(--input-bg)",
                        border: "1px solid var(--card-border)",
                      }}
                    >
                      <span style={{ fontSize: 12, color: "var(--text-secondary)" }}>
                        {t.p2pPairingPin}:
                      </span>
                      <strong
                        style={{
                          fontFamily: "monospace",
                          fontSize: 17,
                          letterSpacing: "0.14em",
                        }}
                      >
                        {snapshot.pairing_code}
                      </strong>
                    </div>
                    <div style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                      {t.p2pLocalIps}
                    </div>
                    <div style={{ display: "flex", flexDirection: "column", gap: 5 }}>
                      {snapshot.local_ips.map((ip) => (
                        <div
                          key={ip}
                          style={{
                            display: "flex",
                            alignItems: "center",
                            justifyContent: "space-between",
                            padding: "6px 8px",
                            borderRadius: 8,
                            background: "var(--input-bg)",
                            fontSize: 12,
                            fontFamily: "monospace",
                          }}
                        >
                          <span>
                            {ip}:{snapshot.port}#{snapshot.pairing_code}
                          </span>
                          <button
                            type="button"
                            className="btn"
                            style={{ padding: "4px 8px", fontSize: 11 }}
                            onClick={() => handleCopyInvite(ip)}
                          >
                            {copied ? <Check size={12} /> : <Copy size={12} />}
                            {copied ? t.p2pInviteCopied : t.p2pCopyInvite}
                          </button>
                        </div>
                      ))}
                    </div>
                  </>
                )}
              </div>
            ) : (
              <form
                onSubmit={handleConnect}
                className="setting-row"
                style={{ flexDirection: "column", alignItems: "stretch", gap: 8 }}
              >
                <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                  {t.p2pInviteInputLabel}
                </span>
                <div style={{ display: "flex", gap: 6 }}>
                  <input
                    className="field-input"
                    style={{ flex: 2 }}
                    placeholder={t.p2pHostIpPlaceholder}
                    value={hostInput}
                    onChange={(e) => handleInvitePasteOrChange(e.target.value)}
                  />
                  <input
                    className="field-input"
                    style={{ width: 76 }}
                    placeholder={t.p2pPortPlaceholder}
                    value={portInput}
                    onChange={(e) => setPortInput(e.target.value)}
                  />
                  <input
                    className="field-input"
                    style={{
                      width: 92,
                      fontFamily: "monospace",
                      textTransform: "uppercase",
                    }}
                    placeholder={t.p2pPinPlaceholder}
                    value={pinInput}
                    onChange={(e) => setPinInput(e.target.value.toUpperCase())}
                  />
                </div>
                <button
                  type="submit"
                  className="btn btn-primary"
                  disabled={
                    busy ||
                    snapshot.status === "connecting" ||
                    !hostInput.trim() ||
                    pinInput.trim().length < 6
                  }
                >
                  <Lock size={14} />
                  {snapshot.status === "connecting" ? t.p2pConnecting : t.p2pConnectBtn}
                </button>

                <div style={{ marginTop: 4, fontSize: 11.5, color: "var(--text-muted)" }}>
                  {t.p2pLanPeers}
                </div>
                {snapshot.discovered_peers.length === 0 ? (
                  <div
                    style={{
                      fontSize: 11,
                      color: "var(--text-muted)",
                      fontStyle: "italic",
                    }}
                  >
                    {t.p2pNoLanPeers}
                  </div>
                ) : (
                  <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                    {snapshot.discovered_peers.map((p) => (
                      <button
                        key={p.id}
                        type="button"
                        className="btn"
                        style={{ justifyContent: "space-between", fontSize: 12 }}
                        onClick={() => {
                          setHostInput(p.ip);
                          setPortInput(String(p.port));
                        }}
                      >
                        <span>{p.name}</span>
                        <span style={{ fontFamily: "monospace", color: "var(--text-muted)" }}>
                          {p.ip}:{p.port}
                        </span>
                      </button>
                    ))}
                  </div>
                )}
              </form>
            )}

            {/* Saved Encrypted Conversations History */}
            <div style={{ marginTop: 4, display: "flex", flexDirection: "column", gap: 6 }}>
              <div className="field-label" style={{ display: "flex", alignItems: "center", gap: 6 }}>
                <Lock size={11} /> {t.p2pHistoryTitle}
              </div>
              {snapshot.conversations.length === 0 ? (
                <div style={{ fontSize: 11.5, color: "var(--text-muted)", fontStyle: "italic" }}>
                  {t.p2pNoHistory}
                </div>
              ) : (
                <div style={{ display: "flex", flexDirection: "column", gap: 6, maxHeight: 165, overflowY: "auto" }}>
                  {snapshot.conversations.map((conv) => (
                    <div
                      key={conv.id}
                      className="setting-row"
                      style={{
                        padding: "8px 10px",
                        cursor: "pointer",
                        gap: 8,
                      }}
                      onClick={() => {
                        setHistoryTab("chat");
                        setSelectedConvId(conv.id);
                      }}
                    >
                      <div style={{ flex: 1, minWidth: 0 }}>
                        <div style={{ fontSize: 12.5, fontWeight: 700, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                          {conv.peer_name}
                        </div>
                        <div style={{ fontSize: 11, color: "var(--text-muted)" }}>
                          {conv.messages.length} {t.p2pMsgsCount} · {conv.transfers.length}{" "}
                          {t.p2pFilesCount} · {formatConvDate(conv.updated_at)}
                        </div>
                      </div>
                      <button
                        type="button"
                        className="icon-btn danger"
                        style={{ width: 28, height: 28 }}
                        title={t.p2pDeleteConv}
                        onClick={(e) => {
                          e.stopPropagation();
                          void handleDeleteConversation(conv.id);
                        }}
                      >
                        <Trash2 size={13} />
                      </button>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </div>
        ) : (
          /* Active Connected / Reconnecting Session */
          <div style={{ display: "flex", flexDirection: "column", gap: 10, flex: 1 }}>
            <div style={{ display: "flex", gap: 6 }}>
              <button
                type="button"
                className={`btn ${activeTab === "chat" ? "btn-primary" : ""}`}
                style={{ flex: 1, padding: "6px 8px", fontSize: 12 }}
                onClick={() => setActiveTab("chat")}
              >
                <MessageSquare size={13} /> {t.p2pChatTab} ({snapshot.messages.length})
              </button>
              {isConnected && (
                <button
                  type="button"
                  className={`btn ${activeTab === "send" ? "btn-primary" : ""}`}
                  style={{ flex: 1, padding: "6px 8px", fontSize: 12 }}
                  onClick={() => setActiveTab("send")}
                >
                  <ShareSignalIcon size={14} /> {t.p2pSendTab}
                </button>
              )}
              <button
                type="button"
                className={`btn ${activeTab === "inbox" ? "btn-primary" : ""}`}
                style={{ flex: 1, padding: "6px 8px", fontSize: 12 }}
                onClick={() => setActiveTab("inbox")}
              >
                <Download size={13} /> {t.p2pInboxTab}{" "}
                {pendingInCount > 0 ? `(${pendingInCount})` : ""}
              </button>
            </div>

            {activeTab === "chat" && (
              <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                <div className="p2p-chat-box">
                  {snapshot.messages.length === 0 ? (
                    <div
                      style={{
                        fontSize: 11.5,
                        color: "var(--text-muted)",
                        textAlign: "center",
                        padding: 18,
                      }}
                    >
                      {t.p2pEmptyChat}
                    </div>
                  ) : (
                    snapshot.messages.map((m) => (
                      <div
                        key={m.id}
                        className={`p2p-msg ${m.from_self ? "self" : "peer"}`}
                      >
                        <div className="p2p-msg-meta">{m.sender}</div>
                        <div>{m.text}</div>
                      </div>
                    ))
                  )}
                  <div ref={chatEndRef} />
                </div>
                {isConnected && (
                  <form onSubmit={handleSendChat} style={{ display: "flex", gap: 6 }}>
                    <input
                      className="field-input"
                      placeholder={t.p2pChatPlaceholder}
                      value={chatText}
                      onChange={(e) => setChatText(e.target.value)}
                    />
                    <button
                      type="submit"
                      className="btn btn-primary"
                      disabled={!chatText.trim()}
                    >
                      <Send size={13} /> {t.p2pSendBtn}
                    </button>
                  </form>
                )}
              </div>
            )}

            {activeTab === "send" && isConnected && (
              <div
                style={{
                  display: "flex",
                  flexDirection: "column",
                  gap: 10,
                  maxHeight: 280,
                  overflowY: "auto",
                }}
              >
                <button className="btn btn-primary" onClick={handleSendLocalFiles}>
                  <Paperclip size={14} /> {t.p2pSendFilesBtn}
                </button>

                <div className="field-label">{t.p2pSendNormalNote}</div>
                {publicNotes.map((n) => (
                  <div key={n.id} className="setting-row" style={{ padding: "7px 10px" }}>
                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        gap: 6,
                        overflow: "hidden",
                      }}
                    >
                      <StickyIcon
                        size={13}
                        style={{ color: "var(--accent)", flexShrink: 0 }}
                      />
                      <span
                        style={{
                          fontSize: 12.5,
                          whiteSpace: "nowrap",
                          overflow: "hidden",
                          textOverflow: "ellipsis",
                        }}
                      >
                        {n.title || t.noteTitlePlaceholder}{" "}
                        {n.attachments?.length ? `(${n.attachments.length})` : ""}
                      </span>
                    </div>
                    <button
                      className="btn"
                      style={{ padding: "4px 10px", fontSize: 11.5 }}
                      onClick={() => handleSendNote(n, false)}
                    >
                      <Send size={12} /> {t.p2pSendBtn}
                    </button>
                  </div>
                ))}

                {vaultStatus.unlocked && vaultManifest ? (
                  <>
                    <div
                      className="field-label"
                      style={{ color: "var(--vault-accent)" }}
                    >
                      {t.p2pSendVaultNote}
                    </div>
                    {vaultManifest.notes.map((n) => (
                      <div key={n.id} className="setting-row" style={{ padding: "7px 10px" }}>
                        <div
                          style={{
                            display: "flex",
                            alignItems: "center",
                            gap: 6,
                            overflow: "hidden",
                          }}
                        >
                          <ShieldCheck
                            size={13}
                            style={{ color: "var(--vault-accent)", flexShrink: 0 }}
                          />
                          <span
                            style={{
                              fontSize: 12.5,
                              whiteSpace: "nowrap",
                              overflow: "hidden",
                              textOverflow: "ellipsis",
                            }}
                          >
                            {n.title || t.noteTitlePlaceholder}{" "}
                            {n.attachments?.length ? `(${n.attachments.length})` : ""}
                          </span>
                        </div>
                        <button
                          className="btn"
                          style={{ padding: "4px 10px", fontSize: 11.5 }}
                          onClick={() => handleSendNote(n, true)}
                        >
                          <Send size={12} /> {t.p2pSendBtn}
                        </button>
                      </div>
                    ))}
                    {allVaultFiles.length > 0 && (
                      <>
                        <div
                          className="field-label"
                          style={{ color: "var(--vault-accent)" }}
                        >
                          {t.p2pSendVaultFile}
                        </div>
                        {allVaultFiles.map((f) => (
                          <div key={f.id} className="setting-row" style={{ padding: "7px 10px" }}>
                            <span
                              style={{
                                fontSize: 12,
                                whiteSpace: "nowrap",
                                overflow: "hidden",
                                textOverflow: "ellipsis",
                              }}
                            >
                              {f.name} ({formatBytes(f.size_bytes)})
                            </span>
                            <button
                              className="btn"
                              style={{ padding: "4px 10px", fontSize: 11.5 }}
                              onClick={() => handleSendVaultFile(f.id)}
                            >
                              <Send size={12} /> {t.p2pSendBtn}
                            </button>
                          </div>
                        ))}
                      </>
                    )}
                  </>
                ) : (
                  <div
                    style={{
                      fontSize: 11.5,
                      color: "var(--text-muted)",
                      fontStyle: "italic",
                    }}
                  >
                    {t.p2pVaultLockedHint}
                  </div>
                )}
              </div>
            )}

            {activeTab === "inbox" && (
              <div
                style={{
                  display: "flex",
                  flexDirection: "column",
                  gap: 8,
                  maxHeight: 280,
                  overflowY: "auto",
                }}
              >
                {renderTransferList(snapshot.transfers)}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
};
