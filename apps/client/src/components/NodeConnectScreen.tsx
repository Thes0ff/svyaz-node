// Node selection: paste a setup link or an address, verify the signed node
// identity, then pin it. The same card is used by the login screen and by the
// «Сменить узел» action in settings.

import { useEffect, useRef, useState } from "react";
import BrandLogo from "./BrandLogo";
import NodePackSummary from "./NodePackSummary";
import LocalServerQuickBar from "./LocalServerQuickBar";
import { invoke, isTauri } from "../bridge";
import SshDeploy from "./SshDeploy";
import { isNetworkConnectionError, LOCAL_SERVER_RECHECK_EVENT } from "../localServer";
import type { ProfileInfo } from "../types";
import { captureMedia, isAccessError } from "../permissions.ts";
import { getBarcodeDetector } from "../qrScanner";
import {
  NodeSetupError,
  buildSetupLink,
  capabilityLabel,
  capabilityNames,
  checkPinnedNode,
  fetchNodeInfo,
  localHttpRetry,
  parseNodeAddress,
  parseSetupLink,
  type NodeInfo,
  type PinnedNode,
  type PinRelation,
  type SetupLink,
} from "../nodeSetup";

interface VerifiedNode {
  url: string;
  info: NodeInfo;
  setup: SetupLink | null;
  relation: PinRelation;
}

function errorText(error: unknown): string {
  if (error instanceof NodeSetupError) return error.message;
  if (error instanceof Error) return error.message;
  return String(error ?? "неизвестная ошибка");
}


export default function NodeConnectScreen({
  initialLink,
  initialUrl,
  initialError,
  intro,
  pinned,
  onClose,
  onConnected,
  onLocalServerChanged,
}: {
  initialLink: SetupLink | null;
  initialUrl?: string | null;
  initialError?: string | null;
  /** Flow-specific first paragraph («Меня пригласили» vs «Сменить узел»). */
  intro?: string | null;
  pinned: PinnedNode | null;
  onClose: () => void;
  onConnected: (result: {
    url: string;
    info: NodeInfo;
    setup: SetupLink | null;
  }) => Promise<void> | void;
  onLocalServerChanged?: () => Promise<void> | void;
}) {
  const [input, setInput] = useState(initialLink?.url ?? initialUrl ?? "");
  const [busy, setBusy] = useState(false);
  const [retry, setRetry] = useState<string | null>(null);
  const pendingSetup = useRef<SetupLink | null>(initialLink);
  const [error, setError] = useState<string | null>(initialError ?? null);
  const [result, setResult] = useState<VerifiedNode | null>(null);
  const [trustNew, setTrustNew] = useState(false);
  // In the PWA, a node on another origin cannot be reached over CORS: the
  // correct move is to load that node's own web app (with the setup link, if
  // any). Native/Tauri builds switch the engine address in place.
  const [browserOpenUrl, setBrowserOpenUrl] = useState<string | null>(null);

  const [scanning, setScanning] = useState(false);
  const [scanError, setScanError] = useState<string | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const consumedInitial = useRef(false);

  function stopScan() {
    streamRef.current?.getTracks().forEach((track) => track.stop());
    streamRef.current = null;
    setScanning(false);
  }

  useEffect(() => {
    return () => {
      streamRef.current?.getTracks().forEach((track) => track.stop());
      streamRef.current = null;
    };
  }, []);

  async function check(raw?: string) {
    setRetry(null);
    setBrowserOpenUrl(null);
    const text = (raw ?? input).trim();
    if (!text) {
      setError("Введите адрес узла или вставьте ссылку настройки.");
      return;
    }
    const setup = parseSetupLink(text) ?? (raw === undefined ? pendingSetup.current : null);
    pendingSetup.current = setup;
    const url = setup ? setup.url : parseNodeAddress(text);
    if (!url) {
      setError(
        "Проверьте адрес узла. Для публичного узла требуется HTTPS.",
      );
      return;
    }
    setBusy(true);
    setError(null);
    setResult(null);
    setTrustNew(false);
    if (setup) setInput(url);
    try {
      const info = await fetchNodeInfo(url);
      if (setup && setup.nodeId !== info.node_id) {
        setError(
          "Ссылка настройки выпущена для другого узла. Подключение заблокировано.",
        );
        return;
      }
      let currentOrigin: string | null = null;
      if (!isTauri()) {
        const profile = await invoke<ProfileInfo>("engine_info").catch(() => null);
        currentOrigin = parseNodeAddress(profile?.server_url ?? "");
      }
      const relation = checkPinnedNode(pinned, info, url);
      if (initialLink?.fromSsh && setup && isTauri() && info.setup_required &&
          relation !== "changed" && raw === buildSetupLink(initialLink)) {
        await onConnected({ url, info, setup });
        return;
      }
      setResult({
        url,
        info,
        setup,
        relation,
      });
      if (currentOrigin && url !== currentOrigin) {
        setBrowserOpenUrl(url);
      }
    } catch (err) {
      const message = errorText(err);
      setError(message);
      const network = err instanceof NodeSetupError && err.code === "network";
      if (network) {
        const fallback = localHttpRetry(url);
        if (fallback) setRetry(fallback);
      }
      if (network || isNetworkConnectionError(message)) {
        window.dispatchEvent(new CustomEvent(LOCAL_SERVER_RECHECK_EVENT));
      }
      if (network && !isTauri()) {
        const profile = await invoke<ProfileInfo>("engine_info").catch(() => null);
        const currentOrigin = parseNodeAddress(profile?.server_url ?? "");
        if (!currentOrigin || url !== currentOrigin) {
          setBrowserOpenUrl(url);
        }
      }
    } finally {
      setBusy(false);
    }
  }

  useEffect(() => {
    if (consumedInitial.current || !initialLink) return;
    consumedInitial.current = true;
    // Rebuild the full link: the input box only shows the address, but the
    // one-time token is still needed for the claim.
    const link = buildSetupLink(initialLink);
    setInput(initialLink.url);
    void check(link);
    // The deep link arrives once; re-running on every render would repeat the
    // network request and could overwrite what the user is typing.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [initialLink]);

  async function startScan() {
    setScanError(null);
    const ctor = getBarcodeDetector();
    if (!navigator.mediaDevices?.getUserMedia) {
      setScanError("Камера недоступна. Вставьте ссылку настройки вручную.");
      return;
    }
    if (!ctor) {
      setScanError(
        "Этот браузер не умеет распознавать QR-коды. Вставьте ссылку настройки вручную.",
      );
      return;
    }
    try {
      streamRef.current = await captureMedia({
        video: { facingMode: "environment" },
        audio: false,
      });
      setScanning(true);
    } catch (error) {
      if (!isAccessError(error)) setScanError(
        "Нет доступа к камере. Разрешите камеру в настройках или вставьте ссылку вручную.",
      );
    }
  }

  useEffect(() => {
    if (!scanning) return;
    const video = videoRef.current;
    const stream = streamRef.current;
    const ctor = getBarcodeDetector();
    if (!video || !stream || !ctor) return;
    video.srcObject = stream;
    void video.play().catch(() => undefined);
    const detector = new ctor({ formats: ["qr_code"] });
    let cancelled = false;
    let timer = 0;
    const tick = async () => {
      if (cancelled) return;
      try {
        const codes = await detector.detect(video);
        const raw = codes[0]?.rawValue;
        if (raw) {
          stopScan();
          setInput(parseSetupLink(raw)?.url ?? raw.trim());
          void check(raw);
          return;
        }
      } catch {
        /* a frame without a code, or the detector is not ready yet */
      }
      if (!cancelled) timer = window.setTimeout(tick, 350);
    };
    timer = window.setTimeout(tick, 450);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [scanning]);

  async function confirm() {
    if (!result) return;
    if (browserOpenUrl) {
      openWebVersion();
      return;
    }
    if (result.relation === "changed" && !trustNew) {
      setError("Подтвердите доверие новому ключу узла.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await onConnected({
        url: result.url,
        info: result.info,
        setup: result.setup,
      });
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  const capabilities = result ? capabilityNames(result.info.capabilities) : [];
  const publicPack = result?.info;

  function openWebVersion() {
    const url = result?.url ?? browserOpenUrl;
    if (!url) return;
    const hash = result?.setup
      ? `#svyaz-setup=${encodeURIComponent(buildSetupLink(result.setup))}`
      : "#";
    // The page is served by the node itself, so same-origin requests (and the
    // WebSocket) need no CORS exception. The token stays in the fragment and
    // is never sent to the server.
    window.location.assign(`${url}/${hash}`);
  }

  return (
    <div className="login node-connect">
      <div className="login-card node-connect-card">
        <div className="login-brand">
          <BrandLogo size={44} />
          <div>
            <h1>Подключение к узлу</h1>
            <p className="muted small">
              {intro ??
                "Отсканируйте QR-код в настройках «Связи» на ПК или введите адрес узла."}
            </p>
          </div>
        </div>
        <LocalServerQuickBar
          pinnedUrl={result?.url ?? pinned?.url ?? null}
          pinnedNodeId={pinned?.nodeId ?? result?.info.node_id ?? null}
          onServerChanged={onLocalServerChanged}
        />
        {!result && (
          <div className="login-form">
            <form
              className="node-connect-form"
              onSubmit={(event) => {
                event.preventDefault();
                void check();
              }}
            >
              <label className="field">
                <span className="muted small">Адрес или ссылка настройки</span>
                <input
                  value={input}
                  onChange={(event) => {
                    setInput(event.target.value);
                    pendingSetup.current = null;
                    setRetry(null);
                    setError(null);
                    setBrowserOpenUrl(null);
                  }}
                  disabled={busy}
                  placeholder="192.168.0.188 или node.example.ru"
                  spellCheck={false}
                  autoCapitalize="none"
                  autoCorrect="off"
                  autoComplete="off"
                />
              </label>

              <div className="node-connect-actions">
                <button type="submit" className="primary" disabled={busy}>
                  {busy ? "Проверяем узел…" : "Проверить узел"}
                </button>
                <button
                  type="button"
                  className="ghost"
                  disabled={busy || scanning}
                  onClick={() => void startScan()}
                >
                  Сканировать QR
                </button>
              </div>

              {scanning && (
                <div className="node-scan">
                  <video ref={videoRef} muted playsInline />
                  <p className="muted small">
                    Наведите камеру на QR-код узла.
                  </p>
                  <button type="button" className="ghost small-btn" onClick={stopScan}>
                    Остановить камеру
                  </button>
                </div>
              )}

              {scanError && <div className="login-error">{scanError}</div>}
              {error && <div className="login-error">{error}</div>}
              {retry && <button type="button" className="ghost" disabled={busy} onClick={() => {
                setInput(retry);
                const setup = pendingSetup.current;
                void check(setup ? buildSetupLink({ ...setup, url: retry }) : retry);
              }}>Попробовать по HTTP (локальная сеть)</button>}
              {browserOpenUrl && !result && (
                <button
                  type="button"
                  className="primary"
                  onClick={openWebVersion}
                >
                  Открыть веб-версию этого узла
                </button>
              )}
            </form>

            <SshDeploy disabled={busy} onSetup={link => void check(buildSetupLink(link))} />
            <button type="button" className="ghost login-help" onClick={onClose}>
              Назад
            </button>
          </div>
        )}

        {result && (
          <div className="node-card">
            <div className="node-card-head">
              <div>
                <div className="node-card-name">{result.info.node_name}</div>
                <div className="muted small">{result.url}</div>
                {result.url.startsWith("http://") && <div className="muted small">Локальная сеть (без HTTPS)</div>}
              </div>
              <span
                className={
                (publicPack?.policies?.registration_mode ?? result.info.registration_mode) === "open" ? "node-badge open" : "node-badge"
                }
              >
                {(publicPack?.policies?.registration_mode ?? result.info.registration_mode) === "open"
                  ? "Открытая регистрация"
                  : (publicPack?.policies?.registration_mode ?? result.info.registration_mode) === "closed"
                    ? "Регистрация закрыта"
                    : "Только по приглашениям"}
              </span>
            </div>
            <NodePackSummary base={result.url} branding={publicPack?.branding} policies={publicPack?.policies} legal={result.info.legal} />

            <div className="node-fingerprint-row">
              <span className="muted small">Отпечаток ключа</span>
              <span className="node-fingerprint">{result.info.fingerprint}</span>
            </div>

            {capabilities.length > 0 && (
              <div className="node-caps">
                {capabilities.map((name) => (
                  <span className="node-cap" key={name}>
                    {capabilityLabel(name)}
                  </span>
                ))}
              </div>
            )}

            {result.info.setup_required && (
              <div className="node-note">
                На узле ещё нет администратора. После подключения вы создадите
                первый аккаунт.
              </div>
            )}

            {result.relation === "first" && (
              <div className="node-note">
                Первое подключение. Сверьте отпечаток с экраном сервера — он
                запомнится и будет проверяться дальше.
              </div>
            )}
            {result.relation === "match" && (
              <div className="node-note ok">
                Ключ совпадает с сохранённым — узел тот же.
              </div>
            )}
            {result.relation === "changed" && (
              <div className="node-key-alert">
                <strong>Внимание: ключ узла изменился.</strong>
                <p>
                  Сохранённый отпечаток: <span className="node-fingerprint">
                    {pinned?.fingerprint ?? "—"}
                  </span>
                  <br />
                  Новый отпечаток: <span className="node-fingerprint">
                    {result.info.fingerprint}
                  </span>
                </p>
                <p className="muted small">
                  Это бывает после переустановки сервера, но так же выглядит и
                  подмена узла. Продолжайте, только если вы сами сменили ключ на
                  сервере.
                </p>
                <label className="node-trust">
                  <input
                    type="checkbox"
                    checked={trustNew}
                    onChange={(event) => setTrustNew(event.target.checked)}
                  />
                  <span>Я доверяю новому ключу узла</span>
                </label>
              </div>
            )}

            {browserOpenUrl && (
              <div className="node-note">
                Веб-версия работает на самом узле. Откройте её по адресу{" "}
                {browserOpenUrl}, чтобы подключиться к этому серверу.
              </div>
            )}

            {error && <div className="login-error">{error}</div>}

            <div className="node-connect-actions">
              <button
                type="button"
                className="primary"
                disabled={
                  busy || (result.relation === "changed" && !trustNew)
                }
                onClick={() => void confirm()}
              >
                {busy
                  ? "Подключаемся…"
                  : browserOpenUrl
                    ? "Открыть веб-версию узла"
                    : result.relation === "changed"
                      ? "Доверять и подключиться"
                      : "Подключиться"}
              </button>
              <button
                type="button"
                className="ghost"
                disabled={busy}
                onClick={() => {
                  setResult(null);
                  setError(null);
                  setTrustNew(false);
                }}
              >
                Изменить адрес
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
