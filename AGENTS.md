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
| **1** | Установка узла одной командой: bootstrap-скрипт, TLS, systemd, первый админ, инвайты | **1A, 1B сделано**: узел, `install.sh`, Docker, QR-настройка; клиент — проверка подписи узла, TOFU, экран подключения и мастер первого админа; 1C — sidecar |
| **2** | Федерация узлов: рукопожатие по ключам, доставка сообщений между нодами, политика доверия | **2A, 2B, 2C, 2D сделано**: S2S-транспорт, discovery, allowlist/open, админ-API и outbox; E2E-переписка `name@узел`, медиа через S2S-прокси и receipts; gossip-каталог никнеймов, папка «Запросы» и PoW против спама; постоянный BlobStore с политикой хранения и шифрованными превью |
| **3** | Админ-панель: пользователи, инвайты, релизы, статистика, бэкапы и восстановление | — |
| **4** | Обновления: подписанные релизы, автообновление сервера и клиентов, `latest.json` на самом узле | — |
| **5** | Мобильный паритет и звонки: настройка SFU/TURN, пуши iOS/Android, групповые звонки | — |
| **6** | Публичный релиз: сайт и документация, миграция с чужих серверов, аудит безопасности | — |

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
  значения. `off` не поднимает S2S-эндпоинты и outbox-воркер.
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
   (href и обработчик внешнего браузера), модалка «Наш Boosty» и карточка
   в настройках берут URL/тексты из `support.ts`.
3. `apps/client/src/components/Sidebar.tsx` — кнопка-пилюля «Наш Boosty»
   внизу списка чатов (открывает модалку, наружу не ходит).
4. `apps/client/src/components/SettingsScreen.tsx` — монтирует
   `<SupportProjectCard />` в разделе настроек.
5. `crates/server/src/download_page.rs` — `const BOOSTY_URL` на публичной
   странице `/download` (сервер рендерит её сам, поэтому константа есть и
   в Rust).
6. `deploy/svyaz-server.service.example` (поле `Documentation`) и
   `README.md` — операторские документы; меняются вместе с константой.

Правила: кнопка называется **«Наш Boosty»**; никаких «Поддержать проект»,
Сбера, банковских ссылок, попапов при старте и навязчивых напоминаний.
Клиент открывает ссылку только через `openExternal` (системный браузер),
WebView никуда не навигируется. `apps/client/tests/*` не должны содержать
старых платёжных URL.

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
  `MESSENGER_*` и `MESSEGER_*` — алиасы для совместимости. Операторские
  имена: `SVYAZ_NODE_NAME`, `SVYAZ_REGISTRATION_MODE`,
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
