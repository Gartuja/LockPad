import React, { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  Check,
  Download,
  ExternalLink,
  FileText,
  Film,
  GripVertical,
  Image as ImageIcon,
  ListTodo,
  Monitor,
  Music,
  Palette,
  Paperclip,
  Pin,
  Plus,
  Trash2,
  Type,
  X,
} from "lucide-react";
import { api, formatBytes, pubmediaUrl, vaultBlobUrl } from "../api";
import { getStrings } from "../i18n";
import {
  htmlToPlainText,
  queryFormatState,
  sanitizeNoteHtml,
  stripPassphraseFromHtml,
  toggleEditorFormat,
  type FormatCmd,
} from "../utils/richText";
import type { Language, NoteAttachment, NoteColor, StickyNote } from "../types";

const NoteBackgroundLayer = React.memo(({ src }: { src: string }) => (
  <div className="note-bg-wrap">
    <img className="note-bg-media" src={src} decoding="async" alt="" />
    <div className="note-bg-scrim" />
  </div>
));

function resolveBgMediaUrl(raw?: string | null): string | null {
  if (!raw) return null;
  if (raw.startsWith("pubmedia:")) {
    return pubmediaUrl(raw.slice("pubmedia:".length));
  }
  if (raw.startsWith("vault:")) {
    return vaultBlobUrl(raw.slice("vault:".length));
  }
  return raw;
}

const FONT_OPTIONS: { id: string; label: string; css: string }[] = [
  { id: "sans", label: "Padrão (Inter / Segoe)", css: '"Inter", "Segoe UI", "Ubuntu", "Noto Sans", system-ui, sans-serif' },
  { id: "rounded", label: "Arredondada (Trebuchet)", css: '"Trebuchet MS", "Ubuntu", "DejaVu Sans", sans-serif' },
  { id: "clean", label: "Clean (Calibri / Carlito)", css: 'Calibri, Carlito, "Liberation Sans", "Segoe UI", sans-serif' },
  { id: "humanist", label: "Humanista (Verdana)", css: 'Verdana, "DejaVu Sans", Geneva, sans-serif' },
  { id: "compact", label: "Compacta (Tahoma)", css: 'Tahoma, "Liberation Sans", Geneva, sans-serif' },
  { id: "geometric", label: "Geométrica (Century)", css: '"Century Gothic", "URW Gothic", Futura, sans-serif' },
  { id: "serif", label: "Clássica (Georgia)", css: 'Georgia, "Liberation Serif", "Times New Roman", serif' },
  { id: "editorial", label: "Editorial (Cambria)", css: 'Cambria, Caladea, Georgia, serif' },
  { id: "elegant", label: "Elegante (Palatino)", css: '"Palatino Linotype", "Book Antiqua", "URW Bookman", serif' },
  { id: "times", label: "Tradicional (Times)", css: '"Times New Roman", "Liberation Serif", Times, serif' },
  { id: "mono", label: "Código (Consolas)", css: '"Cascadia Code", Consolas, "JetBrains Mono", "DejaVu Sans Mono", monospace' },
  { id: "courier", label: "Técnica (Courier)", css: '"Courier New", "Liberation Mono", Courier, monospace' },
  { id: "lucida", label: "Terminal (Lucida)", css: '"Lucida Console", "Ubuntu Mono", Monaco, monospace' },
  { id: "script", label: "Manuscrita (Script)", css: '"Segoe Script", "Comic Sans MS", "URW Chancery L", cursive' },
  { id: "impact", label: "Destaque (Impact)", css: 'Impact, "Arial Black", "Liberation Sans", sans-serif' },
];

const COLORS: { id: NoteColor; hex: string }[] = [
  { id: "indigo", hex: "#638cff" },
  { id: "sky", hex: "#0ea5e9" },
  { id: "teal", hex: "#14b8a6" },
  { id: "emerald", hex: "#10b981" },
  { id: "amber", hex: "#f59e0b" },
  { id: "orange", hex: "#f97316" },
  { id: "rose", hex: "#f43f5e" },
  { id: "pink", hex: "#ec4899" },
  { id: "violet", hex: "#8b5cf6" },
  { id: "slate", hex: "#64748b" },
];

interface NoteCardProps {
  note: StickyNote;
  lang?: Language;
  focused: boolean;
  onFocus: () => void;
  onChange: (updated: StickyNote) => void;
  onDelete: (id: string) => void;
  onTogglePin?: (note: StickyNote) => void;
  onToggleDesktopWidget?: (note: StickyNote) => void;
  onAttachFiles?: (noteId: string) => void;
  onRemoveAttachment?: (noteId: string, attachmentId: string) => void;
  onExportAttachment?: (att: NoteAttachment) => void;
  onPopout?: (note: StickyNote, screenX?: number, screenY?: number) => void;
  onClosePopout?: () => void;
  isPopout?: boolean;
  isVault?: boolean;
  onStealthCandidate?: (
    candidates: string[],
    onMatchedCleanup: (matchedPhrase: string) => StickyNote
  ) => void;
}

export const NoteCard: React.FC<NoteCardProps> = ({
  note,
  lang,
  focused,
  onFocus,
  onChange,
  onDelete,
  onTogglePin,
  onToggleDesktopWidget,
  onAttachFiles,
  onRemoveAttachment,
  onExportAttachment,
  onPopout,
  onClosePopout,
  isPopout,
  isVault,
  onStealthCandidate,
}) => {
  const noteRef = useRef<StickyNote>(note);
  noteRef.current = note;
  const attUrl = (att: NoteAttachment) =>
    isVault ? vaultBlobUrl(att.id) : pubmediaUrl(att.stored_name);
  const editorRef = useRef<HTMLDivElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const fontBtnRef = useRef<HTMLButtonElement | null>(null);
  const debounceRef = useRef<number | null>(null);
  const lastSavedHtmlRef = useRef<string>(sanitizeNoteHtml(note.content));
  const lastDomHtmlRef = useRef<string>("");
  const [draggingOut, setDraggingOut] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [mediaMenuOpen, setMediaMenuOpen] = useState(false);
  const [fontSizeOpen, setFontSizeOpen] = useState(false);
  const [fontFamilyOpen, setFontFamilyOpen] = useState(false);
  const [previewAtt, setPreviewAtt] = useState<NoteAttachment | null>(null);
  const [activeFormats, setActiveFormats] = useState({
    bold: false,
    italic: false,
    strikeThrough: false,
    underline: false,
  });
  const [focusedChecklistIdx, setFocusedChecklistIdx] = useState<number>(0);
  const [fontMenuPos, setFontMenuPos] = useState<{ top: number; left: number }>({
    top: 40,
    left: 40,
  });

  const t = getStrings(lang);
  const activeFontSize = Math.min(26, Math.max(11, note.font_size ?? 13));
  const activeFontCss =
    FONT_OPTIONS.find((f) => f.id === (note.font_family ?? "sans"))?.css ??
    FONT_OPTIONS[0].css;

  const refreshActiveFormats = () => {
    const el = editorRef.current;
    setActiveFormats({
      bold: queryFormatState(el, "bold"),
      italic: queryFormatState(el, "italic"),
      strikeThrough: queryFormatState(el, "strikeThrough"),
      underline: queryFormatState(el, "underline"),
    });
  };

  useEffect(() => {
    const el = editorRef.current;
    if (!el || note.is_checklist) return;
    if (document.activeElement === el) return;
    const sanitized = sanitizeNoteHtml(note.content);
    if (sanitized !== lastDomHtmlRef.current) {
      el.innerHTML = sanitized;
      lastDomHtmlRef.current = sanitized;
    }
  }, [note.id, note.content, note.is_checklist]);

  useEffect(() => {
    return () => {
      if (debounceRef.current) window.clearTimeout(debounceRef.current);
    };
  }, []);

  const triggerStealthCheck = (plainText: string) => {
    if (!onStealthCandidate) return;
    const trimmed = plainText.trim();
    if (trimmed.length < 4) return;
    const lines = plainText.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
    const lastLine = lines.length > 0 ? lines[lines.length - 1] : "";
    const candidates = Array.from(
      new Set([lastLine, trimmed].filter((c) => c.length >= 4))
    );
    if (candidates.length === 0) return;

    const cleanup = (matchedPhrase: string): StickyNote => {
      if (debounceRef.current) {
        window.clearTimeout(debounceRef.current);
        debounceRef.current = null;
      }
      const cleanedHtml = stripPassphraseFromHtml(
        noteRef.current.content,
        matchedPhrase
      );
      lastDomHtmlRef.current = cleanedHtml;
      lastSavedHtmlRef.current = cleanedHtml;
      if (editorRef.current) {
        editorRef.current.innerHTML = cleanedHtml;
        editorRef.current.blur();
      }
      const cleanedNote: StickyNote = {
        ...noteRef.current,
        content: cleanedHtml,
        updated_at: new Date().toISOString(),
      };
      onChange(cleanedNote);
      return cleanedNote;
    };

    onStealthCandidate(candidates, cleanup);
  };

  const commitEditorHtml = (rawHtml: string, plainText: string) => {
    const cleanHtml = sanitizeNoteHtml(rawHtml);
    lastDomHtmlRef.current = cleanHtml;

    onChange({
      ...note,
      content: cleanHtml,
      updated_at: new Date().toISOString(),
    });

    if (onStealthCandidate) {
      if (debounceRef.current) window.clearTimeout(debounceRef.current);
      debounceRef.current = window.setTimeout(() => {
        triggerStealthCheck(plainText);
      }, 650);
    } else {
      lastSavedHtmlRef.current = cleanHtml;
    }
  };

  const handleEditorInput = () => {
    const el = editorRef.current;
    if (!el) return;
    commitEditorHtml(el.innerHTML, el.innerText ?? "");
    refreshActiveFormats();
  };

  const handleEditorKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Enter" && onStealthCandidate && editorRef.current) {
      if (debounceRef.current) window.clearTimeout(debounceRef.current);
      triggerStealthCheck(editorRef.current.innerText ?? "");
    }
  };

  const handleEditorPaste = (e: React.ClipboardEvent<HTMLDivElement>) => {
    e.preventDefault();
    const plain = e.clipboardData.getData("text/plain");
    document.execCommand("insertText", false, plain);
  };

  const applyFormat = (cmd: FormatCmd) => {
    if (note.is_checklist) {
      if (note.checklist.length === 0) return;
      const idx = Math.min(Math.max(0, focusedChecklistIdx), note.checklist.length - 1);
      const cur = note.checklist[idx];
      const next = [...note.checklist];
      next[idx] = {
        ...cur,
        bold: cmd === "bold" ? !cur.bold : cur.bold,
        italic: cmd === "italic" ? !cur.italic : cur.italic,
        strike: cmd === "strikeThrough" ? !cur.strike : cur.strike,
        underline: cmd === "underline" ? !cur.underline : cur.underline,
      };
      onChange({
        ...note,
        checklist: next,
        updated_at: new Date().toISOString(),
      });
      return;
    }
    const el = editorRef.current;
    if (!el) return;
    if (document.activeElement !== el) {
      el.focus();
    }
    toggleEditorFormat(el, cmd);
    commitEditorHtml(el.innerHTML, el.innerText ?? "");
    refreshActiveFormats();
  };

  const curChecklistItem = note.is_checklist
    ? note.checklist[Math.min(Math.max(0, focusedChecklistIdx), Math.max(0, note.checklist.length - 1))]
    : undefined;
  const fmtActive = {
    bold: note.is_checklist ? !!curChecklistItem?.bold : activeFormats.bold,
    italic: note.is_checklist ? !!curChecklistItem?.italic : activeFormats.italic,
    strikeThrough: note.is_checklist ? !!curChecklistItem?.strike : activeFormats.strikeThrough,
    underline: note.is_checklist ? !!curChecklistItem?.underline : activeFormats.underline,
  };

  const toggleChecklistMode = () => {
    if (!note.is_checklist) {
      const plain = htmlToPlainText(note.content);
      const lines = plain
        .split(/\r?\n/)
        .map((l) => l.trim())
        .filter(Boolean);
      const items =
        lines.length > 0
          ? lines.map((text) => ({
              id: crypto.randomUUID(),
              text,
              checked: false,
            }))
          : [{ id: crypto.randomUUID(), text: "", checked: false }];
      onChange({
        ...note,
        is_checklist: true,
        checklist: items,
        updated_at: new Date().toISOString(),
      });
    } else {
      const text = sanitizeNoteHtml(note.checklist.map((c) => c.text).join("\n"));
      lastDomHtmlRef.current = "";
      onChange({
        ...note,
        is_checklist: false,
        content: text,
        updated_at: new Date().toISOString(),
      });
    }
  };

  const handleStartDragOut = (e: React.MouseEvent) => {
    if (!onPopout) return;
    e.preventDefault();
    setDraggingOut(true);

    const onMove = (ev: MouseEvent) => {
      const outside =
        ev.clientX < -8 ||
        ev.clientY < -8 ||
        ev.clientX > window.innerWidth + 8 ||
        ev.clientY > window.innerHeight + 8;
      if (outside) {
        cleanup();
        onPopout(note, ev.screenX - 150, ev.screenY - 24);
      }
    };

    const onUp = (ev: MouseEvent) => {
      const outside =
        ev.clientX < 0 ||
        ev.clientY < 0 ||
        ev.clientX > window.innerWidth ||
        ev.clientY > window.innerHeight;
      cleanup();
      if (outside) {
        onPopout(note, ev.screenX - 150, ev.screenY - 24);
      }
    };

    const cleanup = () => {
      setDraggingOut(false);
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };

    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  const handlePopoutMouseDown = (e: React.MouseEvent) => {
    if (!isPopout || e.button !== 0) return;
    const target = e.target as HTMLElement;
    // Allow dragging from the grip or empty header space (not buttons or inputs)
    if (target.closest("button") || target.closest("input")) return;
    e.preventDefault();
    getCurrentWindow().startDragging().catch(() => {});
  };

  const bgResolvedSrc = resolveBgMediaUrl(note.background_image);

  const handlePickBackgroundMedia = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file) return;
    if (!["image/jpeg", "image/png", "image/gif"].includes(file.type)) {
      return;
    }
    if (file.size > 24 * 1024 * 1024) {
      return;
    }
    try {
      const buf = await file.arrayBuffer();
      const bgRef = await api.setNoteBackgroundMedia(
        noteRef.current.id,
        Boolean(isVault),
        file.name,
        file.type,
        Array.from(new Uint8Array(buf))
      );
      onChange({
        ...noteRef.current,
        background_image: bgRef,
        updated_at: new Date().toISOString(),
      });
      setMediaMenuOpen(false);
    } catch {
      // Ignore if locked or unsupported
    }
  };

  return (
    <div
      className={`note-card note-color-${note.color || "indigo"} ${focused ? "focused" : ""}`}
      style={draggingOut ? { opacity: 0.72, transform: "scale(0.985)" } : undefined}
      onMouseDown={onFocus}
    >
      {bgResolvedSrc && <NoteBackgroundLayer src={bgResolvedSrc} />}
      <input
        ref={fileInputRef}
        type="file"
        accept="image/png,image/jpeg,image/gif"
        style={{ display: "none" }}
        onChange={handlePickBackgroundMedia}
      />
      <div className={`note-card-strip strip-${note.color || "indigo"}`} style={{ zIndex: 1 }} />
      <div
        className="note-header"
        onMouseDown={isPopout ? handlePopoutMouseDown : undefined}
      >
        {isPopout ? (
          <span
            className="note-drag-grip"
            title={t.dragMoveTip}
            onMouseDown={(e) => {
              e.preventDefault();
              getCurrentWindow().startDragging().catch(() => {});
            }}
          >
            <GripVertical size={15} />
          </span>
        ) : (
          onPopout && (
            <span
              className="note-drag-grip"
              title={t.dragOutTip}
              onMouseDown={handleStartDragOut}
            >
              <GripVertical size={14} />
            </span>
          )
        )}
        <input
          className="note-title-input"
          placeholder={t.noteTitlePlaceholder}
          value={note.title}
          onChange={(e) =>
            onChange({
              ...note,
              title: e.target.value,
              updated_at: new Date().toISOString(),
            })
          }
        />
        {!isPopout && onPopout && (
          <button
            className="mini-btn"
            title={t.popoutTip}
            onClick={(e) => onPopout(note, e.screenX - 150, e.screenY + 20)}
          >
            <ExternalLink size={13} />
          </button>
        )}
        <button
          className={`mini-btn ${note.pinned ? "active" : ""}`}
          title={note.pinned ? t.unpinTip : t.pinTip}
          onClick={() => {
            const nextPinned = !note.pinned;
            const nextNote = {
              ...note,
              pinned: nextPinned,
              desktop_widget: nextPinned ? false : note.desktop_widget,
              updated_at: new Date().toISOString(),
            };
            onChange(nextNote);
            if (onTogglePin) onTogglePin(nextNote);
          }}
        >
          <Pin size={13} />
        </button>
        {onToggleDesktopWidget && (
          <button
            className={`mini-btn ${note.desktop_widget ? "active" : ""}`}
            title={note.desktop_widget ? t.unwidgetTip : t.desktopWidgetTip}
            onClick={() => {
              const nextWidget = !note.desktop_widget;
              const nextNote = {
                ...note,
                desktop_widget: nextWidget,
                pinned: nextWidget ? false : note.pinned,
                updated_at: new Date().toISOString(),
              };
              onChange(nextNote);
              onToggleDesktopWidget(nextNote);
            }}
          >
            <Monitor size={13} />
          </button>
        )}
        <button
          className="mini-btn"
          title={t.deleteNoteTip}
          onClick={() => onDelete(note.id)}
        >
          <Trash2 size={13} />
        </button>
        {isPopout && onClosePopout && (
          <button
            className="mini-btn"
            title={t.closePopoutTip}
            onClick={onClosePopout}
          >
            <X size={14} />
          </button>
        )}
      </div>

      {note.is_checklist ? (
        <div className="checklist-list">
          {note.checklist.map((item, idx) => (
            <div key={item.id} className="checklist-row">
              <button
                className={`check-toggle ${item.checked ? "checked" : ""}`}
                onClick={() => {
                  const next = [...note.checklist];
                  next[idx] = { ...item, checked: !item.checked };
                  onChange({
                    ...note,
                    checklist: next,
                    updated_at: new Date().toISOString(),
                  });
                }}
              >
                {item.checked && <Check size={11} strokeWidth={3} />}
              </button>
              <input
                className={`checklist-input ${item.checked ? "checked" : ""}`}
                style={{
                  fontSize: activeFontSize,
                  fontFamily: activeFontCss,
                  fontWeight: item.bold ? 700 : 400,
                  fontStyle: item.italic ? "italic" : "normal",
                  textDecoration:
                    [
                      item.underline ? "underline" : "",
                      item.checked || item.strike ? "line-through" : "",
                    ]
                      .filter(Boolean)
                      .join(" ") || "none",
                }}
                placeholder={t.checklistItemPlaceholder}
                value={item.text}
                onFocus={() => setFocusedChecklistIdx(idx)}
                onChange={(e) => {
                  const next = [...note.checklist];
                  next[idx] = { ...item, text: e.target.value };
                  onChange({
                    ...note,
                    checklist: next,
                    updated_at: new Date().toISOString(),
                  });
                }}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    const next = [...note.checklist];
                    next.splice(idx + 1, 0, {
                      id: crypto.randomUUID(),
                      text: "",
                      checked: false,
                    });
                    onChange({
                      ...note,
                      checklist: next,
                      updated_at: new Date().toISOString(),
                    });
                  }
                }}
              />
              <button
                className="mini-btn"
                onClick={() => {
                  const next = note.checklist.filter((c) => c.id !== item.id);
                  onChange({
                    ...note,
                    checklist: next,
                    updated_at: new Date().toISOString(),
                  });
                }}
              >
                ×
              </button>
            </div>
          ))}
          <button
            className="mini-btn"
            style={{ alignSelf: "flex-start" }}
            onClick={() =>
              onChange({
                ...note,
                checklist: [
                  ...note.checklist,
                  { id: crypto.randomUUID(), text: "", checked: false },
                ],
                updated_at: new Date().toISOString(),
              })
            }
          >
            <Plus size={12} /> {t.addItem}
          </button>
        </div>
      ) : (
        <div
          ref={editorRef}
          contentEditable
          suppressContentEditableWarning
          className="note-rich-editor"
          data-placeholder={t.noteContentPlaceholder}
          style={{ fontSize: activeFontSize, fontFamily: activeFontCss }}
          onInput={handleEditorInput}
          onKeyDown={handleEditorKeyDown}
          onKeyUp={refreshActiveFormats}
          onMouseUp={refreshActiveFormats}
          onPaste={handleEditorPaste}
        />
      )}

      {note.attachments && note.attachments.length > 0 && (
        <div className="note-attachments">
          <div className="note-attachments-grid">
            {note.attachments.map((att) => {
              const src = attUrl(att);
              return (
                <div key={att.id} className="note-att-card">
                  {att.kind === "image" && (
                    <div
                      className="note-att-thumb"
                      onClick={() => setPreviewAtt(att)}
                    >
                      <img src={src} alt={att.name} loading="lazy" decoding="async" />
                    </div>
                  )}
                  {att.kind === "video" && (
                    <div
                      className="note-att-thumb"
                      style={{ position: "relative" }}
                      onClick={() => setPreviewAtt(att)}
                    >
                      <video
                        src={`${src}#t=0.1`}
                        muted
                        playsInline
                        preload="metadata"
                      />
                      <Film
                        size={14}
                        style={{
                          position: "absolute",
                          right: 4,
                          bottom: 4,
                          color: "#fff",
                          filter: "drop-shadow(0 1px 2px rgba(0,0,0,0.8))",
                        }}
                      />
                    </div>
                  )}
                  {att.kind === "audio" && (
                    <div
                      style={{
                        display: "flex",
                        flexDirection: "column",
                        gap: 4,
                        paddingTop: 2,
                      }}
                    >
                      <div
                        style={{
                          display: "flex",
                          alignItems: "center",
                          gap: 4,
                          color: "var(--accent)",
                          fontSize: 10.5,
                          cursor: "pointer",
                        }}
                        onClick={() => setPreviewAtt(att)}
                      >
                        <Music size={13} />
                        <span className="note-att-name">{att.name}</span>
                      </div>
                      <audio controls className="note-att-audio" src={src} />
                    </div>
                  )}
                  {att.kind !== "image" && att.kind !== "video" && att.kind !== "audio" && (
                    <div
                      className="note-att-thumb"
                      onClick={() => onExportAttachment?.(att)}
                      title={`${att.name} (${formatBytes(att.size_bytes)})`}
                    >
                      <FileText size={20} />
                    </div>
                  )}
                  <div className="note-att-footer">
                    <span className="note-att-name" title={att.name}>
                      {att.name}
                    </span>
                    <div style={{ display: "flex", gap: 2 }}>
                      {onExportAttachment && (
                        <button
                          className="mini-btn"
                          style={{ width: 20, height: 20 }}
                          title={t.exportAttachmentTip}
                          onClick={() => onExportAttachment(att)}
                        >
                          <Download size={11} />
                        </button>
                      )}
                      {onRemoveAttachment && (
                        <button
                          className="mini-btn"
                          style={{ width: 20, height: 20, color: "var(--danger)" }}
                          title={t.removeAttachmentTip}
                          onClick={() => onRemoveAttachment(note.id, att.id)}
                        >
                          <X size={11} />
                        </button>
                      )}
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}

      {previewAtt &&
        createPortal(
          <div className="modal-backdrop" onClick={() => setPreviewAtt(null)}>
            <div
              className="modal-card"
              style={{ maxWidth: 520 }}
              onClick={(e) => e.stopPropagation()}
            >
              <div className="modal-header">
                <div className="modal-title" style={{ fontSize: 13.5 }}>
                  {previewAtt.name}
                </div>
                <button className="icon-btn" onClick={() => setPreviewAtt(null)}>
                  <X size={16} />
                </button>
              </div>
              {previewAtt.kind === "image" && (
                <img
                  className="lightbox-media"
                  src={attUrl(previewAtt)}
                  alt={previewAtt.name}
                />
              )}
              {previewAtt.kind === "video" && (
                <video
                  className="lightbox-media"
                  src={attUrl(previewAtt)}
                  controls
                  autoPlay
                />
              )}
              {previewAtt.kind === "audio" && (
                <audio
                  style={{ width: "100%" }}
                  src={attUrl(previewAtt)}
                  controls
                  autoPlay
                />
              )}
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  fontSize: 11.5,
                  color: "var(--text-muted)",
                }}
              >
                <span>
                  {formatBytes(previewAtt.size_bytes)} • {previewAtt.mime_type}
                </span>
                {onExportAttachment && (
                  <button
                    className="btn"
                    onClick={() => onExportAttachment(previewAtt)}
                  >
                    <Download size={13} /> {t.exportBtn}
                  </button>
                )}
              </div>
            </div>
          </div>,
          document.querySelector(".app-shell, .popout-root") ?? document.body
        )}

      <div className="note-toolbar">
        <div className="note-toolbar-group">
          <button
            className={`mini-btn ${fmtActive.bold ? "active" : ""}`}
            title={t.bold}
            onMouseDown={(e) => {
              e.preventDefault();
              applyFormat("bold");
            }}
          >
            <strong>B</strong>
          </button>
          <button
            className={`mini-btn ${fmtActive.italic ? "active" : ""}`}
            title={t.italic}
            onMouseDown={(e) => {
              e.preventDefault();
              applyFormat("italic");
            }}
          >
            <em>I</em>
          </button>
          <button
            className={`mini-btn ${fmtActive.strikeThrough ? "active" : ""}`}
            title={t.strike}
            onMouseDown={(e) => {
              e.preventDefault();
              applyFormat("strikeThrough");
            }}
          >
            <s>S</s>
          </button>
          <button
            className={`mini-btn ${fmtActive.underline ? "active" : ""}`}
            title={t.underline}
            onMouseDown={(e) => {
              e.preventDefault();
              applyFormat("underline");
            }}
          >
            <u>U</u>
          </button>
          <button
            className={`mini-btn ${note.is_checklist ? "active" : ""}`}
            title={t.toggleChecklist}
            onClick={toggleChecklistMode}
          >
            <ListTodo size={13} />
          </button>
        </div>

        <div className="note-toolbar-group">
          <div className="palette-wrap">
            {fontSizeOpen && (
              <div
                className="palette-popover"
                style={{
                  display: "flex",
                  alignItems: "center",
                  gap: 6,
                  padding: "6px 8px",
                }}
              >
                <button
                  className="mini-btn"
                  title={t.decreaseFont}
                  onClick={() =>
                    onChange({
                      ...note,
                      font_size: Math.max(11, activeFontSize - 1),
                      updated_at: new Date().toISOString(),
                    })
                  }
                >
                  A-
                </button>
                <span style={{ fontSize: 11.5, fontWeight: 700, minWidth: 30, textAlign: "center" }}>
                  {activeFontSize}px
                </span>
                <button
                  className="mini-btn"
                  title={t.increaseFont}
                  onClick={() =>
                    onChange({
                      ...note,
                      font_size: Math.min(26, activeFontSize + 1),
                      updated_at: new Date().toISOString(),
                    })
                  }
                >
                  A+
                </button>
              </div>
            )}
            <button
              className={`mini-btn ${note.font_size && note.font_size !== 13 ? "active" : ""}`}
              title={t.fontSizeTip}
              onClick={() => {
                setPaletteOpen(false);
                setMediaMenuOpen(false);
                setFontFamilyOpen(false);
                setFontSizeOpen((v) => !v);
              }}
            >
              <span
                style={{
                  display: "inline-flex",
                  alignItems: "baseline",
                  lineHeight: 1,
                  fontWeight: 700,
                  fontFamily: "var(--font-sans)",
                  letterSpacing: "-0.02em",
                }}
              >
                <span style={{ fontSize: 13 }}>A</span>
                <span style={{ fontSize: 9.5 }}>A</span>
              </span>
            </button>
          </div>

          <div className="palette-wrap">
            {fontFamilyOpen &&
              createPortal(
                <>
                  <div
                    style={{ position: "fixed", inset: 0, zIndex: 9998 }}
                    onClick={() => setFontFamilyOpen(false)}
                  />
                  <div
                    className="font-portal-menu"
                    style={{ top: fontMenuPos.top, left: fontMenuPos.left }}
                  >
                    {FONT_OPTIONS.map((f) => (
                      <button
                        key={f.id}
                        className={`mini-btn ${(note.font_family ?? "sans") === f.id ? "active" : ""}`}
                        style={{
                          justifyContent: "flex-start",
                          textAlign: "left",
                          whiteSpace: "nowrap",
                          overflow: "hidden",
                          textOverflow: "ellipsis",
                          fontFamily: f.css,
                          fontSize: 12.5,
                          height: 28,
                          flexShrink: 0,
                          width: "100%",
                          padding: "0 8px",
                        }}
                        onClick={() => {
                          onChange({
                            ...note,
                            font_family: f.id,
                            updated_at: new Date().toISOString(),
                          });
                          setFontFamilyOpen(false);
                        }}
                      >
                        {f.label}
                      </button>
                    ))}
                  </div>
                </>,
                document.querySelector(".app-shell, .popout-root") ?? document.body
              )}
            <button
              ref={fontBtnRef}
              className={`mini-btn ${note.font_family && note.font_family !== "sans" ? "active" : ""}`}
              title={t.fontFamilyTip}
              onClick={() => {
                setPaletteOpen(false);
                setMediaMenuOpen(false);
                setFontSizeOpen(false);
                if (!fontFamilyOpen && fontBtnRef.current) {
                  const rect = fontBtnRef.current.getBoundingClientRect();
                  const menuW = 224;
                  const menuH = 240;
                  const left = Math.max(
                    8,
                    Math.min(window.innerWidth - menuW - 8, rect.right - menuW)
                  );
                  const openUp = rect.top > menuH + 14;
                  const top = openUp
                    ? Math.max(8, rect.top - menuH - 6)
                    : Math.min(window.innerHeight - menuH - 8, rect.bottom + 6);
                  setFontMenuPos({ top, left });
                }
                setFontFamilyOpen((v) => !v);
              }}
            >
              <Type size={13} />
            </button>
          </div>

          <div className="palette-wrap">
            {mediaMenuOpen && note.background_image && (
              <div
                className="palette-popover"
                style={{
                  display: "flex",
                  flexDirection: "column",
                  gap: 4,
                  minWidth: 138,
                  padding: 6,
                }}
              >
                <button
                  className="mini-btn"
                  style={{ justifyContent: "flex-start" }}
                  onClick={() => {
                    setMediaMenuOpen(false);
                    fileInputRef.current?.click();
                  }}
                >
                  {t.changeBgMedia}
                </button>
                <button
                  className="mini-btn"
                  style={{ justifyContent: "flex-start", color: "var(--danger)" }}
                  onClick={() => {
                    onChange({
                      ...note,
                      background_image: null,
                      updated_at: new Date().toISOString(),
                    });
                    setMediaMenuOpen(false);
                  }}
                >
                  {t.removeBgMedia}
                </button>
              </div>
            )}
            <button
              className={`mini-btn ${note.background_image ? "active" : ""}`}
              title={t.bgMediaTip}
              onClick={() => {
                setPaletteOpen(false);
                setFontSizeOpen(false);
                setFontFamilyOpen(false);
                if (note.background_image) {
                  setMediaMenuOpen((v) => !v);
                } else {
                  fileInputRef.current?.click();
                }
              }}
            >
              <ImageIcon size={14} />
            </button>
          </div>

          {onAttachFiles && (
            <button
              className="mini-btn"
              title={t.attachFileTip}
              onClick={() => onAttachFiles(note.id)}
            >
              <Paperclip size={13} />
            </button>
          )}

          <div className="palette-wrap">
            {paletteOpen && (
              <div className="palette-popover">
                {COLORS.map((c) => (
                  <button
                    key={c.id}
                    className={`color-dot ${note.color === c.id ? "selected" : ""}`}
                    style={{ backgroundColor: c.hex }}
                    title={c.id}
                    onClick={() => {
                      onChange({
                        ...note,
                        color: c.id,
                        updated_at: new Date().toISOString(),
                      });
                      setPaletteOpen(false);
                    }}
                  />
                ))}
              </div>
            )}
            <button
              className="mini-btn"
              title={t.colorTip}
              onClick={() => {
                setMediaMenuOpen(false);
                setFontSizeOpen(false);
                setFontFamilyOpen(false);
                setPaletteOpen((v) => !v);
              }}
            >
              <Palette size={14} />
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
