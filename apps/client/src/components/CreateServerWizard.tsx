// «Создать свой сервер»: three honest 1C paths.
//
//   1. «Запустить на этом ПК» — desktop only. Starts the bundled node, shows the
//      LAN/UPnP truth and the setup QR a phone can scan.
//   2. «Развернуть на своём VPS» — three steps: address → one shell command →
//      connect to the node that is now online.
//   3. «Не хочу разбираться сам» — the Boosty page, for a turnkey setup.
//
// Nothing here fakes readiness: the local card reports the actual child process,
// the VPS card only builds the command the installer really accepts, and the
// status wording comes from `reachabilityInfo` (same source as the settings
// panel).

import { useCallback, useEffect, useRef, useState } from "react";
import BrandLogo from "./BrandLogo";
import SshDeploy from "./SshDeploy";
import { buildSetupLink } from "../nodeSetup";
import { isTauri } from "../bridge";
import { isIos } from "../permissions";
import Icon from "./Icon";
import { SupportProjectLink } from "./SupportProject";
import { openExternal } from "../links";
import { copyToClipboard } from "../logExport";
import {
  buildInstallCommand,
  formatUptime,
  localServerStart,
  localServerStatus,
  localServerStop,
  missingServerMessage,
  normalizeServerDomain,
  parseServerAddress,
  reachabilityInfo,
  type LocalServerStatus,
} from "../localServer";
import { formatBytes } from "../format";
import LocalServerAccessBlock from "./LocalServerAccessBlock";
import QRCode from "qrcode";

type Mode = "choose" | "local" | "vps" | "boosty";

export default function CreateServerWizard({
  desktop,
  onBack,
  onConnectSetup,
  onConnectAddress,
  onLocalServerChanged,
}: {
  desktop: boolean;
  onBack: () => void;
  /** Raw `svyaz-node://setup?…` link of the local node (carries the token). */
  onConnectSetup: (link: string, fromSsh?: boolean) => void;
  /** Plain node address (`https://…` or `http://…`). */
  onConnectAddress: (url: string) => void;
  onLocalServerChanged?: () => Promise<void> | void;
}) {
  const [mode, setMode] = useState<Mode>("choose");

  return (
    <div className="login create-server">
      <div className="login-card create-server-card">
        <div className="login-brand">
          <BrandLogo size={44} />
          <div>
            <h1>Создать свой сервер</h1>
            <p className="muted small">
              Узел — это отдельный сервер «Связи»: своя база, свои ключи, свой
              адрес.
            </p>
          </div>
        </div>

        {mode !== "choose" && (
          <button
            type="button"
            className="ghost login-help create-back"
            onClick={() => setMode("choose")}
          >
            ← Другой способ
          </button>
        )}

        {mode === "choose" && (
          <div className="start-cards">
            <button
              type="button"
              className={`start-card${desktop ? "" : " disabled"}`}
              disabled={!desktop}
              onClick={() => setMode("local")}
            >
              <span className="start-card-icon">
                <Icon name="folder" size={20} />
              </span>
              <span className="start-card-body">
                <span className="start-card-title">Запустить на этом ПК</span>
                <span className="muted small">
                  {desktop
                    ? "Узел уже входит в приложение. Запустите его здесь и подключите телефон по QR-коду в той же Wi-Fi сети."
                    : "Доступно в приложении для компьютера: на телефоне узел не запускается."}
                </span>
              </span>
            </button>

            <button type="button" className="start-card" onClick={() => setMode("vps")}>
              <span className="start-card-icon">
                <Icon name="globe" size={20} />
              </span>
              <span className="start-card-body">
                <span className="start-card-title">Развернуть на своём VPS</span>
                <span className="muted small">
                  Три шага: адрес сервера, одна команда установки, подключение.
                </span>
              </span>
            </button>

            <button type="button" className="start-card" onClick={() => setMode("boosty")}>
              <span className="start-card-icon">
                <Icon name="heart" size={20} />
              </span>
              <span className="start-card-body">
                <span className="start-card-title">Не хочу разбираться сам</span>
                <span className="muted small">
                  Настроим сервер под ключ: адрес, сертификат, обновления и бэкапы.
                </span>
              </span>
            </button>
          </div>
        )}

        {mode === "local" && (
          <LocalServerSetup
            onConnectSetup={onConnectSetup}
            onConnectAddress={onConnectAddress}
            onLocalServerChanged={onLocalServerChanged}
          />
        )}
        {mode === "vps" && <>
          {isTauri() && !isIos()
            ? <SshDeploy onSetup={link => onConnectSetup(buildSetupLink(link), true)} />
            : <p className="muted small">Автоматическая установка по SSH доступна в Desktop и Android.</p>}
          <VpsSetup onConnectAddress={onConnectAddress} />
        </>}
        {mode === "boosty" && <TurnkeySetup />}

        {mode === "choose" && (
          <button type="button" className="ghost login-help" onClick={onBack}>
            Назад
          </button>
        )}
      </div>
    </div>
  );
}

// -- 1. local node -----------------------------------------------------------

function LocalServerSetup({
  onConnectSetup,
  onConnectAddress,
  onLocalServerChanged,
}: {
  onConnectSetup: (link: string) => void;
  onConnectAddress: (url: string) => void;
  onLocalServerChanged?: () => Promise<void> | void;
}) {
  const [status, setStatus] = useState<LocalServerStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [checking, setChecking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [qr, setQr] = useState<string | null>(null);
  const mounted = useRef(true);

  const apply = useCallback((next: LocalServerStatus) => {
    if (!mounted.current) return;
    setStatus(next);
  }, []);

  useEffect(() => {
    mounted.current = true;
    void localServerStatus()
      .then(apply)
      .catch((err) => setError(String(err)));
    return () => {
      mounted.current = false;
    };
  }, [apply]);

  // A node that is just booting needs a couple of seconds; the panel follows it
  // until it reports a healthy `/api/node/info`.
  useEffect(() => {
    if (!status || !status.running) return;
    const timer = window.setInterval(() => {
      void localServerStatus()
        .then(apply)
        .catch(() => undefined);
    }, 3_000);
    return () => window.clearInterval(timer);
    // `status.running` is the only field that starts/stops the poller; the
    // interval itself re-reads everything.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [status?.running, apply]);

  // The setup link carries a one-time token, so the QR is regenerated only when
  // the link itself changes.
  useEffect(() => {
    const link = status?.setup_link ?? null;
    if (!link) {
      setQr(null);
      return;
    }
    let cancelled = false;
    void QRCode.toDataURL(link, { margin: 1, width: 220, errorCorrectionLevel: "M" })
      .then((data) => {
        if (!cancelled) setQr(data);
      })
      .catch(() => {
        if (!cancelled) setQr(null);
      });
    return () => {
      cancelled = true;
    };
  }, [status?.setup_link]);

  async function run(action: "start" | "stop") {
    setBusy(true);
    setError(null);
    try {
      apply(action === "start" ? await localServerStart() : await localServerStop());
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  }

  async function retryCheck() {
    setChecking(true);
    setError(null);
    try {
      apply(await localServerStatus());
    } catch (err) {
      setError(String(err));
    } finally {
      setChecking(false);
    }
  }

  const network = status ? reachabilityInfo(status.reachability, status.external_url) : null;
  const missing = status && !status.available ? missingServerMessage(status.is_dev_build) : null;

  return (
    <div className="node-card create-local">
      {!status && <p className="muted small">Проверяем локальный узел…</p>}

      {status && !status.available && missing && (
        <div className="node-note warn">
          <strong>{missing.title}</strong>
          <p className="muted small">{missing.text}</p>
          <div className="node-connect-actions">
            <button
              type="button"
              className="primary"
              disabled={checking}
              onClick={() => void retryCheck()}
            >
              {checking ? "Проверяем…" : "Повторить проверку"}
            </button>
          </div>
          {error && <div className="login-error">{error}</div>}
        </div>
      )}

      {status && status.available && (
        <>
          <div className="node-card-head">
            <div>
              <div className="node-card-name">
                {status.node_name ?? status.config.node_name}
              </div>
              <div className="muted small">
                {status.running
                  ? `работает · порт ${status.config.port} · ${formatUptime(status.uptime_secs)}`
                  : "остановлен"}
              </div>
            </div>
            <span className={status.running ? "node-badge open" : "node-badge"}>
              {status.running ? "Узел запущен" : "Остановлен"}
            </span>
          </div>

          {status.running && status.lan_urls.length > 0 && (
            <div className="node-fingerprint-row">
              <span className="muted small">Адрес в этой сети</span>
              <span className="node-fingerprint">{status.lan_urls[0]}</span>
            </div>
          )}

          {status.running && network && (
            <div className={`node-note${network.tone === "ok" ? " ok" : network.tone === "warn" ? " warn" : ""}`}>
              <strong>{network.title}.</strong>
              <p className="muted small">{network.text}</p>
            </div>
          )}

          <LocalServerAccessBlock
            status={status}
            onSaved={apply}
            onServerChanged={onLocalServerChanged}
          />

          {status.running && status.setup_required && qr && (
            <div className="local-qr">
              <img src={qr} alt="QR-код настройки узла" width={220} height={220} />
              <p className="muted small">
                Откройте «Связь» на телефоне в той же Wi-Fi сети и отсканируйте
                код — он создаёт первого администратора узла.
              </p>
            </div>
          )}

          {status.running && !status.setup_required && (
            <div className="node-note ok">
              На этом узле уже есть администратор. Подключитесь со своим аккаунтом.
            </div>
          )}

          {status.last_error && <div className="login-error">{status.last_error}</div>}
          {error && <div className="login-error">{error}</div>}

          <div className="node-connect-actions">
            {!status.running ? (
              <button
                type="button"
                className="primary"
                disabled={busy}
                onClick={() => void run("start")}
              >
                {busy ? "Запускаем…" : "Запустить узел"}
              </button>
            ) : (
              <>
                <button
                  type="button"
                  className="primary"
                  onClick={() => {
                    if (status.setup_link) onConnectSetup(status.setup_link);
                    else if (status.lan_urls[0]) onConnectAddress(status.lan_urls[0]);
                  }}
                >
                  Подключиться к этому узлу
                </button>
                <button
                  type="button"
                  className="ghost"
                  disabled={busy}
                  onClick={() => void run("stop")}
                >
                  Остановить
                </button>
              </>
            )}
          </div>
          <p className="muted small">
            Данные узла: {formatBytes(status.data_bytes)} в{" "}
            <code>{status.data_dir}</code>
          </p>
        </>
      )}
    </div>
  );
}

// -- 2. VPS ------------------------------------------------------------------

function VpsSetup({ onConnectAddress }: { onConnectAddress: (url: string) => void }) {
  const [domain, setDomain] = useState("");
  const [copied, setCopied] = useState(false);
  const origin = normalizeServerDomain(domain);
  const target = parseServerAddress(domain);
  const command = buildInstallCommand(domain);

  return (
    <div className="vps-setup">
      <ol className="vps-steps">
        <li>
          <strong>Адрес сервера.</strong> Домен или IP вашего VPS (Ubuntu или
          Debian).
          <label className="field">
            <span className="muted small">Адрес узла</span>
            <input
              value={domain}
              onChange={(event) => {
                setDomain(event.target.value);
                setCopied(false);
              }}
              placeholder="chat.example.com"
              spellCheck={false}
              autoCapitalize="none"
              autoCorrect="off"
              autoComplete="off"
            />
          </label>
          {domain.trim() !== "" && !origin && (
            <div className="login-error">
              Адрес должен быть доменом или IP без пробелов, например
              chat.example.com.
            </div>
          )}
        </li>

        <li>
          <strong>Одна команда на сервере.</strong> Ставит сервис, каталог данных
          и печатает QR первой настройки.
          <p className="muted small">Подключитесь к серверу по SSH и выполните команду</p>
          {command ? (
            <div className="command-row">
              <code>{command}</code>
              <button
                type="button"
                className="ghost small-btn"
                onClick={() => {
                  void copyToClipboard(command).then((ok) => setCopied(ok));
                }}
              >
                {copied ? "Скопировано" : "Копировать"}
              </button>
            </div>
          ) : (
            <p className="muted small">
              Введите корректный домен или IPv4-адрес, чтобы получить команду установки.
            </p>
          )}
          {target?.kind === "ip" && (
            <p className="muted small">
              Без домена с A-записью автоматический HTTPS не выпустится, и звонки в
              браузере (WebRTC) работать не будут — нужен домен.
            </p>
          )}
          {origin && (
            <p className="muted small">
              Скрипт установки скачивается из репозитория проекта. Команда сама скачает
              свежий релиз, настроит HTTPS, SFU и TURN и выведет ссылку настройки с QR-кодом.
            </p>
          )}
        </li>

        <li>
          <strong>Подключение.</strong> Когда сервер ответит, подключитесь к нему
          и создайте первого администратора.
          <div className="node-connect-actions">
            <button
              type="button"
              className="primary"
              disabled={!origin}
              onClick={() => {
                if (origin) onConnectAddress(origin);
              }}
            >
              Подключиться к узлу
            </button>
            {origin && (
              <button
                type="button"
                className="ghost"
                onClick={() => openExternal(`${origin}/download`)}
              >
                Открыть страницу узла
              </button>
            )}
          </div>
        </li>
      </ol>
    </div>
  );
}

// -- 3. turnkey --------------------------------------------------------------

function TurnkeySetup() {
  return (
    <div className="node-card">
      <div className="setting-title">Настроить сервер под ключ (Boosty)</div>
      <p className="muted small">
        Если не хочется трогать терминал: на Boosty проекта есть уровень, где
        узел поднимают за вас — домен, сертификат, обновления и резервные копии.
        Это не подписка внутри мессенджера, а отдельная поддержка разработки.
      </p>
      <div className="node-connect-actions">
        <SupportProjectLink className="support-cta">
          Настроить сервер под ключ (Boosty)
        </SupportProjectLink>
      </div>
      <p className="muted small">
        Ссылка открывается в системном браузере. «Связь» ничего не покупает и не
        передаёт ваш аккаунт автоматически.
      </p>
    </div>
  );
}
