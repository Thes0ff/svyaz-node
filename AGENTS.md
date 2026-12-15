# AGENTS.md — рабочая память проекта «Связь»

> Читается в начале сессии. Только актуальное: цель, дорожная карта,
> инварианты, структура, команды, грабли. История — в git, отдельного
> архива больше нет.

## 1. Цель продукта

«Связь» — лёгкий **суверенный self-hosted мессенджер**: один человек или
небольшая команда поднимает свой узел и получает полноценную переписку,
файлы, звонки и PWA, не завися от чужого облака.

Форма узла:

* **один Rust-бинарник** (`svyaz-server`) + **SQLite** — без Redis,
  Postgres, Node.js и внешних брокеров;
* **встроенные SFU и TURN/STUN** в том же бинарнике (без coturn и без
  отдельного медиасервера);
* **E2E по умолчанию** — тексты и медиа зашифрованы на устройствах, сервер
  видит только маршрутизацию и временный буфер;
* **федерация между узлами** (дорожная карта): два узла обмениваются
  сообщениями напрямую, пользователь одного пишет пользователю другого,
  оставаясь клиентом своего сервера.

Бренд: RU «Связь», EN «Svyaz». Иконки и логотип — текущие.

Этот репозиторий — **форк узла**, а не персональная сборка: никаких чужих
доменов, платёжных ссылок и адресов VPS в коде по умолчанию.

## 2. Дорожная карта

| Этап | Цель | Состояние |
| --- | --- | --- |
| **0** | Изоляция форка: свои идентификаторы, порты, каталоги, схема deep link; `BOOSTY_URL` одной константой; личные скрипты и домены убраны | **сделано** |
| **1** | Установка узла одной командой: bootstrap-скрипт, TLS, systemd, первый админ, инвайты | **1A, 1B, 1C сделано**: узел, `install.sh`, Docker, QR-настройка; клиент — проверка подписи узла, TOFU, экран подключения и мастер первого админа; 1C — встроенный узел на ПК (sidecar), 3 карточки первого запуска, UPnP/LAN-статус и точки Boosty |
| **2** | Федерация узлов: рукопожатие по ключам, доставка сообщений между нодами, политика доверия | **2A, 2B, 2C, 2D сделано**: S2S-транспорт, discovery, allowlist/open, админ-API и outbox; E2E-переписка `name@узел`, медиа через S2S-прокси и receipts; gossip-каталог никнеймов, папка «Запросы» и PoW против спама; постоянный BlobStore с политикой хранения и шифрованными превью |
| **3** | Админ-панель: пользователи, инвайты, релизы, статистика, бэкапы и восстановление | **3A, 3B сделано**: федеративные E2EE-группы по модели Owner-Node (`group.*`, ротация ключей, медиа между узлами); федеративные звонки 1-на-1 через быстрый S2S-канал и групповые звонки на SFU узла-владельца; админ-панель — далее |
| **4** | Переносимая личность и доступность домашних узлов | **4A, 4B сделано**: `IdentityRootKey`, `MigrationCert`, зашифрованный снимок и переезд между узлами; исходящий туннель к дружественному VPS для узлов за CGNAT. Подписанные релизы, `latest.json` и автообновления — отдельная задача. |
| **5** | Гостевые ссылки, политики узла, аудит и «Админ-пак» | **сделано**: гостевой вход в активные комнаты SFU, правила федерации и лимиты, журнал администратора, пресеты и брендинг (§7.11) |
| **6** | Публичный релиз: правовые документы узла, независимые обновления, релизный конвейер и документация | **сделано**: ToS/Privacy и согласие, `latest.json` и автообновления Desktop/Android/PWA, `Release` workflow, `SECURITY.md`, `RELEASE_CHECKLIST.md`; аудит безопасности — при подготовке тега |

Правило этапа 0: **не менять протокол и крипто**, только идентификаторы,
дефолты и тексты. Всё, что уже работает (E2E, звонки, медиа, поиск),
обязано работать после любого этапа.

## 3. Идентификаторы узла

| Что | Значение |
| --- | --- |
| Tauri / Android identifier | `app.svyaz.node` |
| productName (каталог установки, Start menu) | `Svyaz` |
| exe клиента | `svyaz-node.exe` (`mainBinaryName`) |
| Deep link | `svyaz-node://invite/<CODE>`, `svyaz-node://setup?url=<base>&node_id=<id>&token=<token>`; `svyaz://` и `messeger://` принимаются на вход |
| Каталог профиля ПК | `%LOCALAPPDATA%\svyaz-node` (`~/.local/share/svyaz-node`, `~/Library/Application Support/svyaz-node`) |
| Ключ узла | `<data_dir>/node_identity.key` — Ed25519 seed (hex, 0600), создаётся один раз |
| Имя узла по умолчанию | `Узел Связь` (`SVYAZ_NODE_NAME`) |
| IndexedDB PWA / кэш SW | `svyaz-node-web` / `svyaz-node-<версия>-*` |
| localStorage / события | префикс `svyaz-node-` (`svyaz-node-dev-server`, `svyaz-node-android-resume`, …) |
| Бинарник сервера | `svyaz-server` (crate остаётся `messeger-server`) |
| systemd unit | `svyaz-server.service` (шаблон — `deploy/svyaz-server.service.example`) |
| Каталог данных сервера | `./svyaz-data` в деве, `/var/lib/svyaz` в проде |

Порты по умолчанию:

| Назначение | Порт |
| --- | --- |
| HTTP/API/WS (HTTPS/QUIC на проде) | `8443` |
| Dev HTTP | `8088` |
| Встроенный TURN/STUN (UDP) | `3578` |
| Встроенный SFU (UDP) | `3579` |
| Диапазон relay TURN | `49352–49452` |
| Vite dev (Tauri) / PWA | `5179` / `5180` |

Шаблоны развёртывания (`Dockerfile`, `deploy/install.sh`,
`deploy/svyaz-server.service.example`) задают порт явно через `SVYAZ_PORT=8443`,
и он совпадает с `EXPOSE` и healthcheck контейнера; `8088` — только дефолт
голого бинарника для разработки.

Внутренние имена `messeger-*` (crates, env `MESSENGER_*` и алиасы
`MESSEGER_*`, `dpi.rs`, `DPI_*`, режим `dpi_quic`) не переименовываются:
это протокол и совместимость. Пользователю показываем «адаптивный
QUIC-транспорт», «устойчивое соединение на нестабильных сетях», «сквозное
шифрование (E2E)» — без слов «обход блокировок», «анти-DPI», «СКЗИ».

## 4. Workspace

* `shared` — протокол: DTO, WS-события, лимиты, `TransportInfo`,
  `MessageKind` (неизвестное → `Unknown`), версии, дефолтные порты.
* `crypto` — X25519 + HKDF-SHA256 + XChaCha20-Poly1305, конверт v2, медиа,
  `SVYZCH01`, backup/recovery, `zeroize`; `crypto-wasm` — его wasm-bindgen,
  **вне workspace**, в нативный билд не входит.
* `media-sanitize` — EXIF/GPS и ресайз картинок до отправки.
* `transport` — адаптивный UDP/QUIC: AEAD-пакеты, пиннинг по BLAKE3, WS.
* `media-sfu` — встроенные STUN/TURN (`stun.rs`, `turn.rs`) и SFU на
  `str0m` (`sfu.rs`, ICE-Lite).
* `audio-engine` — 48 кГц моно, DSP, `nnnoiseless`, `unsafe-libopus`,
  WASAPI/cpal и AAudio; `native-call` — `session.rs` на `str0m`, `turn.rs`,
  `VideoSender`, jitter buffer и микшер.
* `server` — axum + tokio + rusqlite: auth, чаты, relay, звонки, пуши,
  статика PWA; бинарник `svyaz-server`. Медиа — `blob_store.rs`
  (`BlobStore`/`LocalFsBlobStore`) + политика хранения в `relay.rs`.
* `client-core` — `Engine`, SQLite, крипто, кэш, поиск, файлы, транспорт,
  аудио; единая точка для Tauri и web.
* `apps/client` — Tauri v2 + React/TS; `src-tauri/src/lib.rs` — команды,
  окна, трей, апдейтер; `src/web/` — PWA на IndexedDB.
* `third-party/str0m-rust-crypto` — патч DTLS/SRTP на RustCrypto;
  `deploy/` — шаблоны развёртывания; `scripts/` — env, dev, релизы.

## 5. Жёсткие инварианты

1. **Zero-Server Media.** Шифртекст живёт в `<data_dir>/blobs/`
   (async `BlobStore`, `LocalFsBlobStore`), а `tmp_relay/` остаётся только
   временной стоянкой чанков. Удаление решает политика узла
   (`max_disk_gb` — по квоте с вытеснением старых тяжёлых оригиналов раньше
   превью, `ttl_days`, `forever`); GC 60 с чистит только orphan `.part`.
   Прерванная доставка больше не удаляет файл сразу после `MEDIA_DELIVERED`.
2. **E2E-слепота сервера.** У E2E-сообщений `messages.body = NULL`; relay
   отдаёт `application/octet-stream`; на сервере нет текстов, имён файлов,
   MIME и метаданных пересылки/черновиков.
3. **E2E v2.** `msg_key` заворачивается на каждое устройство всех
   участников (`wrapped_keys[user_id, device_id]`); конверт v1 читается.
   Устройства без `public_key` пропускаются, а не блокируют переписку.
4. **Только pure Rust.** Без системного OpenSSL, CMake, `aws-lc-rs`, C++:
   RustCrypto, rustls/`ring`, `rusqlite` bundled, `str0m` через патч.
5. **Секреты** не логируются и не коммитятся, токены в логах — только
   префиксом. Ключевой материал — в `SecretBytes`/`SecretVec` с `zeroize`.
6. **SQLite-миграции аддитивные** (`CREATE TABLE IF NOT EXISTS`,
   `ensure_column`); `CREATE INDEX` по новой колонке — строго ПОСЛЕ
   миграции.
7. **Мьютекс БД не реентрантный.** Не вызывать метод `Db` изнутри другого
   метода `Db`, пока жив guard.
8. **Кириллица в скриптах** — `.ps1` и `.nsh` только UTF-8 **с BOM**.
9. **Права.** Чужой чат/сообщение → 404 (не 403), кроме pending-
   приглашённого (403 «сначала примите приглашение»).
10. **Звонки в каналах запрещены** — сервер проверяет
    `is_channel || is_official`, UI скрывает кнопку; отказ —
    `group_call_unavailable`.
11. **Никаких чужих адресов.** В коде нет доменов, IP и платёжных ссылок
    прежней сборки; адрес узла задаётся при сборке (`-ServerUrl`,
    `MESSEGER_SERVER_URL`) или в конфиге.

## 6. Окружение и гейты

На `C:` мало места, всё кэшируется на `G:`; начинать с
`. .\scripts\env.ps1` — он уводит `CARGO_HOME`, `CARGO_TARGET_DIR`,
`RUSTUP_HOME`, `TEMP`/`TMP`, `PNPM_HOME`, `GRADLE_USER_HOME`,
`ANDROID_USER_HOME` в `G:\Messeger\.cache\` и выставляет
`MESSEGER_DEV_SERVER_URL=http://127.0.0.1:8088`.

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check --manifest-path apps/client/src-tauri/Cargo.toml --target aarch64-linux-android
pnpm --dir apps/client test
pnpm build          # dist/ для Tauri
pnpm build:web      # dist-web/ для PWA
```

* `pnpm build` не параллелить с `cargo build/test` клиента: `tauri-build`
  встраивает `dist/` и ловит удалённый `assets/*.js`.
* Android `minSdkVersion = 28` обязателен (AAudio API 28); JS-тесты —
  `node --test` strip-only: без parameter properties, `enum`, `namespace`.
* `os error 5` — сначала закрыть процессы; `NativeCommandError` при успехе
  игнорировать (`$LASTEXITCODE`); сложное — в `.ps1`/`.mjs` в `.cache\tmp`.
* `apps/client/src-tauri/gen/` и `.local-profiles/` — локальные, не в git.
  После смены identifier/gen нужно заново `pnpm exec tauri android init`.

## 7. Сервер и клиент

* Сервер: `api.rs` + `AppState { db, hub, config, rate, calls, media }`;
  `ws.rs` — hub с несколькими сокетами на пользователя (`conn_id`);
  `sessions.id` публичный, `token` — секрет (TTL 30 дней); Argon2id в
  `spawn_blocking`, rate limiter в памяти (429 + `Retry-After`); удаление
  «у всех» — `deleted_at` + `deletions?after=` + WS `MessageDeleted`;
  каналы — `is_channel/comments_enabled/is_official`, `thread_root_id`.
* Медиа: `uploads/init` → `chunks/:index` (`X-Chunk-Blake3`) → `complete`,
  выдача с `Range`/`ETag`. Публичное: `/api/health`, `/api/transport`,
  `/api/releases/*`, `/download`, статика — при `MESSEGER_WEB_DIR`; пуши
  слепые (`kind` + `chat_id`) только устройствам без WS.
* Клиент: `Engine` — единая точка (auth, чаты, медиа, файлы, звонки, поиск,
  аудио, транспорт), события — `EngineEvent`; ключи X25519 и `device_id` в
  локальной SQLite; старая история — escrow (`backup_mode=server`) или
  strict Recovery Key; тихая синхронизация — `seal_for_device`.
* Статусы: `PresenceStatus::{Online, Away, Offline}` + `ClientEvent::SetPresence`;
  `ws.rs` агрегирует сокеты (Online > Away > Offline, `Conn.presence`);
  `decorate_chat` заполняет `peer_online`/`peer_presence_status`; `NewMessage`
  и медиа берут `chat_snapshot_for`; `PresenceUpdated` — только при смене
  агрегата, `last_seen` — только Offline.
* «Очистить историю» — общая граница аккаунта: `chat_members.cleared_before_seq`
  и `ChatDto.cleared_before_seq`, `POST /api/chats/{id}/clear`;
  `ClientEvent::ClearChatHistory` → `ServerEvent::ChatHistoryCleared` только
  другим сессиям через `send_except_session`.
* `SVYZCH01`: FastCDC 256 КиБ/512 КиБ/1 МиБ, nonce на кадр, BLAKE3-корень;
  > 1 МиБ — `send_media_chunked` (3 потока, `pending_uploads`), докачка
  `Range`; дедупликация — CAS `chunks/<blake3>` с refcount, 256 МиБ.
* Поиск — `tantivy` в `<profile>/search_index` (русский стеммер), fallback
  на SQLite, writer ленивый. Кэш `.part` → rename, LRU, `evicted=1`;
  `open_chat` — 60 строк, `older_messages` по 80, `switch_gen` отменяет
  старое; транспорт `auto`/`dpi_quic`/`https`.
* Адрес сервера: `default_server_url()` берёт `MESSEGER_DEV_SERVER_URL`
  (только dev) → `MESSEGER_SERVER_URL` (вшит при сборке) →
  `http://127.0.0.1:8088`. Релиз с dev-адресом не собирать.
* `pnpm dev` (Tauri-UI) и `pnpm dev:web` (PWA) проксируют `/api` и `/ws` на
  `SVYAZ_DEV_PROXY` (по умолчанию `http://127.0.0.1:8088`), поэтому в
  разработке страница same-origin и не требует CORS-настроек узла.
* Первый запуск (stage 1A): `<data_dir>/node_identity.key` — постоянный
  Ed25519-ключ узла (создаётся один раз, 0600); `node_id` = `svyaz1` +
  base32(blake3(домен‖pubkey)[..16]), отпечаток `XXXX-XXXX`.
  `GET /api/node/info` отдаёт `node_id`, `public_key`, `node_name`,
  `version`, `registration_mode`, `federation_mode` (`off`/`allowlist`/
  `open`), `capabilities` (`sfu/turn/quic/announcements`), `setup_required`,
  `timestamp` и Ed25519-подпись; канонический payload —
  `NodeInfoResponse::signing_payload()` (`svyaz-node-info-v1`).
* Настройка: без админа сервер печатает
  `svyaz-node://setup?url=…&node_id=…&token=…` и QR в терминал;
  `POST /api/setup/claim` атомарно гасит одноразовый токен (SHA-256 в
  `setup_tokens`, TTL 24 ч) и создаёт админа. `setup_required` гаснет,
  повторный claim → 409/410. `svyaz-server --print-setup` перегенерирует
  ссылку, `--data-dir <PATH>` выбирает каталог (_для sidecar 1C_).
  Под QR печатается подсказка, если `SVYAZ_PUBLIC_URL` не задан или адрес
  в ссылке локальный/приватный (`127/8`, `10/8`, `172.16/12`, `192.168/16`,
  `localhost`, `.local`, контейнерный `172.17.x`): для внешнего клиента или
  Docker ссылка бесполезна, нужно задать `SVYAZ_PUBLIC_URL` и повторить
  `--print-setup`.
* Регистрация: `SVYAZ_REGISTRATION_MODE=invite_only` по умолчанию (`open`
  открывает); первый аккаунт пустого узла создаётся без инвайта.

### 7.1 Клиент и узел (stage 1B)

* `apps/client/src/nodeSetup.ts` — единственное место проверки узла, общее для
  Tauri, Android и PWA, и для `node --test`. Он повторяет канонический payload
  `svyaz-node-info-v1` из `crates/shared` (порядок полей, capabilities по
  алфавиту), проверяет Ed25519 через WebCrypto, **пересчитывает** `node_id`
  (`svyaz1` + base32(blake3(`svyaz-node-id-v1` ‖ pubkey)[..16])) и отпечаток
  `XXXX-XXXX`, а `timestamp` — с допуском ±10 минут. `public_key`/`signature`
  декодируются до проверки; несовпадение id/отпечатка блокирует подключение.
* TOFU: выбранный узел лежит в `localStorage` под `svyaz-node-pinned` (`url`,
  `nodeId`, `publicKey`, `fingerprint`, `nodeName`, `capabilities`,
  `registrationMode`). Первое подключение показывает имя/адрес/отпечаток;
  совпавший ключ — «узел тот же»; смена ключа — красное предупреждение со
  старым и новым отпечатком и явный чекбокс доверия перед перезаписью. При
  каждом запуске клиент заново читает `/api/node/info` и сверяет ключ с
  сохранённым: несовпадение (или самопротиворечивый ответ) открывает экран
  подключения, а таймаут/рассинхрон часов вход не блокируют. На нативном
  клиенте сохранённый адрес возвращается в движок при старте, иначе он бы
  остался на адресе, вшитом при сборке.
* `svyaz-node://setup?url=…&node_id=…&token=…` разбирается
  `parseSetupLink`; `node_id` из ссылки обязан совпасть с подписанным. Токен
  не логируется, не показывается и не сохраняется. Обычный адрес
  (`https://…`, `host:port`) нормализуется `parseNodeAddress`. В PWA ссылка
  попадает в хэш `#svyaz-setup=<encoded>` (на сервер не уходит), затем
  вычищается из истории; при переходе на узел с другого origin PWA открывает
  веб-версию этого узла (`<url>/#svyaz-setup=…`) вместо CORS-запроса.
* Мастер первого админа: `setup_required && token` → форма и
  `POST /api/setup/claim` (`setup_claim` в Rust `Engine` и `WebEngine`);
  403/410 — выполнить `svyaz-server --print-setup`, 409 — узел уже настроен,
  вернуться ко входу; 200 — сразу сессия (`finish_auth`), без повторного логина.
* Deep link: Windows — протокол `svyaz-node` регистрируется в NSIS hooks,
  второй запуск перехватывает `tauri-plugin-single-instance` и передаёт argv;
  Android — `RunEvent::Opened`; ссылка ждёт UI в `DeepLinkState`
  (`take_pending_deep_link`) и приходит событием `deep-link`. Android
  `intent-filter` идемпотентно добавляют `build-android*.ps1` (каталог `gen/`
  локальный). `svyaz://` и `messeger://` по-прежнему принимаются для инвайтов.
* «Сменить узел» есть на экране входа и в настройках; смена узла завершает
  текущую сессию. Экран подключения показывает `node_name`, отпечаток,
  режим регистрации (`invite_only`/`open`) и включённые возможности
  (`sfu`/`turn`/`quic`/`announcements`). Кнопка «Сканировать QR» использует
  `BarcodeDetector` + камеру, при их отсутствии предлагает вставить ссылку.

### 7.2 Федерация узлов (stage 2A)

* Режим — `SVYAZ_FEDERATION_MODE=off` (по умолчанию) | `allowlist` | `open`;
  неизвестное значение останавливает старт с внятной ошибкой. Клиент читает
  `federation_mode` из подписанного `/api/node/info` и принимает все три
  значения. В режиме `off` S2S отклонён, воркеры не выполняют доставку.
  Сохранённая политика из §7.11 меняет режим без перезапуска.
* Исходящие запросы: `X-Svyaz-Node-Id`, `X-Svyaz-Timestamp` (unix-секунды),
  `X-Svyaz-Nonce` (16 случайных байт base64url), `X-Svyaz-Signature`
  (base64url) и `X-Svyaz-Sender-Url`. Каноническая строка подписи
  `svyaz-s2s-v1\n<METHOD>\n<PATH_AND_QUERY>\n<TIMESTAMP>\n<NONCE>\n<BLAKE3_HEX_BODY>`;
  подпись — Ed25519 ключом `node_identity.key`. Получатель проверяет режим,
  timestamp ±5 минут, одноразовый `(node_id, nonce)` (TTL 10 минут, память
  процесса), политику доверия, затем подпись.
* Политика: `allowlist` — только `trust_state=allowed`; `open` — `blocked`
  всегда 403, известный пир сверяется с закреплённым ключом, неизвестный
  проходит discovery по `X-Svyaz-Sender-Url` и сохраняется как `tofu` после
  проверки подписи.
* Discovery — `GET <base_url>/api/node/info`: нормализация адреса (голый
  домен → `https://<домен>`, без хвостового `/`), проверка Ed25519-подписи,
  пересчёт `node_id`/отпечатка из `public_key`, timestamp ±10 минут и
  `federation_mode != off`. Смена ключа на том же `base_url` — явная ошибка
  `KeyChanged`; тот же `node_id` может переехать на новый адрес только
  действием админа.
* SSRF: исходящие S2S-запросы к loopback/RFC1918/link-local/`.local`/
  `.internal` запрещены; исключение для разработки и тестов —
  `SVYAZ_FEDERATION_ALLOW_PRIVATE_NET=1` (и поле
  `ServerConfig::federation_allow_private_net`). Редиректы у HTTP-клиента
  выключены, адрес проверяется и при discovery, и перед доставкой.
* Таблицы: `federation_peers` (`node_id` PK, `public_key` UNIQUE, `base_url`
  UNIQUE, `trust_state`), `federation_inbox` (`UNIQUE(sender_node_id,
  event_id)` — идемпотентность), `federation_outbox` (`pending`/`delivered`/
  `dead`, `attempts`, `next_retry_at`).
* S2S: `POST /api/federation/v1/ping` → `{ok, node_id, fingerprint,
  timestamp}`; `POST /api/federation/v1/events` — конверт `{event_id,
  event_type, created_at, payload}`; дубликат → `200 {status: "duplicate"}`.
  В 2A принимаются `federation.ping` и `federation.echo`.
* Админ (`is_server_admin`): `GET /api/admin/federation/status`,
  `GET|POST /api/admin/federation/peers`, `POST .../peers/:node_id/block`,
  `DELETE .../peers/:node_id`, `POST .../peers/:node_id/ping`,
  `POST .../peers/:node_id/test-event`.
* Outbox-воркер (`federation::spawn`) шлёт события с экспоненциальным
  backoff (по умолчанию 5 с, потолок 1 ч, `SVYAZ_FEDERATION_OUTBOX_RETRY_MS`
  и `SVYAZ_FEDERATION_OUTBOX_MAX_ATTEMPTS`), после исчерпания попыток —
  `dead`. Узел, вернувшийся online, получает очередь автоматически.

### 7.3 Сообщения между узлами (stage 2B)

* Канонический адрес человека — `<username>@<node_id>`; ввод принимает
  `name@domain`, `name@https://host:port` и `name@node_id`. Ссылка на самого
  себя (`name@<own node_id>` или свой `public_url`) — локальный никнейм.
* Удалённый собеседник — теневая строка `users` (`username` = канонический
  адрес, колонка `remote_node_id`) плюс запись `remote_users`
  (`(node_id, username)` → `user_id`, `base_url`, `node_name`, профиль).
  Теневые пользователи исключены из `count_users`, `admin_users`,
  `search_users`; войти под ними нельзя.
* Устройства удалённого человека лежат в `user_devices` с префиксом
  `<node_id>/<device_id>`, чтобы пир не мог перехватить чужой `device_id`;
  `devices_for_user` снимает префикс, наружу отдаётся исходный id.
* Id переписки детерминирован и одинаков на обоих узлах:
  `fed-` + BLAKE3 от двух отсортированных канонических адресов через `\n`
  (`federation::federated_chat_id`). Иначе `xor_key(shared, chat_id)` не
  совпадёт и ключ сообщения не развернётся.
* `POST /api/federation/users/resolve` (клиент): локальный никнейм →
  локальный пользователь; `name@узел` → политика (`off` —
  `federation_disabled`, `allowlist` — только `allowed`, `open` — discovery
  и `tofu`, `blocked` — отказ), затем `GET
  /api/federation/v1/users/:username/keys` и кэш профиля/ключей в
  `remote_users`. Ошибки: `federation_disabled`, `federation_not_allowed`,
  `federation_peer_blocked`, `federation_user_not_found`,
  `federation_key_changed` (409).
* S2S `GET /api/federation/v1/users/:username/keys` (проверенная подпись)
  отдаёт `node_id`, `node_name`, профиль и все устройства с публичными
  ключами; неизвестный пользователь — 404. Ответ принимается только если
  `node_id` совпал с закреплённым пиром (`fetch_user_keys`).
* События: `dm.message` (непрозрачный `e2e`-конверт, `message_id`, `chat_id`,
  `kind`, `created_at`, устройства отправителя, опциональная ссылка на
  медиа) и `dm.receipt` (`delivered`/`read`). Сервер не расшифровывает и не
  меняет конверт. Анти-спуфинг обязателен: `payload.sender_node_id` должен
  совпасть с проверенным `X-Svyaz-Node-Id`, иначе 403
  `federation_spoofed_sender`; `chat_id` сверяется с каноническим.
* Исходящее: сообщение сначала пишется локально, затем `dm.message` кладётся
  в `federation_outbox`; воркер повторяет с backoff, переживает рестарт.
  Переписка с удалённым узлом обязана быть E2E (`send_text` и медиа без
  конверта — 400).
* Входящее: `federation_inbox` даёт идемпотентность; конверт сохраняется за
  получателем, уходит live по WS и в пуш. Ошибка обработчика после вставки
  события логируется и не приводит к вечному retry.
* Медиа: `GET /api/federation/v1/blobs/:media_id` (S2S) отдаёт байты только
  для переписки с этим узлом и возвращает `x-media-blake3`; домашний узел
  скачивает по S2S, сверяет BLAKE3, кэширует в локальный relay и шлёт
  `POST .../blobs/:media_id/ack`, после чего отправитель удаляет копию
  (Zero-Server Media). Клиент никогда не ходит на чужой узел: скачивание
  ленивое, `media_blobs` получателя — строка `status='remote'` с чужим id.
* Прочитанность: `dm.receipt` несёт `message_id` (seq на узлах разные);
  получатель переводит его в свой seq, обновляет `last_read_seq` теневого
  участника и рассылает `ReadReceiptUpdated`. После входящего сообщения
  отправляется `delivered`.
* `ChatDto.peer_node_id`/`peer_node_name` заполняются для direct-чата с
  теневым пиром. Клиент (Tauri/Android/PWA): `doCreateChat` при `@` сначала
  зовёт `resolve_federated_user` (понятные ошибки до создания чата), затем
  `create_chat` с каноническим адресом; в списке чатов и шапке диалога —
  компактный бейдж узла.
* Тесты: `crates/server/tests/federation_dm.rs` — политика resolve, полная
  двусторонняя E2E (в обеих БД только шифртекст), анти-спуфинг, доставка
  из outbox после рестарта пира, проксирование/кэш/ack медиа.

### 7.4 Каталог никнеймов и «Запросы» (stage 2C)

* Каталог децентрализован: узлы обмениваются подписанными записями и
  кэшируют их, центрального каталога нет. Настройка узла `directory_public`
  (таблица `node_settings`, дефолт `SVYAZ_DIRECTORY_PUBLIC=false`) —
  `GET/PATCH /api/admin/node/settings` (поле `directory_public`),
  `GET /api/admin/federation/directory/status`,
  `POST /api/admin/federation/directory/sync`.
* Приватность пользователя: `discoverable` (по умолчанию `false`) и
  `dm_privacy` (`everyone` по умолчанию / `trusted_nodes` /
  `contacts_only`); `GET/PATCH /api/profile/privacy` (patch — поля по
  отдельности), поля есть в `UserDto`.
* `DirectoryEntry`: `username`, `display_name`, `avatar_hash?`, `node_id`,
  `node_name`, `node_public_key`, `endpoints`, `updated_at`, `expires_at`
  (TTL 24 ч). Канонический payload `svyaz-directory-entry-v1` (без
  `signature`); запись подписана Ed25519-ключом узла, получатель
  пересчитывает `node_id`/отпечаток из `node_public_key`, проверяет TTL и
  подпись — запись самоподписанная и кэш можно проверять независимо.
* S2S `GET /api/federation/v1/directory` отдаёт свои discoverable-записи
  только при `directory_public=true` (иначе пусто) плюс свежие валидные
  записи известных публичных узлов. Фоновый `spawn_directory_sync` ходит по
  пирам раз в `SVYAZ_DIRECTORY_SYNC_INTERVAL_SECS` (3600), кэш
  `federation_directory_cache` ограничен `directory_cache_max` (50 000),
  чистится по `expires_at`; заблокированные `node_id` не запрашиваются и не
  кэшируются. Подпись каждого gossiped-записи перепроверяется, битые записи
  считаются `rejected` в `DirectorySyncReport`.
* Поиск клиента `GET /api/federation/directory/search?q=` (≥2 символа,
  лимит 20) по локальному кэшу и своим discoverable-пользователям:
  `username`, `display_name`, `node_id`, `node_name`, `node_fingerprint`,
  `canonical_address`. UI — блок «В других узлах сети» над списком чатов с
  бейджем `node_name · короткий отпечаток`; выбор строки открывает
  `name@node_id`.
* «Запросы»: `chat_members.request_state` — `none` /
  `incoming_request` / `outgoing_request` (`ChatDto.request_state`).
  Входящие запросы не попадают в основной список, не шлют громких пушей и
  не звенят; клиент группирует их в папку «Запросы (N)».
* PoW первого контакта: `GET /api/federation/pow/params?handle=` отдаёт
  `sender`, `recipient`, `difficulty_bits` (19; тесты — 8). Клиент подбирает
  `nonce`, пока BLAKE3(`sender|recipient|timestamp|nonce`) не даст нужное
  число ведущих нулевых бит, и отправляет `PowStamp { nonce, difficulty,
  timestamp }`. Принимающая сторона проверяет сложность, свежесть ±10 минут
  и одноразовость (`federation_pow_used`). `POST /api/chats` без штампа —
  403 `pow_required`; клиент решает и повторяет один раз, штамп едет в
  `dm.message`.
* Пока `incoming_request`/`outgoing_request`: ровно одно текстовое
  сообщение (клиент ограничивает 400 символов), второе сообщение, медиа,
  аудио/видео и звонки → 403 `request_pending`. `contacts_only` → 403
  `recipient_private`; `trusted_nodes` — только свой узел и allowlist-пиры.
  Проверки стоят на обоих узлах: отправитель получает понятный код, а
  получатель перепроверяет политику на сыром S2S-событии.
* `POST /api/chats/:id/accept` — `request_state=none`, открывает переписку,
  медиа и звонки, шлёт S2S `dm.request_decision` `accepted`; инициатор
  выходит из `outgoing_request` (входящий ответ на `outgoing_request` тоже
  снимает блокировку и чистит `chats.request_pow`).
* `POST /api/chats/:id/decline` (`block_user`) — удаляет запрос локально,
  шлёт `declined` (инициатор теряет чат), при `block_user` блокирует
  отправителя; админ может заблокировать весь удалённый узел
  `POST /api/admin/federation/peers/:node_id/block`.
* Клиент (Tauri/Android/PWA): поиск в Sidebar, баннер «Запросы (N)»,
  карточка запроса «Принять/Отклонить/Заблокировать», подсказка исходящего
  запроса над композером, настройки приватности (discoverable + три режима
  DM) и админ-тумблер «Публичный узел».
* Тесты: `crates/server/tests/federation_directory_and_requests.rs` —
  gossip/фильтрация/подделка подписи, поиск между узлами, PoW и повтор
  nonce, один текст/медиа/звонки до accept, обмен после accept,
  `contacts_only` на обоих узлах, decline + block.

### 7.5 Постоянное хранилище медиа (stage 2D)

* `crates/server/src/blob_store.rs` — асинхронный trait `BlobStore` (`put`,
  `get`, `head`, `delete`, `usage_stats`) и `LocalFsBlobStore` поверх
  `<data_dir>/blobs`. Ключи безопасны, запись атомарна (`.part` → `.blob`),
  чтение с `Range`. Блокирующие `*_blocking`-хелперы вызывает sync-relay
  внутри `spawn_blocking`. Старые файлы из `tmp_relay/` переносятся в
  `blobs/` при GC, `media_blobs.tmp_path` переуказывается.
* Политика хранения в `node_settings` (и env
  `SVYAZ_MEDIA_RETENTION_MODE`, `SVYAZ_MEDIA_MAX_DISK_GB`,
  `SVYAZ_MEDIA_TTL_DAYS`): `max_disk_gb` (безопасный дефолт, 10 ГБ),
  `ttl_days` (90 дней) или `forever`. Меняется без рестарта через
  `PATCH /api/admin/node/settings` (`media_retention_mode`,
  `media_max_disk_gb`, `media_ttl_days`) и в UI «Хранилище медиа».
* Метаданные в `media_blobs`: `size_bytes`, `is_preview`, `created_at`,
  `last_accessed_at`, `deleted_reason`. Ни имён файлов, ни MIME —
  Zero-Knowledge. Прочитанность/TTL считаются по этим полям.
* Вытеснение при переполнении квоты: сначала `is_preview = 0` и тяжёлые
  оригиналы (≥ `HEAVY_ORIGINAL_BYTES` = 3 МиБ), затем мелкие оригиналы,
  самыми последними — превью (`is_preview = 1`), внутри группы — старые по
  `created_at`. Превью живут дольше оригиналов.
* Админ-API (только `is_server_admin`): `GET /api/admin/storage/stats`
  (байты/квота/счётчики), `POST /api/admin/storage/prune`
  (`StoragePruneResult`: `removed_originals`, `removed_previews`,
  `freed_bytes`). UI — блок «Хранилище медиа» в настройках.
* Превью: клиент делает ≈320 px JPEG q70 (`media-sanitize::sanitize_preview` /
  PWA `sanitizePreview`), шифрует тем же E2E-схемой и грузит отдельным blob
  `POST /api/media/preview` (≤ 2 МиБ) → `PreviewUploadResponse`; оригинал
  ссылается на `preview_media_id`. В `MessagePayload` — опциональные
  `preview_media_id`, `preview_key_b64`, `preview_nonce_b64`, `preview_mime`,
  `preview_plaintext_sha256`, `preview_width/height`; старые сообщения без
  них читаются как раньше.
* Клиент: превью в отдельном локальном хранилище (`media_previews` + каталог
  `previews/`; PWA — IndexedDB-store `previews`, `DB_VERSION = 3`), очистка
  кэша оригиналов их не трогает. Пропавший оригинал (LRU, `clear_cache`,
  storage wipe iOS) → показываем превью; фото докачивается лениво по
  видимости, видео/файлы — по клику. «Срок хранения истёк»/«удалён
  политикой» — только при реальном `404`/`410` (`DbError::Gone` →
  `media_expired`), не при локальном промахе.
* Тесты: `crates/server/tests/media_blob_store.rs` (только шифртекст на
  диске, `forever` > 24 ч, `ttl_days`, порядок вытеснения `max_disk_gb`,
  защита превью, админ-статистика/очистка, отказ не-админу) и
  `crates/client-core/tests/preview_recovery.rs` (отправка фото с превью →
  очистка кэша → докачка превью и оригинала → удаление на сервере →
  `expired`).

### 7.6 Узел на этом ПК (stage 1C)

* Sidecar — `apps/client/src-tauri/src/local_server.rs` под `#[cfg(desktop)]`;
  на Android живёт заглушка с теми же шестью командами (внятный отказ), PWA
  команд не знает вообще. Бинарник `svyaz-server` ищется: `SVYAZ_SERVER_BIN` →
  рядом с exe → `target/{debug,release}` среди предков (dev).
* Конфиг `<profile>/local_server.json`: `enabled`, `autostart_with_system`,
  `data_dir`, `port`, `node_name`, `upnp_enabled`. Дефолты: порт `8088`,
  данные `<profile>/local-server-data`, имя «Домашний узел», UPnP включён.
  Недостающие поля и относительный `data_dir` нормализуются при загрузке.
* Запуск: `--data-dir`, `--bind-host 0.0.0.0`, `--port`,
  `--setup-info-file`, env `SVYAZ_UPNP_ENABLED`, `SVYAZ_NODE_NAME`,
  `SVYAZ_REGISTRATION_MODE=invite_only`; на Windows `CREATE_NO_WINDOW`
  (GUI-приложение не мигает консолью). Лог — `<profile>/local-server.log`
  с ротацией. Старт ждёт подписанный `/api/node/info` (≈10 с), иначе
  останавливает процесс и сохраняет последние строки лога в `last_error`.
* Стоп: Unix — `kill -TERM` и ожидание до 6 с, затем `kill`; Windows —
  `Child::kill` (WAL восстанавливается при следующем старте).
  `stop_on_exit` вызывается из `tray_quit` и `RunEvent::Exit`, узел не
  переживает клиент.
* Команды: `local_server_status|start|stop|restart|update_config|pick_data_dir`.
  `update_config` сам вызывает `autostart::set_enabled`, пишет файл и
  перезапускает узел, если сменились порт/каталог/имя/UPnP. В трее —
  disabled-строка «Мой сервер: работает/остановлен/не найден»
  (`register_tray_item`, id `tray_node_status`); tooltip остаётся за
  unread-бейджем, чтобы два писателя его не затирали.
* `--setup-info-file <PATH>` (env `SVYAZ_SETUP_INFO_FILE`): сервер пишет JSON
  `{url, node_id, setup_token, setup_required, node_name, version}` при старте
  и обновляет его на claim (`refresh_setup_info_file`), атомарно (`.part` →
  rename), `0600` на Unix. После первого админа `setup_token = null`,
  `setup_required = false`; клиент строит из файла
  `svyaz-node://setup?url=…&node_id=…&token=…`, токен нигде не логируется и
  не хранится.
* UPnP/NAT-PMP — `crates/server/src/network.rs`, env `SVYAZ_UPNP_ENABLED`
  (по умолчанию `false`, sidecar ставит `1`). Фоновый `spawn` с общим
  таймаутом 5 с (поиск шлюза 3 с + 2 с на шаг): маппит TCP-порт HTTP всегда,
  UDP `3578` при `turn_enabled`, UDP `3579` при `sfu_bind_addr`; частичный
  отказ не отменяет остальные маппинги. Классификация: `public_upnp` только
  для публичного внешнего IP; CGNAT `100.64.0.0/10` и приватные диапазоны
  (`10/8`, `192.168/16`, `172.16/12`) → `cgnat_or_no_upnp`; иначе `lan_only`.
* `GET /api/admin/node/network` (только `is_server_admin`) отдаёт
  `NetworkStatus {lan_urls, external_url, reachability, upnp_error,
  external_ip, port, upnp_enabled}`; `GET /api/node/local-network` — тот же
  ответ без авторизации, но только для loopback-пира (иначе 404), чтобы
  панель первого запуска показывала LAN/UPnP до появления аккаунта.
* UI: `StartScreen` (3 карточки «Меня пригласили» / «Подключиться к серверу» /
  «Создать свой сервер») показывается только в установленном клиенте
  (`isTauri() || isNativeAndroid()`) и только когда нет сессии, пина, инвайта
  и мастера — PWA остаётся на форме входа, ведь она уже обслуживается узлом.
  `showStartScreen` — чистая функция в `localServerModel.ts`. «Создать» →
  `CreateServerWizard`: «Запустить на этом ПК» (только desktop, QR первой
  настройки и LAN-адрес), «Развернуть на своём VPS» (домен →
  `curl -fsSL https://<домен>/install.sh | sudo bash` → подключение),
  «Не хочу разбираться сам» → Boosty.
* `LocalServerPanel` в настройках: статус/uptime/порт, старт/стоп/перезапуск,
  тумблеры UPnP и «запускать с системой», выбор каталога данных и занятое
  место, QR настройки, пока узел ждёт админа, «Срок хранения медиа» → якорь
  `#media-storage`, «Админ-пак на Boosty». На Android/PWA карточка не
  рендерится (`canRunLocalServer`).
* Сборка релиза: `src-tauri/tauri.conf.json` не содержит `bundle.externalBin`;
  `build.rs` добавляет его в `TAURI_CONFIG` только при
  `SVYAZ_BUNDLE_SIDECAR=1`, поэтому `cargo check`/`dev` не падают на пустом
  `src-tauri/binaries/`. `scripts/build-windows-release.ps1` собирает
  `messeger-server`, кладёт `binaries/svyaz-server-<triple>.exe` и ставит
  флаг.
* Тесты: `crates/server/tests/setup_info_file.rs` (токен до/после claim,
  рестарт пишет файл без токена, админский network-эндпоинт,
  loopback `/api/node/local-network`), юнит-тесты `local_server.rs`
  (дефолты, нормализация, валидация, discovery, ротация лога, размер
  каталога) и игнорируемый smoke-тест с настоящим `svyaz-server`;
  `apps/client/tests/localServerStart.test.mjs` — 3 карточки, десктопный
  гейт, `showStartScreen`, нормализация домена, reachability, единственный
  `BOOSTY_URL`.

### 7.7 Федеративные E2EE-группы (stage 3A)

* Модель **Owner-Node**: у группы ровно один `owner_node_id`. Он
  авторитетен для состава, ролей (`owner`/`admin`/`member`), метаданных и
  `seq`; остальные узлы держат только проекцию. Клиент всегда ходит на свой
  узел и никогда — на чужого владельца.
* `chats.owner_node_id: Option<String>` (`NULL` — локальный чат,
  `Some(node_id)` — федеративная группа) и `chats.key_epoch` (поколение
  состава). Канонический `chat_id` новой федеративной группы —
  `fedgrp-<uuid>`; перевод локальной группы в федеративную сохраняет
  прежний `chat_id`, иначе `xor_key(shared, chat_id)` разойдётся.
  `ChatDto.owner_node_id`/`owner_node_name` заполняются в списке чатов.
* Удалённые участники — теневые `users` (`remote_node_id`) и `user_devices` с
  префиксом `<node_id>/<device_id>`; наружу отдаётся исходный `device_id`.
  `chat_member_keys` собирает устройства всех участников, включая
  удалённые, чтобы клиент заворачивал `msg_key` на каждое устройство.
* `group.*`-конверты S2S (подписанный Ed25519 транспорт из 7.2,
  `federation_outbox`/`federation_inbox`): `group.invite`,
  `group.state_sync`, `group.member_updated`, `group.key_distribution`,
  `group.submit`, `group.fanout`, `group.leave`, `group.edit`,
  `group.delete_for_everyone`, `group.reaction`, `group.read_receipt`.
  `GroupStatePayload` несёт канонические метаданные и весь список
  участников с ролями и устройствами; воркер outbox повторяет доставку с
  backoff и переживает рестарт.
* Анти-спуфинг: `group.submit` принимается только если
  `payload.sender_node_id == X-Svyaz-Node-Id` (иначе
  `403 federation_spoofed_sender`) и отправитель — активный участник
  (иначе `403 group_member_required`); `group.fanout` принимается только
  если `payload.owner_node_id == X-Svyaz-Node-Id` (иначе
  `403 federation_spoofed_owner`). `group.submit` проверяется **до**
  `accept_event`, чтобы подделка получила реальный 403, а не тихий
  `duplicate`. Forged `sender_username` сверяется с теневым
  `remote_node_id`.
* Владелец назначает монотонный `seq`; вставка идемпотентна по
  `message_id`, повторный `group.fanout` только переставляет `seq` у уже
  существующей строки. `reply_to` обязан принадлежать этой же группе.
* Приглашение уважает `dm_privacy` получателя: `contacts_only` →
  `403 recipient_private`; `trusted_nodes` — только свой узел и
  allowlist-пиры (`403 recipient_private`). Проверка стоит и на узле
  владельца, и на узле получателя (`group_invite_privacy_allows`).
* Медиа: `GET /api/federation/v1/blobs/:blob_id` разрешён, если у
  запрашивающего узла есть активный участник в группе-владельце blob;
  домашний узел скачивает по S2S, сверяет BLAKE3 и кэширует в локальный
  `BlobStore` по политике 2D. `relay::read_blob_for_node` пускает и
  федеративных участников группы (`node_has_chat_member`), по-прежнему
  запрещая прямые разведки чужих личных чатов.
* Кик/выход: владелец ставит `key_epoch + 1` и рассылает новое состояние;
  у исключённого узла удаляется вся проекция (`delete_chat`), у остальных
  следующее сообщение заворачивается только на оставшиеся устройства
  (долговременного group key нет — ключ живёт в per-message `E2eEnvelope`).
  Выход с member-узла идёт как `group.leave`; владелец сверяет
  `sender_node_id` и `username`.
* Настройки/переименование федеративной группы может менять только узел
  владельца: member-узел получает `403 group_owner_required`.
* `GET /api/chats/:id/federation-status` (`GroupFederationStatus`):
  `federated`, `owner_node_id`, `owner_node_name`, `reachable`,
  `pending_events`, `last_error`. Проверка пассивная — чужой узел не
  пингуется; `reachable=false`, когда последняя доставка в outbox
  провалилась или пир заблокирован. UI показывает неблокирующую подсказку
  «узел-владелец недоступен», а сообщения ждут в outbox.
* UI: `UserPicker` ищет одновременно локальных пользователей
  (`/api/users/search`) и gossip-каталог (`directory_search`) и показывает
  бейдж узла; выбранные `name@node` едут в `create_group_chat` как
  `memberHandles`/`members`, а `CreateGroupModal` разделяет локальные
  `inviteeIds` и удалённые handles. `GroupInfoModal` показывает
  «Владелец группы: …» и статус доступности; `Sidebar`/`ChatView` рисуют
  бейдж узла владельца (тот же `federation-mark`/`chat-head-node`, что и у
  федеративных DM). PWA (`WebEngine.createGroupChat`/`chatFederationStatus`)
  и Tauri повторяют те же команды.
* Тесты: `crates/server/tests/federation_groups.rs` — 3 узла (A владелец,
  B/C участники): create+sync с одним `chat_id`, обмен A/B/C с одинаковым
  `seq` и только шифртекстом во всех трёх БД, анти-спуфинг fanout/submit,
  приватность и отказ приглашения, кик с ротацией и удалением проекции,
  медиа B → A/C с проверкой BLAKE3 и `BlobStore`, недоступный C → outbox →
  рестарт → доставка; плюс существующие `group_e2e.rs`, `group_avatar.rs`,
  `delete_for_everyone.rs`.

### 7.8 Федеративные звонки (stage 3B)

* Сигналинг звонков — отдельная **быстрая полоса**: `POST
  /api/federation/v1/calls` (`federation::CALLS_PATH`). Подпись та же, что у
  S2S-транспорта (`X-Svyaz-Node-Id/Timestamp/Nonce/Signature/Sender-Url`,
  канонический payload `svyaz-s2s-v1`), но `federation_inbox/outbox` не
  используются: один запрос с таймаутом 4 с (`post_call_event`). Недоступный
  пир → `FederationError::RemoteUnreachable` → клиент сразу получает
  `remote_node_unreachable`, локальная комната гасится (`calls.abort`), в
  очередь ничего не попадает. Повторные сбои mid-call — только WS-ошибка.
* 1-на-1 (`call.*`): `call.offer` (`call_id`, `chat_id`, `caller/callee`,
  `kind`, `ice_servers`), `call.ringing`, `call.answer` (SDP + **свои**
  `ice_servers`), `call.ice`, `call.media_state`, `call.reject`, `call.busy`,
  `call.hangup`. Модель зеркальная: у каждого узла своя `CallManager`-комната с
  тем же `call_id`; на узле звонящего локальный пользователь `Joined`, теневой
  собеседник `Ringing`; на узле вызываемого — наоборот. `callpush::run` на
  `CallNote::Ended` досылает `call.hangup` пиру (`CallDto.peer_node_id`).
* Эфемерные TURN/ICE: `MediaState::call_turn_entries(call_id)` =
  `rest_credentials(secret, "call:<call_id>", CALL_TURN_TTL_SECS = 720)` +
  один открытый `stun:` на тот же UDP-порт. Креденшелы привязаны к звонку, а
  не к пользователю (не открытый прокси) и живут 12 минут. `CallDto.ice_servers`
  объединяются: свои в `call.offer`, креденшелы вызываемого — в `call.answer`,
  так что обе стороны могут релеить через любой из двух узлов при CGNAT.
  `CallDto.peer_node_id/peer_node_name` — для бейджа чужого узла в оверлее.
* Приём `call.offer`: `payload.sender_node_id` обязан совпасть с проверенным
  `X-Svyaz-Node-Id` (иначе `403 federation_spoofed_sender`); переписка обязана
  быть федеративным DM, отправитель не заблокирован, `request_state ==
  "none"` (иначе `403 request_pending`, комната не создаётся). Валидный
  offer поднимает устройства через WS `CallIncoming` + существующий
  `callpush` (FCM/APNs/WebPush). `hangup`/`reject`/`busy`/таймаут чистят
  комнаты на обоих узлах, история пропущенных/завершённых звонков не меняется.
* Групповые звонки в федеративных группах: **SFU и TURN живут только на
  `chats.owner_node_id`**. Member-узел свой SFU не поднимает, а форвардит
  сигналинг владельцу и зеркалит снимок участников. `group_call.*`
  (быстрая полоса, кроме `config` — он тоже быстрый): member → owner
  `join` (`chat_id`, `username`, `device_id`, SDP), `ice`,
  `renegotiate`/`media_state`, `leave`, `config`; owner → member `joined`
  (SDP answer, список участников, короткоживущие `ice_servers`), `state`,
  `sdp`, `evict`.
* Удалённые устройства в SFU владельца — синтетические сессии
  `fed:<node_id>:<device_id>` (`federation::fed_session_id`). `media::spawn_events`
  маршрутизирует `SfuEvent`/`SfuCommand`: локальные `session_id` → hub,
  `fed:` → S2S. Владелец фан-аутит `group_call.state` на **все** узлы с
  участниками чата (`remote_member_nodes`), поэтому баннер активного звонка
  виден и тому, кто ещё не подключился. Псевдо-`call_id` группового звонка —
  `group-<chat_id>` (общий TURN-креденшел на комнату).
* `GroupCallInfo` расширен `ice_servers`, `owner_node_id`, `owner_node_name`;
  `GET /api/chats/:id/call` на member-узле сначала забирает креденшелы
  владельца по `group_call.config`, чтобы клиент собрал peer connection с
  готовым TURN. `group_call.sdp`/`ice` двунаправленные: диспетчер сравнивает
  `payload.owner_node_id` с собственным `node_id` и вызывает либо owner-,
  либо member-обработчик.
* Анти-спуфинг групп: `group_call.join` принимается только от активного
  участника с доказуемым по подписи узлом (иначе `403 group_member_required`);
  `group_call.state`/`sdp`/`evict` — только с узла `chat.owner_node_id` (иначе
  `403 federation_spoofed_owner`). Кик участника во время звонка сразу убирает
  его устройства из SFU, закрывает медиа и шлёт `group_call.evict` на его узел
  (`Error{code:"group_call_evicted"}` + `GroupCallEnded`); выход последнего
  закрывает комнату и рассылает `state` с `reason: "ended"`.
* Клиент никогда не ходит HTTP/WS на чужой узел — только медиа-пакеты
  (DTLS-SRTP/WebRTC, TURN UDP) с короткоживущими креденшелами. `useCall.ts`,
  `useGroupCall.ts`, `groupCall.ts` (`mergeIceServers`) добавляют динамические
  `ice_servers` к локальным настройкам; `EngineEvent::CallError { code, message }`
  (коды `CALL_ERROR_CODES`, `is_call_error_code`) сбрасывает состояние звонка
  без залипшего оверлея, `EngineEvent::GroupCallConfig` доносит креденшелы
  владельца. UI: `IncomingCallModal`/`CallOverlay` показывают компактный бейдж
  `peer_node_name`, `GroupCallOverlay` — `SFU: <owner_node_name>`.
* Серверное состояние — `crates/server/src/fed_calls.rs`
  (`FederatedCallState`): `(chat, device) → session`, зеркало участников,
  владелец группы и на узле владельца `(chat, user) → RemoteDevice` для
  эвикта. Всё в памяти: рестарт узла завершает звонок на этом узле.
* Тесты: `crates/server/tests/federation_calls.rs` — (1) A↔B:
  offer → WS + эфемерные ICE/TURN → ringing → answer → ICE в обе стороны →
  hangup с очисткой комнат на обоих узлах; (2) `request_pending` на
  непринятом запросе и `federation_spoofed_sender` для чужой подписи;
  (3) 3 узла (A владелец, B/C участники): B join → SFU-комната и SDP answer с
  TURN владельца, `state` на A/B/C, C join → `ice`/`media_state`, кик C →
  эвикт из SFU и `group_call_evicted`, последний leave закрывает комнату;
  (4) C не может прислать `group_call.state` как владелец A, исключённый не
  входит в SFU; (5) выключенный узел → быстрый `remote_node_unreachable` и
  ни одной записи `call.*`/`group_call.*` в `federation_outbox`.

### 7.9 Переносимая личность и переезд узлов (stage 4A)

* **`IdentityRootKey`** — постоянный Ed25519-корневой ключ клиента
  (`crates/crypto`): `identity_pubkey` (base64), детерминированные
  `identity_id` и короткий отпечаток. Хранится только на устройствах
  пользователя и оборачивается мастер-ключом/кодом восстановления. Старые
  аккаунты, бэкапы и `recovery.rs`/`key_backup.rs` совместимы:
  `BackupPayload` получил опциональный `identity_root_secret`,
  `export_backup_with_root`/`wrap_identity_for_recovery_with_root` сохраняют
  прежние сигнатуры. Вход/restore лениво привязывает корень существующего
  аккаунта (`ensure_identity_bound`); аккаунт, привязанный к другому корню,
  не перезаписывается (предупреждение в лог).
* **Привязка к аккаунту.** Клиент подписывает корнем строку
  `svyaz-identity-bind-v1|<username>|<node_id>|<timestamp>` и передаёт
  `identity_pubkey`/`identity_bind_timestamp`/`identity_bind_signature` в
  `RegisterRequest`, `LoginRequest`, `LoginTwoFactorRequest`; отдельный путь —
  `POST /api/account/identity/bind` (`BindIdentityRequest`),
  `GET /api/account/identity/status` (`IdentityStatus`). Повторная привязка к
  другому ключу → `identity_already_bound` (клиент повторяет login/2FA без
  полей). `GET /api/federation/v1/users/:username/keys` и `DirectoryEntry`
  (v2 `svyaz-directory-entry-v2`, старый v1 читается) отдают
  `identity_pubkey` и `migration_cert`. Пиры закрепляют `identity_pubkey` в
  `remote_users` при первом resolve (`ensure_remote_user_with_identity`), а
  `DmMessagePayload.sender_identity_pubkey` позволяет закрепить ключ и по
  сообщению.
* **`MigrationCert`** (`svyaz-identity-migrate-v1`): `version`,
  `identity_pubkey`, `old_username`, `old_node_id`, `new_username`,
  `new_node_id`, `new_node_url` (без хвостового `/`), `migration_seq`
  (u64 ≥ 1, строго растёт), `issued_at`, `signature`. Канонический payload —
  `svyaz-identity-migrate-v1\n<version>\n<identity_pubkey>\n<old_username>\n<old_node_id>\n<new_username>\n<new_node_id>\n<new_node_url>\n<migration_seq>\n<issued_at>`.
  Подпись — только приватным корнем пользователя; ни старый, ни новый узел
  подделать её не могут.
* **Схема (аддитивно).** `users`: `identity_pubkey`, `migration_seq`,
  `migrated_to`, `migration_cert_json`; `remote_users`:
  `identity_pubkey`, `migration_seq`; `federation_directory_cache`:
  `identity_pubkey`, `migration_cert`; таблица
  `federated_chat_aliases(canonical_chat_id PK, local_chat_id, created_at)`.
* **Зашифрованный снимок аккаунта.** `AccountSnapshotData` несёт корневой
  ключ, X25519-идентичность/`device_id`, старый `username`/`node_id`/`node_url`,
  `migration_seq`, контакты (canonical `user@node_id`, закреплённый
  `identity_pubkey`, `node_url`, локальный alias), принятые direct-чаты и
  федеративные группы (`chat_id`, `owner_node_id`, `owner_node_url`,
  `key_epoch`). Шифрование — Argon2id + XChaCha20-Poly1305
  (`encrypt_account_snapshot`/`decrypt_account_snapshot`,
  `encrypt_account_snapshot_with_recovery_key`/`..._with_recovery_key`,
  `derive_snapshot_key`); экспорт требует пароль не короче
  `BACKUP_MIN_PASSWORD` (8), неверный пароль при импорте ничего не меняет в
  профиле. Импорт восстанавливает корень и устройство, метаданные прежнего
  аккаунта и собирает `migration_peer_hints` из узлов контактов и владельцев
  групп.
* **Сценарий A (штатный переезд).** На новом узле создаётся аккаунт с тем же
  корнем и bind-подписью; затем старый узел получает
  `POST /api/account/migrate-out` (`MigrateOutRequest`): проверяются подпись
  сертификата, привязка `identity_pubkey`, совпадение `old_username` и
  `old_node_id` с вызывающим/текущим узлом, `new_node_id != old_node_id` и
  `migration_seq >` текущего; узел ставит `migrated_to`, сохраняет сертификат
  и рассылает `identity.migrated` через `federation_outbox` (плюс быстрая
  попытка доставки; `MigrationNodeStatus.status` — `confirmed` или
  `queued`). `POST /api/account/migrate-in` на новом узле проверяет
  `new_username`/`new_node_id` и монотонный `migration_seq`, сохраняет
  сертификат и уведомляет подсказки `peers` и целевые узлы; неизвестные пиры
  резолвятся через `resolve_migration_peer`.
* **Сценарий B (аварийное восстановление).** Старый узел недоступен: снимок
  импортируется на чистом профиле (или восстанавливается по ключу/фразе),
  аккаунт регистрируется/входит на новом узле с тем же корнем;
  `issue_migration_cert` при `new_node_id == current_node_id` берёт старые
  `migration_old_*` из снимка и `seq = old_seq + 1`, после чего
  `migrate-in` с `migration_peer_hints` рассылает `identity.migrated`
  напрямую, без участия старого узла.
* **Проверка на пире (`identity.migrated`).** S2S-отправитель подписи должен
  быть `old_node_id` или `new_node_id`; `old_node_id != new_node_id`; подпись
  сертификата проверяется (`BadSignature` → `403 federation_bad_signature`);
  повтор `event_id` через `federation_event_seen` → `200 duplicate`; теневой
  пользователь ищется по `identity_pubkey`/старому/новому handle. Нет
  закреплённого ключа → `409 identity_not_pinned` (автопереключения нет);
  ключ или handle не совпадает → `403 identity_mismatch`;
  `cert.migration_seq <= shadow.migration_seq` → `409 migration_replayed`.
  До `accept_event` подтверждается принадлежность нового узла
  (`confirm_migration_new_owner`: подписанный S2S-ответ или свежие ключи;
  недоступность → `IdentityUnconfirmed`). После проверки —
  `handle_identity_migrated`: тот же `user_id`, новый canonical
  `new_username@new_node_id`, новые устройства/аватар, история и локальный
  `chat_id` прежнего DM сохраняются (канонический `fed-` id и старый id
  алиасятся в `federated_chat_aliases`), новый PoW/«Запросы» не нужны,
  E2EE продолжается с новыми устройствами, старая история читается. Пиру
  отправляется WS `ContactMigrated` (`chat_id`, `contact_id`, `old_handle`,
  `new_handle`, `old/new_node_id`, `old/new_node_name`, `migration_seq`).
  Событие `identity.chat_rebind` переносит сведения о DM-контакте новому
  владельцу (проверка сертификата и привязки, создание direct-чата без
  «Запросов»/PoW).
* **Федеративные группы.** Валидный `identity.migrated` о переезде
  не-владельца обновляет адрес участника на Owner-Node, поднимает
  `key_epoch`, рассылает `group.member_updated`/новое состояние и доставляет
  ключи новым устройствам; группа остаётся доступной на новом узле.
* **Клиент и PWA.** `Engine`: `identity_root_public_key`,
  `identity_root_fingerprint`, `identity_root_id`, `identity_root`,
  `identity_status`, `bind_identity`, `build_account_snapshot`,
  `export_account_snapshot[_with_recovery_key]`,
  `apply_account_snapshot`, `import_account_snapshot[_with_recovery_key]`,
  `migration_peer_hints`, `issue_migration_cert`, `migrate_out`,
  `migrate_in[_with_hints]`. Tauri-команды: `portable_identity_root`,
  `identity_status`, `bind_identity`, `export_account_snapshot`,
  `export_account_snapshot_with_recovery_key`, `import_account_snapshot`,
  `import_account_snapshot_with_recovery_key`, `migration_peer_hints`,
  `issue_migration_cert`, `account_migrate_out`, `account_migrate_in` (все
  тяжёлые — `async` + `blocking`). PWA повторяет через `WebEngine`,
  `commands.ts`, `crypto.ts` и WASM (`generateIdentityRoot`,
  `deriveIdentityRootPublic`, `identityRootFingerprint`, `identityRootId`,
  `signIdentityBind`, `signMigrationCert`, `verifyMigrationCert`,
  `encrypt/decryptAccountSnapshot*`, `exportBackupWithRoot`,
  `wrapIdentityForRecoveryWithRoot`). `ContactMigrated` обновляет чат в
  SQLite/IndexedDB (`peer_node_id`, `peer_node_name`, title, только
  `kind='direct'`) и эмитит `chats` + `contact_migrated`.
* **UI.** `SecuritySettings.tsx` — блок «Переносимая личность и переезд»:
  отпечаток и копирование, статус привязки, экспорт/импорт зашифрованного
  снимка паролем или ключом восстановления, мастер переезда «Снимок →
  Старый узел → Новый узел → Импорт → Подтверждение» со статусами узлов
  `confirmed`/`queued`; `SettingsScreen` прокидывает `onChangeNode`.
  `ChatView.tsx` показывает компактную системную плашку «Собеседник
  переехал на узел `<new_node_name>` — криптографическая подпись личности
  подтверждена» без сброса истории и нового запроса.
* **Тесты.** `crates/server/tests/portable_identity.rs` — 5 сценариев:
  (1) штатный A→C с Бобом на B (перепривязка E2EE без «Запросов»/PoW);
  (2) DR при выключенном A; (3) старый узел без приватного корня не может
  подделать переезд (`403`), незакреплённый контакт не переключается;
  (4) replay/rollback `migration_seq` отвергаются на API и на пире;
  (5) переезд участника федеративной группы B→C (Owner-Node меняет
  `key_epoch`, рассылает состояние и доставляет ключи новым устройствам).
  `crates/client-core/tests/portable_identity.rs` — снимок туда-обратно,
  неверный пароль, ключ восстановления, peer hints, graceful-переезд через
  `Engine`. `apps/client/tests/portableIdentity.test.mjs` — UI, типы, PWA
  parity и WASM-фасад; файл добавлен в `package.json` → `scripts.test`.
* **Инварианты.** Приватный корень и пароль/ключ снимка никогда не уходят на
  сервер и не логируются; сервер лишь проверяет подписи и хранит
  сертификат. Пиры не переключают незакреплённую личность автоматически,
  `migration_seq` монотонен, старые аккаунты/бэкапы читаются, локальная
  история чата при переезде не сбрасывается.

### 7.10 Узлы-мосты для домашних серверов за CGNAT (stage 4B)

* `crates/server/src/bridge.rs` — конфигурация, допуск и `BridgeRegistry`;
  `bridge/transport.rs` — исходящий туннель, HTTP/2 и публичный прокси.
  На VPS `SVYAZ_BRIDGE_ENABLED=false` по умолчанию, `SVYAZ_BRIDGE_MODE=allowlist`
  (или `open`). В настройках «Узел-мост (помощь домашним узлам)» включить
  мост и добавить `node_id` домашнего узла. `open` допускает любой узел с
  валидной подписью; удаление из списка в этом режиме не запрещает вход.
* Дома: `SVYAZ_BRIDGE_UPSTREAM_URL=https://<VPS>` или
  `--bridge-upstream-url https://<VPS>` включает клиент; env-флаг
  `SVYAZ_BRIDGE_CLIENT_ENABLED` задаёт его явно. Только HTTPS без пути,
  HTTP и частные адреса — для тестов с `SVYAZ_FEDERATION_ALLOW_PRIVATE_NET=1`.
  Админские `GET/PATCH /api/admin/bridge/settings` сохраняют настройки
  в `node_settings` (ключ `bridge`, приоритет над начальными значениями).
  `GET/POST/DELETE /api/admin/bridge/nodes` — `bridge_allowed_nodes`, тело
  `{node_id,label?}`, статус, время и счётчики текущего сеанса. В allowlist
  отзыв допуска или выключение моста сразу закрывает туннель.
* Домашний сервер проверяет подписанный `/api/node/info` VPS и открывает
  `GET /api/bridge/v1/connect` (WSS). Заголовки `X-Svyaz-Node-Id`,
  `X-Svyaz-Public-Key`, `X-Svyaz-Timestamp`, `X-Svyaz-Nonce`, `X-Svyaz-Signature`.
  Ed25519 ключом дома подписана строка
  `svyaz-bridge-connect-v1|<home_node_id>|<bridge_node_id>|<unix_seconds>|<nonce>`.
  Мост пересчитывает id по публичному ключу; допуск ±300 с, одноразовые
  `(id,nonce)` в памяти до окончания окна (до 16 384 записей). Новый сеанс
  заменяет старый. Ping каждые 15 с, таймаут тишины 60 с, повтор 1–60 с
  с удвоением. Отказ `403 bridge_disabled` / `bridge_not_allowed`,
  недоступный адрес — `503 bridge_target_offline`.
* Публичная база `https://<VPS>/bridge/<home_node_id>`. На обратном прокси
  сохранить путь и query, поддержать Upgrade на обоих WS-маршрутах, выставить
  подходящие таймауты и лимит загрузки. Wildcard DNS не требуется.
  Бинарные WS-сообщения несут HTTP/2; `/ws` — extended CONNECT (RFC 8441).
  До 256 домов, 64 потоков на туннель, 64 КиБ на внешний WS-фрейм/сообщение,
  заголовки H2 до 32 КиБ, тело до 512 МиБ с потоковой передачей, 60 с до
  заголовков и между порциями тела. Лимиты конкретных API действуют и дома.
  Только `/api/*` и `/ws`, кроме локальной диагностики и вложенного connect;
  Axum `oneshot` без локального TCP. S2S подписывает `/api/federation/v1/…`
  с query, **без** `/bridge/<id>`; мост снимает только этот префикс,
  сохраняет подпись, тело и `X-Svyaz-*`. Нативный клиент использует HTTPS/WSS.
* `bridge_status`: `disabled/connecting/connected/rejected/error`,
  `bridge_public_url`, `bridge_error` и `node_id` доступны в сетевой
  диагностике. Без публичного UPnP подключение даёт `public_bridge`;
  свой публичный URL и UPnP приоритетнее моста для инвайтов и S2S.
  Каталог дополнительно публикует адрес моста. Sidecar передаёт
  `local_server.json.bridge_upstream_url` при старте; настройки действующего
  узла меняются через `admin_bridge` (`async` + `blocking`).
* **Граница доверия:** E2EE-конверты и зашифрованные медиа идут без
  расшифровки, ключи узла не передаются. TLS завершается на VPS: оператору
  доступны HTTP-данные входа, токены и метаданные. TOFU проверяет id и ключ
  в подписанном ответе, но не шифрует весь HTTP-сеанс. Использовать доверенный
  VPS. Все пути имеют один origin: код PWA и статику раздаёт сам VPS
  (`SVYAZ_WEB_DIR`), IndexedDB и TOFU-пин разделены по префиксу дома.
* Проверки: `crates/server/tests/bridge_relay.rs` (три узла, подпись, replay,
  перезапуск, отзыв, WS, E2EE DM, медиа и Range), `bridge_prefix_survives_http_and_ws`
  и `apps/client/tests/nodeSetup.test.mjs`.

### 7.11 Гостевые звонки, политики и «Админ-пак» (этап 5)

* Ссылки выдаёт узел-владелец активной групповой SFU-комнаты (`room_id`
  равен `chat_id`). Участник звонка или админ: `POST /api/calls/{room_id}/guest-links`
  с `ttl_minutes` (1–10080), `max_uses?` и `label?`, `GET` там же — активные
  ссылки и счётчики, `DELETE …/{id}` — отзыв. В `call_guest_links` сохраняется
  только SHA-256 токена. Исходная ссылка есть только в ответе создания.
* PWA: `/join/{token}` или `/bridge/{node_id}/join/{token}` загружает
  `GuestCall` без обычного движка, хранилища аккаунта и диагностики. На
  прокси отключать журналирование путей с токенами. `GET /api/guest/calls/{token}`
  проверяет приглашение, `POST …/join` с `display_name` атомарно расходует
  вход и выдаёт JWT EdDSA (`role=guest`, `room_id`, `guest_id`, имя и `exp`
  в Unix-секундах, срок 1 час). Отзыв ссылки запрещает новые входы.
* JWT в памяти: Bearer только для `GET /api/guest/rooms/{room_id}/ice`;
  `/ws/guest/{room_id}` принимает `{token}` первым кадром, далее только
  `group_call_join/sdp/ice/state/leave` своей комнаты. Отдельная очередь
  сигналинга без регистрации в Hub. Остальные API с гостевым Bearer —
  `403 guest_forbidden`. Мост поддерживает Upgrade и extended CONNECT для
  гостевого WS. Карточка `guest:` помечена «Гость». DTLS-SRTP заканчивается
  на SFU, SFrame-ключа нет. Прямые звонки 1-на-1 не имеют SFU-комнаты.
* `GET/PATCH /api/admin/policies`: `node_settings.policies` — JSON с
  `registration_mode` (`open/invite_only/closed`), `guest_calls_enabled`
  (по умолчанию true), `max_upload_mb` (1–200 МиБ), `max_users?`,
  `media_retention_days?` (GC удаляет байты, оставляет отметку об истечении)
  и `federation_policy` (`disabled/open/allowlist/blocklist`). До первой
  настройки действуют параметры запуска. `GET/POST/DELETE /api/admin/federation/rules`
  управляют `federation_rules` по `target` (домен или node_id), `rule_type`
  (`allow/block`), `note`, `created_at`. DELETE принимает `{target}`. Блок
  приоритетнее разрешения, проверка на приёме и отправке S2S.
* `GET/PATCH /api/admin/branding`: `display_name`, `description`,
  `rules_markdown` (React без raw HTML), `accent_color` (#RRGGBB),
  `logo_url`, `support_url` (HTTPS), `support_label`. `POST …/branding/logo`
  принимает PNG/WebP/JPEG до 2 МиБ, перекодирует как JPEG, выдаёт через
  `/api/node/logo`. Публичный `/api/node/info` добавляет `branding` и четыре
  поля `policies` (без лимита пользователей и TTL). `profile_signature` —
  Ed25519 над `svyaz-node-profile-v1`, подписью v1 и двумя компактными JSON
  (`policies`, затем `branding`, ключи по алфавиту), разделитель LF.
* Настройки → «Политики и Админ-пак»: семейный, игровой и публичный
  пресеты с предпросмотром. `GET /api/admin/pack/export` и `POST …/pack/import`:
  `{policies,branding,federation_rules}`. Импорт транзакционный, профиль
  переносит ссылку на локальный логотип, не байты. Нет учётных записей,
  ключей, паролей, токенов, параметров моста и журнала. `admin_audit_log`
  хранит id, actor_user_id, action, target, details_json и created_at;
  `GET /api/admin/audit-log?limit=20&before=<id>` — от новых к старым.
  Записываются настройки, импорт, правила, мост, бан/разбан и отзывы.
  Нативный `node_management` — async + blocking, фиксированный список путей.
* Проверки: `cargo test -p messeger-server --test stage5_policies_and_guests`,
  `guestLinks.test.mjs`, `guestRender.test.mjs`, `pack.test.mjs`, `nodeSetup.test.mjs`.

### 7.12 Правовые документы и независимые обновления (этап 6)

* **Правовые документы узла.** `node_settings.legal` (через
  `policies::LEGAL_KEY`) хранит `terms_markdown`, `privacy_markdown`,
  `contact`, `require_acceptance`, `version`. `version` принадлежит серверу:
  PATCH игнорирует присланную версию и увеличивает её только при изменении
  тела (`next_legal_version`). RU-шаблоны разделяют ответственность оператора
  узла и автора ПО. `require_acceptance` по умолчанию `false`, пресет
  «Публичный узел» включает его.
* Публично `GET /api/node/legal` (`LegalDocuments`); документы также
  проксируются мостом под `/bridge/<node_id>/api/node/legal`. Админски
  `GET|PATCH /api/admin/legal` (тело — `Legal`), запись `legal.update` в
  `admin_audit_log`. `GET /api/node/info` добавляет `legal` (сводку) и
  подписывает четырёхчастный `svyaz-node-profile-v1`
  (`signature|policies|branding|legal`); старые клиенты проверяют три части.
  Правовые документы входят в `GET /api/admin/pack/export` / `import`
  (`Pack.legal` — `Option<Legal>`: экспорт stage 5 не затирает документы
  шаблонами), импорт транзакционный и аудируется.
* **Согласие.** `users.legal_accepted_version` / `legal_accepted_at`
  (аддитивная миграция, `UserDto`). При `require_acceptance=true`
  `POST /api/auth/register` требует `accepted_legal_version`, равный текущей
  версии, иначе `400 legal_acceptance_required`; `POST
  /api/account/accept-legal { version }` принимает только текущую версию
  (`409 legal_version_mismatch`).
* **Проверка обновлений узла.** `GET /api/admin/update-check` — только по
  действию админа, фоновых запросов нет. `ServerConfig.update_feed_url`
  (env `SVYAZ_UPDATE_FEED_URL`) по умолчанию
  `DEFAULT_UPDATE_FEED_URL` = GitHub Releases `latest.json`. Правила:
  строго `https://`, без credentials, редиректы перепроверяются, SSRF-фильтр
  (`update_allow_private_net` — только тесты/разработка, env
  `SVYAZ_UPDATE_ALLOW_PRIVATE_NET`), лимит 512 КиБ. Секция `server` (или
  корень) даёт `version`/`notes`/`url`/`sha256`; ответ
  `UpdateCheckResponse { current_version, latest_version, update_available,
  release_url, notes, sha256 }`.
* **Манифест `latest.json`** — формат Tauri updater (`version`, `notes`,
  `pub_date`, `platforms` с `signature`/`url`) плюс секции `server` и
  `android` (`version`, `url`, `sha256`, `notes`). Собирается
  `scripts/release-manifest.mjs` из артефактов workflow. Клиентский
  `apps/client/src/updateFeed.ts` чист: `parseUpdateManifest` (semver,
  HTTPS, sha256), `pickManifestAsset`, `resolveAppUpdate` (только строго
  новее), `isInstallableAsset`; тесты — `updateFeed.test.mjs`.
* **Desktop.** `tauri.conf.json plugins.updater` содержит placeholder
  `pubkey` и default `endpoints` (локальные build/check не падают; оператор
  заменяет ключ). Tauri-команда `check_app_update` (`async`, GET манифеста) и
  `download_app_update` (`Engine::download_update_from`: абсолютный URL,
  только HTTPS или loopback, безопасное имя, SHA-256). Настройки «О приложении
  и обновлениях»: тумблер автопроверки (`auto_update_check=0` — ноль фоновых
  запросов), источник `update_feed_url`, версии, notes, sha256, установка.
* **Android.** Та же проверка по манифесту; APK показывается с SHA-256 и
  скачивается по HTTPS через системный браузер. **PWA** — плашка «Доступна
  новая версия» по событию `svyaz-node-sw-update` (`skipWaiting` + reload).
* **Релиз.** `.github/workflows/release.yml` по тегу `v*` (и
  `workflow_dispatch`): Linux x86_64/aarch64, PWA-архив, Desktop Tauri,
  Android APK, `SHA256SUMS.txt`, `latest.json`, публикация релиза. Desktop и
  Android пропускаются, если нет подписных секретов, — форк без них не
  падает. `SECURITY.md` — раскрытие уязвимостей и модель угроз (включая
  границу моста §7.10 и DTLS-SRTP гостевых звонков);
  `docs/RELEASE_CHECKLIST.md` — единый чек-лист тега.
* Проверки: `cargo test -p messeger-server --test stage6_legal_and_updates`,
  `updateFeed.test.mjs`, `stage6Legal.test.mjs`, `nodeSetup.test.mjs`
  (4-частная подпись профиля).

## 8. Подсистемы

**Транспорт.** Пакеты `[salt][AEAD(pad_len‖payload‖padding)]` ≤1240 байт
без QUIC-сигнатур, неверный ключ молча отбрасывается. Сервер:
`DPI_UDP_LISTEN`, `DPI_TRANSPORT_KEY` (или `<DATA_DIR>/dpi_transport.key`),
пиннинг сертификата по BLAKE3; `GET /api/transport` отдаёт конфиг, тот же
hyper-роутер обслуживает REST, чанки, `Range` и `/ws`.

**TURN и SFU.** `TURN_ENABLED`, `TURN_BIND_ADDR`, `TURN_PUBLIC_IP`,
`TURN_REALM`, `TURN_SECRET`, `TURN_RELAY_PORT_MIN/MAX`; `SFU_BIND_ADDR`
(пусто — выкл.), `SFU_PUBLIC_IP`, `SFU_MAX_PARTICIPANTS`. Учётка TURN —
`<unix_expiry>:<user_id>` + HMAC-SHA1, nonce stateless, rate-limit per-IP.
SFU — ICE-Lite, предлагает первым, потоки в msid `svyaz-<PeerId>`, ротация
DTLS раз в 15 дней. Грабли: без `Input::Timeout` от pump каждый раунд
`str0m` не начнёт ICE.

**Аудио.** `audio-engine`: 48 кГц моно, кадры 10 мс, high-pass, soft clip,
`nnnoiseless` (прогрев 6–8 с), Opus через `unsafe-libopus`; Android — AAudio
(28+, `PCM_Float`/`PCM_I16` + `catch_unwind`), web — `getUserMedia`.

**Нативные звонки (бета).** 7 команд `native_call_*` — `async` +
`blocking()`, события `"native_call_event"` с монотонным `session_id`.
`audio_native_calls = false` по умолчанию; ICE не встал за 7 с —
автофолбэк на WebRTC. Холодный трей не закрывает окно при
`CALL_ACTIVE || has_native_call()`; на Android сессия гасится в
`RunEvent::Exit`. В групповом звонке `transceiver.direction = "sendonly"`
до `createAnswer()`, а `<RemoteAudio>` выше `if (minimized)`.

**Медиа.** Фото чистятся от EXIF/GPS и сжимаются (`media-sanitize`, 2048 px,
q82; аватар ≤512 px); рядом генерируется ≈320 px превью (`sanitize_preview`).
Голос — MP4/AAC, иначе WAV 16 кГц; кружок — MP4 H.264, иначе WebM; MIME — по
magic bytes, `<video>` — `playsInline`. Сервер хранит шифртекст в BlobStore по
политике хранения; превью — отдельный blob с `is_preview = 1`.

**Аватары и хвост ленты.** `Avatar` сам рендерит круглый `.avatar` — внешнюю
`.avatar`-обёртку не ставить. `feedTail.ts` (`feedDetached`) держит кнопку
`↓` видимой после прыжка в старую историю.

**Windows.** Холодный трей: закрытие при `cold_tray=1` уничтожает WebView
(кроме `CALL_ACTIVE || has_native_call()`), движок и WS живут. Тосты —
окно `toast` через `ShowWindow(SW_SHOWNOACTIVATE)`. Апдейтер —
`tauri-plugin-updater` + NSIS; автозапуск — `HKCU\...\Run\SvyazNode`.
Шапка — `decorations: false`, `WindowTitleBar.tsx` 28 px; все `position:
fixed` оверлеи сдвигают верх на `var(--titlebar-height)`.

**Android.** FCM data-сообщения (`call_incoming`, `call_ended`,
`message_new`), канал звонков с `fullScreenIntent`, foreground-сервис
`remoteMessaging`. Мастер разрешений — `AndroidPermissionsWizard` (флаг
`svyaz-node-android-perms-done-v1`). `build-android-release.ps1` ставит
`minSdk = 28`, линкует API-28 `libaaudio.so`, проверяет `NEEDED`,
`sdkVersion:'28'`, пакет `app.svyaz.node` и схему `svyaz-node`.

**iOS PWA.** Safe-area у регионов (`--safe-top`, `--safe-bottom`), `.app` —
`position: fixed; inset: 0`, клавиатура — `--keyboard-offset`; высоты —
`100dvh`; запись без timeslice, `play()` в жесте; `videoNoteProgress.ts`
берёт `duration_ms`, когда `video.duration` — `NaN`/`0`.

* Каналы и админы. Посты только у admin, комментарии у всех (если
  включены) и не попадают в ленту/unread. `SUPER_ADMIN_USERNAMES` пуст по
  умолчанию — узел не должен приезжать с чужим аккаунтом в админах.
  Встроенный канал — «Объявления узла» (владелец — местный админ,
  `SVYAZ_ANNOUNCEMENTS_ENABLED`, по умолчанию вкл.).

## 9. Точки размещения `BOOSTY_URL`

Ссылка на поддержку живёт **ровно в одной константе** и нигде не
дублируется литералом:

1. `apps/client/src/support.ts` — `export const BOOSTY_URL = "https://boosty.to/svyaz";`
   (единственный источник; рядом `SUPPORT_TITLE` = «Наш Boosty»,
   `SUPPORT_TEXT`, `SUPPORT_CTA`).
2. `apps/client/src/components/SupportProject.tsx` — `SupportProjectLink`
   (href и обработчик внешнего браузера), модалка «Наш Boosty», карточка
   `SupportProjectCard` и `BoostyPerksCard` («Связь на Boosty») берут
   URL/тексты из `support.ts`.
3. `apps/client/src/components/Sidebar.tsx` — кнопка-пилюля «Наш Boosty»
   внизу списка чатов (открывает модалку, наружу не ходит).
4. `apps/client/src/components/SettingsScreen.tsx` — монтирует
   `<SupportProjectCard />` и `<BoostyPerksCard />` в разделе настроек
   (девлоги, ранние беты, темы, Админ-пак).
5. `apps/client/src/components/CreateServerWizard.tsx` — «Не хочу
   разбираться сам» и кнопка «Настроить сервер под ключ (Boosty)»
   (stage 1C).
6. `apps/client/src/components/LocalServerPanel.tsx` — блок «Админ-пак на
   Boosty» (автобэкапы и мониторинг сервера) в карточке «Мой сервер».
7. `crates/server/src/download_page.rs` — `const BOOSTY_URL` на публичной
   странице `/download` (сервер рендерит её сам, поэтому константа есть и
   в Rust).
8. `deploy/svyaz-server.service.example` (поле `Documentation`) и
   `README.md` — операторские документы; меняются вместе с константой.

Правила: кнопка называется **«Наш Boosty»**; никаких «Поддержать проект»,
Сбера, банковских ссылок, попапов при старте и навязчивых напоминаний.
Клиент открывает ссылку только через `openExternal` (системный браузер),
WebView никуда не навигируется. `apps/client/tests/*` не должны содержать
старых платёжных URL, а `boosty.to` встречается только в `support.ts`
(проверяется `tests/localServerStart.test.mjs`).

## 10. Развёртывание узла (шаблон)

* Одна команда на Ubuntu/Debian: `curl -fsSL https://<узел>/install.sh | sudo bash`
  (или `deploy/install.sh`): определяет `x86_64`/`aarch64`, скачивает
  `svyaz-server-linux-<arch>` из `SVYAZ_RELEASE_URL`, создаёт
  `svyaz`/`/var/lib/svyaz`/`/etc/svyaz/server.env`, ставит unit и печатает QR
  первой настройки. Адрес спрашивается только на TTY (с подсказкой внешнего
  IP); `SVYAZ_PUBLIC_URL=…` делает установку неинтерактивной и попадает в
  env-файл до старта. `--print-setup` вызывается с теми же `SVYAZ_*`
  переменными, что и сервис, поэтому QR всегда на нужном порту/адресе.
* Обновление/повторный запуск идемпотентны: env-файл не перезаписывается,
  порт и `SVYAZ_PUBLIC_URL` из него переиспользуются.
* Формат серверных релизов (контракт `install.sh` и
  `.github/workflows/release-server.yml`): голые musl-бинарники
  `svyaz-server-linux-x86_64` и `svyaz-server-linux-aarch64`, архив PWA
  `svyaz-web-dist.tar.gz` (распаковывается в корень веб-каталога) и
  `SHA256SUMS.txt`. Workflow собирает их `cargo zigbuild`; по тегу `v*`
  публикует в GitHub Release (`releases/latest/download`), по
  `workflow_dispatch` — только артефакты прогона. `install.sh` не требует
  веб-архив: без него ставится только бинарник, с ним — распаковывает в
  `/opt/svyaz/web` и дописывает `SVYAZ_WEB_DIR` в `server.env` (идемпотентно);
  если релиз отдаёт `SHA256SUMS.txt`, скачанные файлы проверяются по нему.
* CI: `.github/workflows/docker.yml` собирает `Dockerfile` на Linux-раннере
  (`docker/build-push-action`, `push: false`, кэш `type=gha`) на `push`/`pr`
  при изменениях `Dockerfile`, `.dockerignore`, `Cargo.*`, `crates/**`,
  `apps/client/**` (без `src-tauri/**`, тестов и собранных `dist*`) и по
  `workflow_dispatch`.
* Docker: `Dockerfile` (три этапа: Rust → `node:22-slim` собирает
  `dist-web` → `debian:bookworm-slim`; non-root `svyaz`, том
  `/var/lib/svyaz`, порты 8443/tcp, 3578/udp, 3579/udp);
  `ENV SVYAZ_BIND=0.0.0.0`, `SVYAZ_PORT=8443` (строго равен `EXPOSE`),
  `SVYAZ_DATA_DIR=/var/lib/svyaz`, `SVYAZ_WEB_DIR=/usr/share/svyaz/web`
  (PWA уже внутри образа); публичный домен передаётся как
  `-e SVYAZ_PUBLIC_URL=https://…`. `.dockerignore` убирает
  `.cargo`/`target`/`node_modules`/`dist*`/`src-tauri/{target,gen}` — `.cargo`
  содержит Windows-путь `target-dir` и ломает сборку в образе, а локальные
  бандлы и `gen/` не должны попадать в контекст.
* Сборка сервера — локально, на узле Rust не ставить:
  `cargo zigbuild --release -p messeger-server --target x86_64-unknown-linux-musl`
  (бинарник `svyaz-server`).
* Раскладка: `/opt/svyaz/svyaz-server`, `/opt/svyaz/web` (`pnpm build:web`),
  `/etc/svyaz/server.env` (0640), `/var/lib/svyaz` (SQLite, `blobs`,
  `tmp_relay`, `releases`).
* Unit — `deploy/svyaz-server.service.example`: `SVYAZ_BIND=127.0.0.1`,
  `SVYAZ_PORT=8443`, `SVYAZ_DATA_DIR=/var/lib/svyaz`, `MemoryMax=256M`,
  `ProtectSystem=strict`.
* TLS терминирует nginx (или другой прокси) на 443 и проксирует `/` и `/ws`
  на `127.0.0.1:8443`; UDP-порты `3578/3579` и relay-диапазон открываются
  в фаерволе.
* Env: `SVYAZ_BIND`/`_PORT`/`_DATA_DIR` — основные (они же в шаблонах),
  `MESSENGER_*` и `MESSEGER_*` — алиасы для совместимости. CLI сервера:
  `--bind-host`/`--bind` (= `SVYAZ_BIND_ADDR`), `--port`, `--data-dir`,
  `--setup-info-file` (= `SVYAZ_SETUP_INFO_FILE`, stage 1C),
  `--print-setup`, `--help`. Операторские
  имена: `SVYAZ_NODE_NAME`, `SVYAZ_REGISTRATION_MODE`,
  `SVYAZ_UPNP_ENABLED` (дефолт `false`; desktop-sidecar ставит `1`),
  `SVYAZ_ANNOUNCEMENTS_ENABLED`, `SVYAZ_PUBLIC_URL`, `SVYAZ_WEB_DIR`
  (всегда читается первым; `MESSEGER_WEB_DIR`/`MESSENGER_WEB_DIR` — алиасы),
  `SVYAZ_FEDERATION_MODE` (`off`/`allowlist`/`open`),
  `SVYAZ_FEDERATION_ALLOW_PRIVATE_NET` (только для разработки/tests),
  `SVYAZ_DIRECTORY_PUBLIC` (дефолт `false`; дальше переключается в админке),
  `SVYAZ_DIRECTORY_SYNC_INTERVAL_SECS` (3600), `SVYAZ_DIRECTORY_TTL_SECS`
  (86400), `SVYAZ_DIRECTORY_CACHE_MAX` (50000), `SVYAZ_POW_DIFFICULTY_BITS`
  (19), `SVYAZ_MEDIA_RETENTION_MODE` (`max_disk_gb`/`ttl_days`/`forever`),
  `SVYAZ_MEDIA_MAX_DISK_GB` (10), `SVYAZ_MEDIA_TTL_DAYS` (90);
  алиасы `MESSEGER_*` (`PUBLIC_URL`, `WEB_DIR`, `REQUIRE_INVITE`, `TURN_*`,
  `APNS_*`, `VAPID_*`, `BOOTSTRAP_INVITE`, `SUPER_ADMIN_USERNAMES`). Секреты —
  только в `server.env` на узле. При старте сервер пишет `web UI : <path>`
  либо `WARN`, если в указанном каталоге нет `index.html`, и `web UI :
  disabled`, если переменная не задана.
* Пустая БД: первый пользователь без инвайта становится админом.

## 11. Версии и релизы

Текущая версия — **0.6.2** (`versionCode 6002`). Бампать синхронно:
`Cargo.toml` + `Cargo.lock` (записи `messeger-*`); `crates/crypto-wasm/Cargo.toml`
+ его `Cargo.lock`; `package.json`, `src-tauri/tauri.conf.json`;
`gen/android/app/tauri.properties`; `public/sw.js` (`svyaz-node-<v>`),
`index.html`, `manifest`, `src/web/push.ts`, `src/web/commands.ts` — иконки
`?v=<v>`; `src/web/engine.ts` (`APP_VERSION`); тесты `crates/server/tests/*`.

Релизы:

* `scripts/build-windows-release.ps1 -ServerUrl https://<узел>` — NSIS +
  `TAURI_SIGNING_*`; ключ апдейтера в `.secrets/` (не терять).
* `scripts/build-android-release.ps1 -ServerUrl https://<узел>` — arm64
  APK, keystore в `.secrets/` (**не терять**).
* Апдейтер в `tauri.conf.json` пуст по умолчанию: после
  `pnpm tauri signer generate` оператор вписывает свой `pubkey` и
  `endpoints` (`https://<узел>/api/releases/windows/latest.json`).

## 12. Грабли

* Не держать guard БД через сеть/`.await`; WAL, `busy_timeout`, Argon2 —
  только `spawn_blocking`.
* `ensure_device_key_published` после входа/restore: без ключа устройство
  ломает отправку во все чаты (`NoWrappedKey` ≠ `IntegrityError`).
* Догрузка (`catchUp`/`catch_up_all`) — после каждого открытия WS, restore
  и возврата вкладки; `last_seq` только по подтверждённым.
* `listen` событий Tauri должен быть стабильным, иначе ререндер на кадр.
* `backdrop-filter` на постоянном хроме убивает прокрутку мобильных;
  `blob:` медиа освобождать при вытеснении из LRU.
* Deep link и `?invite=` применяются один раз (`__messegerInviteApplied`).
* `installerHooks` (`nsis/hooks.nsh`) останавливает `svyaz-node.exe` перед
  заменой файлов — при смене `mainBinaryName` обновить и этот `taskkill`.
* Смена `identifier` не переписывает уже сгенерированный
  `src-tauri/gen/android` — проект перегенерировать, иначе в APK останется
  старый `applicationId`.
* Sidecar: `src-tauri/binaries/` пуст в git, `bundle.externalBin` включает
  только релизный `build.rs` (`SVYAZ_BUNDLE_SIDECAR=1`); не добавлять его в
  `tauri.conf.json`, иначе `cargo check`/`dev` упадут на отсутствующем файле.
  Имя ассета должно совпадать с target triple (`svyaz-server-<triple>.exe`).
* `--setup-info-file` — только для каталога профиля (там токен первой
  настройки); не писать в репозиторий и не логировать содержимое. После claim
  файл обновляет сам сервер, клиент никогда не хранит токен.
* Трей: tooltip принадлежит unread-бейджу (`set_unread_badge`); статус узла
  писать в отдельный пункт меню (`tray_node_status`), не в tooltip — иначе
  два писателя затирают друг друга.
* Новый frontend-тест добавляется в явный список `package.json` →
  `scripts.test` (там перечислены файлы, а не глоб).

### 12.1 Рабочий стол: зависание UI, зомби при «Выйти», два трея

Причины (исправлены в `fix(desktop)`):

* **Синхронные `#[tauri::command]` выполняются на главном потоке** — Tauri
  запускает не-`async` команды в обработчике IPC главного потока. Любая
  такая команда, читающая SQLite (или `Argon2`, диск, сеть), встаёт за
  мьютексом БД (`catch_up`, writer поиска) и замораживает мышь/клавиатуру
  окна до конца транзакции. Правило: всё, что трогает `Db`, файлы, сеть
  или аудио-устройства, — `async fn` + `blocking(...)`
  (`tauri::async_runtime::spawn_blocking`). Синхронными остаются только
  атомики и дешёвые Win32-вызовы.
* **Те же блокировки в обработчиках событий окна.** `CloseRequested` и
  `Focused` — это главный поток tao; `setting_flag()`/`mark_chat_read()`
  там = чтение SQLite под мьютексом. Флаги оболочки (`cold_tray`,
  `close_to_tray`) теперь живут в `ShellSettings` (атомики, грузятся один
  раз в `setup` и обновляются командой `set_setting`), а работа с БД
  уходит в `std::thread::spawn`.
* **`prevent_close()` во время `app.exit(0)`** отменяет выход: процесс
  остаётся без окна, а иконка трея — мёртвой. `begin_quit` сначала ставит
  `IS_QUITTING`, затем `CloseRequested` **любого** окна проходит без
  перехвата (`window_state::close_decision`).
* **Выход с главного потока.** `tray_quit` больше не ждёт ничего: иконка
  снимается (`remove_tray_by_id` + `drop`), оверлей и окно скрываются,
  отдельный поток останавливает аудио/нативные звонки/WS, чекпоинтит WAL и
  гасит sidecar `svyaz-server` с бюджетом 1.5 с, затем `app.exit(0)`;
  watchdog через 5 с добивает процесс `std::process::exit(0)`. Никакая
  «Выйти» не должна зависеть от драйвера аудио или зависшего дочернего
  процесса.
* **Toast-оверлей.** Показывается сырым `ShowWindow(SW_SHOWNOACTIVATE)` +
  `SetWindowPos(HWND_TOPMOST)`, прячется тоже сырым `SW_HIDE` (tao не
  отслеживает такую видимость). Прозрачное always-on-top окно, оставленное
  над приложением, молча съедает клики — поэтому при `Focused(true)`
  очередь карточек чистится и оверлей прячется (`dismiss_toast_cards`), а
  `set_desktop_toast_height` не показывает его при пустой очереди.
* **Один процесс на профиль.** `tauri-plugin-single-instance` брал ключ из
  `identifier` (`app.svyaz.node`), поэтому `--profile a` и `--profile b`
  конфликтовали, а `dev-two-clients.ps1` не мог открыть второй клиент.
  Свой guard `src-tauri/src/instance.rs` (Windows): именованный мьютекс
  `Local\<hash(profile_dir)>`, скрытое окно-приёмник в отдельном потоке,
  argv уходит через `WM_COPYDATA`; главный поток обязан подтвердить
  приём за 2 с (`UI_READY` + канал), иначе второй процесс показывает
  MessageBox «окно не отвечает» и выходит с кодом 1 — второй WebView2 на
  тот же профиль не создаётся никогда.
* **Лог оболочки.** `shell-desktop.log` в профиле (512 КиБ, один `.1`):
  `hide_to_tray`, `restore_from_tray`, `tray_quit_start`, `tray_quit_done`,
  `tray_quit_watchdog`. В релизе консоли нет — без файла эти баги не
  диагностируются.

Правила: не вызывать `Engine::db()` из синхронной команды или обработчика
события окна; не трогать `show()/unminimize()/set_focus()` цепочкой, если
окно уже видно (лишняя пара `Focused(false/true)` роняет первый клик в
WebView2); после любого нового «Выйти»-пути ставить `IS_QUITTING` до
`app.exit`.
