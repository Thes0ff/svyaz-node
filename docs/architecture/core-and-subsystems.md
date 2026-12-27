## 7. Сервер и клиент

* Сервер: `api.rs` + `AppState { db, hub, config, rate, calls, media }`;
  `ws.rs` — hub с несколькими сокетами на пользователя (`conn_id`);
  `sessions.id` публичный, `sessions.token` хранит SHA-256 секрета (TTL 30 дней).
  При открытии SQLite строки с `token_hash_version=0` мигрируют в одной
  транзакции с сохранением идентификаторов и срока действия. Argon2id в
  `spawn_blocking`, rate limiter в памяти (429 + `Retry-After`); удаление
  «у всех» — `deleted_at` + `deletions?after=` + WS `MessageDeleted`;
  каналы — `is_channel/comments_enabled/is_official`, `thread_root_id`.
* Сокет аккаунта: `GET /ws` без query, первый текстовый кадр `Bearer <token>`
  в течение 5 секунд. Только после проверки сервер регистрирует сокет в hub и
  отправляет `Ready`; клиент ждёт его перед отправкой очереди и синхронизацией.
  Старый URL с query возвращает 401. Обновляйте клиент и сервер согласованно.
  Правило распространяется на QUIC и мост; гостевые комнаты используют свой вход.
* После ошибки WS клиент проверяет `/api/server-info`, затем при необходимости
  `/api/health` (общий таймаут 5 с, без токена). Узел сообщает `ws_auth=first_frame`
  и `min_client_version=0.6.9`. При отсутствии `ws_auth` узлы до `0.6.9` считаются
  устаревшими. Неизвестный способ входа или слишком низкая версия клиента либо
  протокола требуют обновить приложение. При несовместимости клиент повторяет
  подключение через 60 с; `connection_state` уточняет причину `online: false`.
* В личном и групповом чате клиент требует хотя бы один ключ каждого получателя.
  Отдельные устройства без ключей пропускаются. Открытый текст разрешён клиенту
  для официальных каналов. Во всех остальных чатах сервер требует E2E-конверт
  для текста и медиа, включая посты и комментарии. Системные события формирует сам узел.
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
* Настройка: без админа сервер в интерактивном терминале печатает
  `svyaz-node://setup?url=…&node_id=…&token=…` и QR в терминал;
  `POST /api/setup/claim` атомарно гасит одноразовый токен (SHA-256 в
  `setup_tokens`, TTL 60 минут) и создаёт админа. `setup_required` гаснет,
  повторный claim → 409/410. `svyaz-server --print-setup` перегенерирует
  ссылку, `--data-dir <PATH>` выбирает каталог (_для sidecar 1C_).
  Под QR печатается подсказка, если `SVYAZ_PUBLIC_URL` не задан или адрес
  в ссылке локальный/приватный (`127/8`, `10/8`, `172.16/12`, `192.168/16`,
  `localhost`, `.local`, контейнерный `172.17.x`): для внешнего клиента или
  Docker ссылка бесполезна, нужно задать `SVYAZ_PUBLIC_URL` и повторить
  `--print-setup`.
* Регистрация: `SVYAZ_REGISTRATION_MODE=invite_only` по умолчанию (`open`
  открывает); первый администратор создаётся только через `setup/claim`.
  До этого обычная регистрация возвращает `403 setup_required` даже в `open`.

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

### 7.6 Узел на этом ПК (stage 1C)

* Sidecar — `apps/client/src-tauri/src/local_server.rs` под `#[cfg(desktop)]`;
  на Android живёт заглушка с теми же шестью командами (внятный отказ), PWA
  команд не знает вообще. Бинарник `svyaz-server` ищется: `SVYAZ_SERVER_BIN` →
  рядом с exe → `target/{debug,release}` среди предков (dev).
* Конфиг `<profile>/local_server.json`: `enabled`, `autostart_with_system`,
  `data_dir`, `port`, `node_name`, `upnp_enabled`, `public_url` (опционально,
  `http://`/`https://`, нормализуется без хвостового `/`), `bridge_upstream_url`.
  Дефолты: порт `8088`, данные `<profile>/local-server-data`, имя «Домашний
  узел», UPnP включён. Недостающие поля и относительный `data_dir`
  нормализуются при загрузке.
* Запуск: `--data-dir`, `--bind-host 0.0.0.0`, `--port`,
  `--setup-info-file`, env `SVYAZ_UPNP_ENABLED`, `SVYAZ_NODE_NAME`,
  `SVYAZ_REGISTRATION_MODE=invite_only`, `SVYAZ_PUBLIC_URL` (если задан
  `public_url`) и `SVYAZ_BRIDGE_UPSTREAM_URL`/`SVYAZ_BRIDGE_CLIENT_ENABLED`
  для моста; на Windows `CREATE_NO_WINDOW` (GUI-приложение не мигает консолью).
  Лог — `<profile>/local-server.log` с ротацией; `local_server_status` отдаёт
  `log_tail` (последние 20 строк) для модалки до входа. Старт ждёт подписанный
  `/api/node/info` (≈10 с), иначе останавливает процесс и сохраняет последние
  строки лога в `last_error`.
* Стоп: Unix — `kill -TERM` и ожидание до 6 с, затем `kill`; Windows —
  `Child::kill` (WAL восстанавливается при следующем старте).
  `stop_on_exit` вызывается из `tray_quit` и `RunEvent::Exit`, узел не
  переживает клиент.
* Команды: `local_server_status|start|stop|restart|update_config|pick_data_dir`.
  `update_config` сам вызывает `autostart::set_enabled`, пишет файл и
  перезапускает узел, если сменились порт/каталог/имя/UPnP/`public_url`/
  `bridge_upstream_url`. В трее — disabled-строка «Мой сервер:
  работает/остановлен/не найден» (`register_tray_item`, id
  `tray_node_status`) и рабочие пункты `tray_node_start` «Запустить мой
  сервер» / `tray_node_restart` «Перезапустить мой сервер» (запускаются в
  фоне через `spawn_tray_start`/`spawn_tray_restart`, не блокируя главный
  поток); tooltip остаётся за unread-бейджем, чтобы два писателя его не
  затирали.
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
  `NetworkStatus {lan_urls, vpn_urls, external_url, public_url, reachability,
  upnp_error, external_ip, port, upnp_enabled, bridge_*}`;
  `GET /api/node/local-network` — тот же ответ без авторизации, но только для
  loopback-пира (иначе 404), чтобы панель первого запуска показывала LAN/UPnP
  до появления аккаунта. `lan_urls` — обычные LAN-адреса, `vpn_urls` — адреса
  виртуальных сетей на локальных интерфейсах (Radmin VPN `26/8`, Hamachi
  `25/8`, Tailscale/CGNAT-VPN `100.64/10`). Явный `SVYAZ_PUBLIC_URL`
  отражается в `public_url`/`external_url` и `public_configured`, а также
  используется инвайтами и ссылкой настройки.
* UI: `StartScreen` (3 карточки «Меня пригласили» / «Подключиться к серверу» /
  «Создать свой сервер») показывается только в установленном клиенте
  (`isTauri() || isNativeAndroid()`) и только когда нет сессии, пина, инвайта
  и мастера — PWA остаётся на форме входа, ведь она уже обслуживается узлом.
  `showStartScreen` — чистая функция в `localServerModel.ts`. «Создать» →
  `CreateServerWizard`: «Запустить на этом ПК» (только desktop, QR первой
  настройки и LAN-адрес), «Развернуть на своём VPS» (домен →
  [проверка и запуск установщика](../deploy-zero-touch.md) → подключение),
  «Наш Boosty» → новости разработки и добровольная поддержка проекта.
* `LocalServerPanel` в настройках: статус/uptime/порт, старт/стоп/перезапуск,
  тумблеры UPnP и «запускать с системой», выбор каталога данных и занятое
  место, QR настройки, пока узел ждёт админа, «Срок хранения медиа» → якорь
  `#media-storage`. На Android/PWA карточка не
  рендерится (`canRunLocalServer`). На экранах входа и подключения (desktop)
  показывается компактная плашка `LocalServerQuickBar` («Мой сервер»), если
  `local_server.json.enabled` или закреплённый узел указывает на loopback:
  статус (`работает`/`остановлен`/`ошибка`), «Запустить»/«Перезапустить» и
  модалка «Настроить сервер» (порт, внешний адрес, мост, `log_tail`) без входа;
  после старта/перезапуска клиент заново читает `/api/node/info`. Общий блок
  `LocalServerAccessBlock` («Доступ из других сетей и городов») в мастере,
  панели и модалке показывает `public_upnp`/`public_bridge`/`configured` с
  кнопкой копирования, ручной `public_url` с подсказкой портов
  TCP `<port>`, UDP `3578`, UDP `3579`, быстрые `vpn_urls` (Radmin/Hamachi/
  Tailscale) и поле `bridge_upstream_url`.
* Сборка релиза: `src-tauri/tauri.conf.json` не содержит `bundle.externalBin`;
  он вынесен в overlay `src-tauri/tauri.sidecar.conf.json` и передаётся
  `tauri build --config src-tauri/tauri.sidecar.conf.json` в
  `scripts/build-windows-release.ps1` и `.github/workflows/release.yml`
  (Windows NSIS и Linux AppImage/deb). `build.rs` `externalBin` не
  подмешивает, поэтому `cargo check`/`dev` не падают на пустом
  `src-tauri/binaries/`. Скрипты собирают `messeger-server`, раскладывают
  `binaries/svyaz-server-<triple>[.exe]`, проверяют файл до/после сборки и
  наличие sidecar в готовом NSIS-инсталляторе (а в CI — в AppImage/deb).
  В установленном приложении Tauri v2 кладёт `svyaz-server[.exe]` рядом с
  exe без triple; `discover_binary` ищет и это имя, и triple-вариант рядом с
  exe, и `target/{debug,release}`. `local_server_status` отдаёт
  `is_dev_build` (`cfg!(debug_assertions)`): подсказка про `cargo build`
  показывается только в dev, а релиз объясняет отсутствие встроенного сервера
  человеческим текстом с кнопкой «Повторить проверку».
* Тесты: `crates/server/tests/setup_info_file.rs` (токен до/после claim,
  рестарт пишет файл без токена, админский network-эндпоинт,
  loopback `/api/node/local-network`), юнит-тесты `local_server.rs`
  (дефолты, нормализация, валидация, discovery, ротация лога, размер
  каталога) и игнорируемый smoke-тест с настоящим `svyaz-server`;
  `apps/client/tests/localServerStart.test.mjs` — 3 карточки, десктопный
  гейт, `showStartScreen`, нормализация домена, reachability, релизный текст
  без `cargo build`, плашка до входа, `public_url`/VPN/bridge-хелперы,
  единственный `BOOSTY_URL`. NSIS-хук `nsis/hooks.nsh` при установке
  идемпотентно добавляет правило Windows Firewall для `svyaz-server.exe`
  (`netsh advfirewall firewall`, ошибки без прав игнорируются), а при
  удалении — убирает его.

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

**Android.** После `tauri android init` обе локальные сборки и release.yml
запускают `generate-icons.mjs --android-only`, `android-network-config.mjs`
и `android-native.mjs`. Последний добавляет разрешения и компоненты в manifest,
копирует Kotlin из `apps/client/src-tauri/android/` и сохраняет классы плагинов
для JNI при минификации. Изменения в `gen/` не сохраняются.

`src/androidNative.ts` → `src-tauri/src/android_native.rs` → `PermissionsPlugin`:
`getPermissionsStatus()`, `requestPermission(kind)`, `openPermissionSettings(kind)`.
После возврата из системных настроек `permissions.ts` обновляет статусы по
`focus` и `visibilitychange`. `PermissionPanel` используется после первого входа
и в настройках. Запросы WebView проходят через тот же
системный диалог, только для аудио/видео собственного origin.

Вызов приходит по WebSocket живого `Engine`. Rust подписан на события комнаты
отдельно от WebView. В фоне `CallsPlugin` показывает системное уведомление,
при наличии доступа — с `fullScreenIntent` на закрытую `CallActivity`.
Отклонение передаётся в Rust через канал Tauri; для ответа нужно вернуться
в WebView (при необходимости разблокировать экран). После подключения работает
foreground-сервис `phoneCall`. В ожидании вызова ОС может приостановить сеть
или выгрузить процесс; в этой сборке нет FCM для его пробуждения.

`build-android-release.ps1` ставит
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
