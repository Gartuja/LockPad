import React, { useEffect, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import {
  Check,
  Copy,
  Download,
  Globe,
  Lock,
  MessageSquare,
  Paperclip,
  Send,
  ShieldCheck,
  StickyNote as StickyIcon,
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
  }, [snapshot.messages.length, activeTab]);

  useEffect(() => {
    if (snapshot.status === "connected") {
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
    // Parse "IP:PORT#PIN" format cleanly
    const match = trimmed.match(/^([^:#\s]+):(\d+)#([A-Za-z0-9-]+)$/);
    if (match) {
      setHostInput(match[1]);
      setPortInput(match[2]);
      setPinInput(match[3].toUpperCase());
      return;
    }
    setHostInput(val);
  };

  const handleStartOnlineHost = async () => {
    setError(null);
    setBusy(true);
    try {
      await startOnlineHostRoom(deviceName);
      const s = await api.p2pGetState();
      onSnapshotUpdate(s);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleJoinOnline = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    setBusy(true);
    try {
      await joinOnlineRoom(roomInput, deviceName);
      const s = await api.p2pGetState();
      onSnapshotUpdate(s);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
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

  const isConnected = snapshot.status === "connected";
  const allVaultFiles = vaultManifest
    ? [...vaultManifest.files, ...(vaultManifest.note_blobs ?? [])]
    : [];
  const pendingInCount = snapshot.transfers.filter(
    (tr) => tr.direction === "in" && tr.done && !tr.saved_to
  ).length;

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card"
        style={{ maxWidth: 480, minHeight: 460 }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-header">
          <div className="modal-title">
            <span style={{ color: isConnected ? "#10b981" : "var(--accent)", display: "inline-flex" }}>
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
                  void api.p2pDisconnect(false).then(onSnapshotUpdate);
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

        {(error || snapshot.error) && (
          <div className="alert-banner">{error || snapshot.error}</div>
        )}

        {/* Connected Banner + SAS fingerprint */}
        {isConnected && (
          <div className="success-banner" style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}>
            <span style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
              <ShieldCheck size={14} />
              <strong>{t.p2pConnectedWith} {snapshot.peer_name}</strong>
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

        {/* Not connected: Host / Join setup */}
        {!isConnected && (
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
                <div className="setting-row" style={{ flexDirection: "column", alignItems: "stretch", gap: 10 }}>
                  {!(snapshot.status === "hosting" && snapshot.mode === "online") ? (
                    <button
                      className="btn btn-primary"
                      disabled={busy}
                      onClick={handleStartOnlineHost}
                    >
                      <Globe size={14} /> {t.p2pStartOnlineHost}
                    </button>
                  ) : (
                    <>
                      <div style={{ fontSize: 12, color: "var(--vault-accent)", fontWeight: 600 }}>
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
                          <strong style={{ fontFamily: "monospace", fontSize: 19, letterSpacing: "0.1em" }}>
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
                <form onSubmit={handleJoinOnline} className="setting-row" style={{ flexDirection: "column", alignItems: "stretch", gap: 8 }}>
                  <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                    {t.p2pJoinRoomLabel}
                  </span>
                  <input
                    className="field-input"
                    style={{ fontFamily: "monospace", fontSize: 16, letterSpacing: "0.08em", textTransform: "uppercase" }}
                    placeholder={t.p2pRoomPlaceholder}
                    value={roomInput}
                    onChange={(e) => setRoomInput(e.target.value.toUpperCase())}
                  />
                  <button
                    type="submit"
                    className="btn btn-primary"
                    disabled={busy || snapshot.status === "connecting" || roomInput.trim().length < 6}
                  >
                    <Lock size={14} />
                    {snapshot.status === "connecting" ? t.p2pConnecting : t.p2pConnectBtn}
                  </button>
                </form>
              )
            ) : connTab === "host" ? (
              <div className="setting-row" style={{ flexDirection: "column", alignItems: "stretch", gap: 10 }}>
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
                    <div style={{ fontSize: 12, color: "var(--vault-accent)", fontWeight: 600 }}>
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
                      <strong style={{ fontFamily: "monospace", fontSize: 17, letterSpacing: "0.14em" }}>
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
                          <span>{ip}:{snapshot.port}#{snapshot.pairing_code}</span>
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
              <form onSubmit={handleConnect} className="setting-row" style={{ flexDirection: "column", alignItems: "stretch", gap: 8 }}>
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
                    style={{ width: 92, fontFamily: "monospace", textTransform: "uppercase" }}
                    placeholder={t.p2pPinPlaceholder}
                    value={pinInput}
                    onChange={(e) => setPinInput(e.target.value.toUpperCase())}
                  />
                </div>
                <button
                  type="submit"
                  className="btn btn-primary"
                  disabled={busy || snapshot.status === "connecting" || !hostInput.trim() || pinInput.trim().length < 4}
                >
                  <Lock size={14} />
                  {snapshot.status === "connecting" ? t.p2pConnecting : t.p2pConnectBtn}
                </button>

                <div style={{ marginTop: 4, fontSize: 11.5, color: "var(--text-muted)" }}>
                  {t.p2pLanPeers}
                </div>
                {snapshot.discovered_peers.length === 0 ? (
                  <div style={{ fontSize: 11, color: "var(--text-muted)", fontStyle: "italic" }}>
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
          </div>
        )}

        {/* Chat / Send / Inbox Tabs (usable while connected or to review/save received items after disconnect) */}
        {(isConnected || snapshot.transfers.length > 0 || snapshot.messages.length > 0) && (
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
                <Download size={13} /> {t.p2pInboxTab} {pendingInCount > 0 ? `(${pendingInCount})` : ""}
              </button>
            </div>

            {activeTab === "chat" && (
              <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                <div className="p2p-chat-box">
                  {snapshot.messages.length === 0 ? (
                    <div style={{ fontSize: 11.5, color: "var(--text-muted)", textAlign: "center", padding: 18 }}>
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
                  <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                    <form onSubmit={handleSendChat} style={{ display: "flex", gap: 6 }}>
                      <input
                        className="field-input"
                        placeholder={t.p2pChatPlaceholder}
                        value={chatText}
                        onChange={(e) => setChatText(e.target.value)}
                      />
                      <button type="submit" className="btn btn-primary" disabled={!chatText.trim()}>
                        <Send size={13} /> {t.p2pSendBtn}
                      </button>
                    </form>
                    <div style={{ display: "flex", gap: 6 }}>
                      <button
                        type="button"
                        className="btn"
                        style={{ flex: 1, fontSize: 11.5, padding: "5px 8px" }}
                        onClick={handleSendLocalFiles}
                      >
                        <Paperclip size={13} /> {t.p2pChatSendFile}
                      </button>
                      <button
                        type="button"
                        className="btn"
                        style={{ flex: 1, fontSize: 11.5, padding: "5px 8px" }}
                        onClick={() => setActiveTab("send")}
                      >
                        <StickyIcon size={13} /> {t.p2pChatSendNote}
                      </button>
                    </div>
                  </div>
                )}
              </div>
            )}

            {activeTab === "send" && isConnected && (
              <div style={{ display: "flex", flexDirection: "column", gap: 10, maxHeight: 280, overflowY: "auto" }}>
                <button className="btn btn-primary" onClick={handleSendLocalFiles}>
                  <Paperclip size={14} /> {t.p2pSendFilesBtn}
                </button>

                <div className="field-label">{t.p2pSendNormalNote}</div>
                {publicNotes.map((n) => (
                  <div key={n.id} className="setting-row" style={{ padding: "7px 10px" }}>
                    <div style={{ display: "flex", alignItems: "center", gap: 6, overflow: "hidden" }}>
                      <StickyIcon size={13} style={{ color: "var(--accent)", flexShrink: 0 }} />
                      <span style={{ fontSize: 12.5, whiteSpace: "nowrap", overflow: "hidden", textOverflow: "ellipsis" }}>
                        {n.title || t.noteTitlePlaceholder} {n.attachments?.length ? `(${n.attachments.length})` : ""}
                      </span>
                    </div>
                    <button className="btn" style={{ padding: "4px 10px", fontSize: 11.5 }} onClick={() => handleSendNote(n, false)}>
                      <Send size={12} /> {t.p2pSendBtn}
                    </button>
                  </div>
                ))}

                {vaultStatus.unlocked && vaultManifest ? (
                  <>
                    <div className="field-label" style={{ color: "var(--vault-accent)" }}>
                      {t.p2pSendVaultNote}
                    </div>
                    {vaultManifest.notes.map((n) => (
                      <div key={n.id} className="setting-row" style={{ padding: "7px 10px" }}>
                        <div style={{ display: "flex", alignItems: "center", gap: 6, overflow: "hidden" }}>
                          <ShieldCheck size={13} style={{ color: "var(--vault-accent)", flexShrink: 0 }} />
                          <span style={{ fontSize: 12.5, whiteSpace: "nowrap", overflow: "hidden", textOverflow: "ellipsis" }}>
                            {n.title || t.noteTitlePlaceholder} {n.attachments?.length ? `(${n.attachments.length})` : ""}
                          </span>
                        </div>
                        <button className="btn" style={{ padding: "4px 10px", fontSize: 11.5 }} onClick={() => handleSendNote(n, true)}>
                          <Send size={12} /> {t.p2pSendBtn}
                        </button>
                      </div>
                    ))}
                    {allVaultFiles.length > 0 && (
                      <>
                        <div className="field-label" style={{ color: "var(--vault-accent)" }}>
                          {t.p2pSendVaultFile}
                        </div>
                        {allVaultFiles.map((f) => (
                          <div key={f.id} className="setting-row" style={{ padding: "7px 10px" }}>
                            <span style={{ fontSize: 12, whiteSpace: "nowrap", overflow: "hidden", textOverflow: "ellipsis" }}>
                              {f.name} ({formatBytes(f.size_bytes)})
                            </span>
                            <button className="btn" style={{ padding: "4px 10px", fontSize: 11.5 }} onClick={() => handleSendVaultFile(f.id)}>
                              <Send size={12} /> {t.p2pSendBtn}
                            </button>
                          </div>
                        ))}
                      </>
                    )}
                  </>
                ) : (
                  <div style={{ fontSize: 11.5, color: "var(--text-muted)", fontStyle: "italic" }}>
                    {t.p2pVaultLockedHint}
                  </div>
                )}
              </div>
            )}

            {activeTab === "inbox" && (
              <div style={{ display: "flex", flexDirection: "column", gap: 8, maxHeight: 280, overflowY: "auto" }}>
                {snapshot.transfers.length === 0 ? (
                  <div style={{ fontSize: 11.5, color: "var(--text-muted)", textAlign: "center", padding: 18 }}>
                    {t.p2pNoTransfers}
                  </div>
                ) : (
                  snapshot.transfers.map((tr) => {
                    const pct =
                      tr.size_bytes > 0
                        ? Math.min(100, Math.round((tr.bytes_transferred / tr.size_bytes) * 100))
                        : 100;
                    return (
                      <div key={tr.id} className="setting-row" style={{ flexDirection: "column", alignItems: "stretch", gap: 6 }}>
                        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8 }}>
                          <strong style={{ fontSize: 12.5, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                            {tr.direction === "out" ? "↑ " : "↓ "}
                            {tr.title}
                          </strong>
                          <span style={{ fontSize: 10.5, color: tr.source_is_vault ? "var(--vault-accent)" : "var(--text-muted)" }}>
                            {tr.source_is_vault ? t.p2pFromVaultBadge : t.p2pFromNormalBadge}
                          </span>
                        </div>

                        <div style={{ fontSize: 11, color: "var(--text-muted)", display: "flex", justifyContent: "space-between" }}>
                          <span>
                            {tr.attachments.length > 0
                              ? `${tr.attachments.length} arq. • ${formatBytes(tr.size_bytes)}`
                              : tr.kind}
                          </span>
                          <span>
                            {tr.done ? (tr.direction === "out" ? t.p2pSentTag : `${pct}%`) : `${t.p2pReceiving} ${pct}%`}
                          </span>
                        </div>

                        {tr.direction === "in" && tr.done && (
                          <div style={{ display: "flex", flexWrap: "wrap", gap: 6, marginTop: 2 }}>
                            {tr.saved_to ? (
                              <span className="success-banner" style={{ padding: "4px 8px", fontSize: 11 }}>
                                ✓{" "}
                                {tr.saved_to === "vault"
                                  ? t.p2pSavedVaultTag
                                  : tr.saved_to === "public"
                                  ? t.p2pSavedNormalTag
                                  : t.p2pExportedTag}
                              </span>
                            ) : (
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
                  })
                )}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
};
