import { t as tr, subscribeLanguage } from "../i18n.ts";
import { useEffect, useState, type ReactNode } from "react";
import { invoke } from "../bridge";
import { formatBytes } from "../format";
import type { StorageStats } from "../types";
import Icon, { type IconName } from "./Icon";

export function kindIcon(kind: string): IconName {
  switch (kind) {
    case "photo":
      return "image";
    case "video":
      return "video";
    case "video_note":
      return "circle-play";
    case "voice":
      return "mic";
    case "audio":
      return "music";
    default:
      return "file";
  }
}

function makeMEDIA_TYPES(): { kind: string; label: string }[] { return [
  { kind: "photo", label: tr("App2") },
  { kind: "video", label: tr("App3") },
  { kind: "video_note", label: tr("StorageSettings1411") },
  { kind: "voice", label: tr("ChatInfoModal253") },
  { kind: "file", label: tr("ChatInfoModal252") },
]; }
let MEDIA_TYPES: { kind: string; label: string }[] = makeMEDIA_TYPES();
subscribeLanguage(() => { MEDIA_TYPES = makeMEDIA_TYPES(); });

export default function StorageSettings({
  stats,
  onClearFiltered,
  onClearAll,
  children,
  cleanup = false,
  onCleanup,
}: {
  stats: StorageStats | null;
  onClearFiltered: (chatId: string | null, types: string[], includeProtected: boolean) => Promise<void>;
  onClearAll: () => Promise<void>;
  children?: ReactNode;
  cleanup?: boolean;
  onCleanup?: () => void;
}) {
  const total = stats?.total_bytes ?? 0;
  const limit = stats?.limit_bytes ?? 1;
  const percent = Math.min(100, Math.round((total / Math.max(1, limit)) * 100));
  const protectedBytes = stats?.protected_bytes ?? 0;
  const protectedCount = stats?.protected_count ?? 0;
  const savedBytes = stats?.saved_bytes ?? 0;
  // Сегменты шкалы считаются от лимита, поэтому сумма всегда ≤ 100%.
  const segments = (stats?.by_kind ?? []).filter((kind) => kind.bytes > 0);

  const [selectedTypes, setSelectedTypes] = useState<string[]>(MEDIA_TYPES.map((type) => type.kind));
  const [chatScope, setChatScope] = useState<string>("");
  const [includeProtected, setIncludeProtected] = useState(false);
  const [busy, setBusy] = useState(false);

  const [autoSteps, setAutoSteps] = useState<number[]>([]);
  const [autoBytes, setAutoBytes] = useState(0);

  useEffect(() => {
    void invoke<number[]>("auto_download_options")
      .then(setAutoSteps)
      .catch(() => undefined);
    void invoke<number>("auto_download_max_bytes")
      .then(setAutoBytes)
      .catch(() => undefined);
  }, []);

  const toggleType = (kind: string) => {
    setSelectedTypes((current) =>
      current.includes(kind) ? current.filter((item) => item !== kind) : [...current, kind],
    );
  };

  const setAutoDownload = async (bytes: number) => {
    try {
      setAutoBytes(await invoke<number>("set_auto_download_max_bytes", { bytes }));
    } catch {
      /* the stored value is still the previous one */
    }
  };

  const runFiltered = async () => {
    setBusy(true);
    try {
      await onClearFiltered(
        chatScope || null,
        selectedTypes.length === MEDIA_TYPES.length ? [] : selectedTypes,
        includeProtected,
      );
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="card storage-settings-card">
      {!cleanup && (
        <>
          <div className="usage-line">
            <span className="usage-value">{formatBytes(total)}</span>
            <span className="muted"> / {formatBytes(limit)}</span>
          </div>
          {total > limit && (
            <div className="over-limit small">
              {tr("StorageSettings1412")} {formatBytes(total - limit)}{tr("StorageSettings1413")}
            </div>
          )}
          <div className="storage-bar" role="img" aria-label={tr("StorageSettings1414", { v0: percent })}>
            {segments.map((kind) => (
              <span
                key={kind.kind}
                className={`storage-seg kind-${kind.kind}`}
                style={{ width: `${Math.max(0, (kind.bytes / Math.max(1, limit)) * 100)}%` }}
                title={`${kind.label}: ${formatBytes(kind.bytes)}`}
              />
            ))}
          </div>
          <div className="storage-legend">
            {MEDIA_TYPES.map((type) => (
              <span className="storage-legend-item" key={type.kind}>
                <span className={`storage-legend-dot kind-${type.kind}`} />
                {type.label}
              </span>
            ))}
          </div>
          <div className="muted small">
            {stats?.live_count ?? 0} {tr("StorageSettings1415")} {stats?.evicted_count ?? 0} {tr("StorageSettings1416")} {percent}%
          </div>
          <div className="muted small protected-line">
            <Icon name="shield" size={14} /> {tr("StorageSettings1417")} {formatBytes(protectedBytes)}
            {protectedCount > 0 ? ` (${protectedCount})` : ""}
          </div>
          {savedBytes > 0 && (
            <div className="muted small dedup-line">
              <Icon name="archive" size={14} /> {tr("StorageSettings1418")} {formatBytes(savedBytes)}
            </div>
          )}

          <div className="breakdown">
            {(stats?.by_kind ?? []).length === 0 && <div className="muted small">{tr("StorageSettings1419")}</div>}
            {(stats?.by_kind ?? []).map((kind) => (
              <div className="breakdown-row" key={kind.kind}>
                <span className="kind-label">
                  <span className={`icon-badge kind-${kind.kind}`}>
                    <Icon name={kindIcon(kind.kind)} size={14} />
                  </span>
                  {kind.label}
                </span>
                <span className="muted small">{kind.count} {tr("StorageSettings1420")}</span>
                <span>{formatBytes(kind.bytes)}</span>
              </div>
            ))}
          </div>

          {children}
          <div className="setting-title">{tr("StorageSettings1421")}</div>
          <p className="muted small">
            {tr("StorageSettings1422")}
          </p>
          <select value={autoBytes} onChange={(event) => void setAutoDownload(Number(event.target.value))}>
            {(autoSteps.length ? autoSteps : [0, 2, 5, 10, 25].map((mb) => mb * 1024 * 1024)).map((bytes) => (
              <option key={bytes} value={bytes}>
                {bytes === 0 ? tr("StorageSettings1423") : tr("PerkSettings863", { v0: formatBytes(bytes) })}
              </option>
            ))}
          </select>

          <button type="button" className="settings-link" onClick={onCleanup}>
            <Icon name="eraser" size={18} />
            <span>{tr("StorageSettings1424")}</span>
            <Icon name="chevron-right" size={16} />
          </button>
        </>
      )}
      {cleanup && (
        <>
          <div className="muted small">{tr("StorageSettings1425")}</div>
          <div className="type-checks">
            {MEDIA_TYPES.map((type) => {
              const usage = stats?.by_kind.find((item) => item.kind === type.kind);
              return (
                <label className="check-row" key={type.kind}>
                  <input
                    type="checkbox"
                    checked={selectedTypes.includes(type.kind)}
                    onChange={() => toggleType(type.kind)}
                  />
                  <span className="kind-mini">
                    <span className={`icon-badge kind-${type.kind}`}>
                      <Icon name={kindIcon(type.kind)} size={12} />
                    </span>
                    {type.label}
                  </span>
                  <span className="muted small">{formatBytes(usage?.bytes ?? 0)}</span>
                </label>
              );
            })}
          </div>
          <label className="field">
            <span className="muted small">{tr("StorageSettings1426")}</span>
            <select value={chatScope} onChange={(event) => setChatScope(event.target.value)}>
              <option value="">{tr("StorageSettings1427")}</option>
              {(stats?.by_chat ?? []).map((chat) => (
                <option key={chat.chat_id} value={chat.chat_id}>
                  {chat.title} — {formatBytes(chat.bytes)}
                </option>
              ))}
            </select>
          </label>

          <label className="check-row">
            <input
              type="checkbox"
              checked={includeProtected}
              disabled={protectedCount === 0}
              onChange={(event) => setIncludeProtected(event.target.checked)}
            />
            <span>{tr("StorageSettings1428")}</span>
          </label>

          <div className="row-actions">
            <button
              type="button"
              className="danger"
              disabled={busy || selectedTypes.length === 0}
              onClick={() => void runFiltered()}
            >
              {busy ? tr("StorageSettings1429") : tr("StorageSettings1430")}
            </button>
            <button
              type="button"
              className="ghost"
              disabled={busy}
              onClick={() => {
                if (window.confirm(tr("StorageSettings1431"))) {
                  void onClearAll();
                }
              }}
            >
              {tr("StorageSettings1432")}
            </button>
          </div>
        </>
      )}
    </div>
  );
}
