# Связь (Svyaz) — Zero-Server Media Storage (Rust + Tauri v2)

Лёгкий суверенный self-hosted мессенджер: один Rust-бинарник и SQLite на
своём сервере, без чужих облаков. Медиа **никогда не живёт на сервере**.
Сервер — это лёгкий маршрутизатор сообщений и временный транзитный буфер:
файл попадает в `tmp_relay/`, получатель забирает его к себе, и как только последний
получатель подтвердил доставку, сервер **физически удаляет файл**.

С этапа 3 всё содержимое **сквозно зашифровано**: сервер не видит ни текст сообщений,
ни байты медиа — только непрозрачные конверты и шифртекст (X25519 + HKDF-SHA256 +
XChaCha20-Poly1305, чистый RustCrypto).

Всё, что можно сделать на Rust — сделано на Rust:

```
G:\Messeger\
├─ Cargo.toml                  # workspace
├─ .cargo\config.toml          # target-dir на G: (защита диска C:)
├─ crates\
│  ├─ shared\                  # протокол: WS-события, DTO, лимиты, порты (serde)
│  ├─ crypto\                  # E2E: X25519 + HKDF + XChaCha20-Poly1305, конверт v2
│  ├─ transport\               # адаптивный UDP/QUIC (AEAD, пиннинг по BLAKE3)
│  ├─ media-sfu\               # встроенные STUN/TURN и SFU на str0m
│  ├─ server\                  # axum + tokio + rusqlite(bundled) + tracing → svyaz-server
│  └─ client-core\             # БД, MediaCacheManager, сжатие, relay-клиент, аудио
├─ apps\client\
│  ├─ src-tauri\               # Tauri v2 shell: тонкие команды поверх client-core
│  │  └─ gen\android\          # сгенерированный Android-проект (Gradle, локальный)
│  └─ src\                     # React + TS: только рендер и вызов команд (+ PWA в src/web)
├─ deploy\                     # шаблоны развёртывания узла (systemd unit)
├─ scripts\                    # env, dev-server, dev-two-clients, build-*, adb-reverse,
│                                # run-android-emulator
└─ .local-profiles\<profile>\   # SQLite + media + WebView2 профиль (создаётся при запуске)
```

**Стек:** Rust 1.99, Tauri v2, axum 0.8, tokio, rusqlite (bundled SQLite — без системных
зависимостей), `image` (фото), системный `ffmpeg` (видео/кружки/голос на десктопе),
Android `MediaRecorder` (камера/микрофон на телефоне), `x25519-dalek` +
`chacha20poly1305` + `hkdf`/`sha2` (E2E), React 18 + Vite.

> Поддержка проекта — «Наш Boosty»: <https://boosty.to/svyaznode> (в коде это одна
> константа `BOOSTY_URL`, см. `apps/client/src/projectLinks.ts`).

---

## 1. Требования

| Компонент | Зачем |
|---|---|
| Rust ≥ 1.80 (MSVC toolchain) | сборка всех крейтов |
| Node.js ≥ 18 + pnpm | сборка фронтенда (`dist/` вшивается в exe) |
| Visual Studio Build Tools + Windows SDK | линковка MSVC |
| WebView2 Runtime | окно Tauri (в Windows 11 уже есть) |
| ffmpeg в PATH | сжатие видео и видеокружков на десктопе (если нет — graceful passthrough) |
| Android SDK 36 + NDK 27.x + JDK 21 | сборка APK (`arm64-v8a` + `x86_64`) |

> На этой машине всё перечисленное уже установлено. Android SDK переиспользуется
> с `C:` только на чтение; Gradle, `.android`, rustup-тулчейны и все сборки — на `G:`.

## 2. Защита диска C:

На машине свободно ~1 ГБ на `C:`, поэтому **ни один байт сборки туда не пишется**:

* `.cargo/config.toml` → `[build] target-dir = "G:/Messeger/.cache/cargo-target"`;
* `scripts/env.ps1` выставляет `CARGO_HOME`, `CARGO_TARGET_DIR`, `RUSTUP_HOME`, `TEMP`,
  `TMP`, `PNPM_HOME`, `npm_config_cache`, `pnpm_config_store_dir` внутрь `G:\Messeger\.cache\`;
* тулчейны Rust и Android rust-std перенесены в `G:\Messeger\.cache\rustup`
  (на `%USERPROFILE%\.rustup` оставлен junction, чтобы обычные терминалы работали);
* `GRADLE_USER_HOME`, `ANDROID_USER_HOME`, `ANDROID_AVD_HOME` и Kotlin-кэши — на `G:`;
  Android SDK (`C:\Users\...\Android\Sdk`) только читается. Каталог
  `Sdk\system-images` — NTFS junction на `G:\Messeger\.cache\android-system-images`,
  поэтому системный образ эмулятора физически лежит на `G:`;
* npm/pnpm-кэш и store — тоже на `G:`;
* профиль WebView2 каждого клиента создаётся в
  `.local-profiles\<profile>\webview2` (через `WebviewWindowBuilder::data_directory`),
  поэтому `%LOCALAPPDATA%` на `C:` не используется.

Проверить: `Get-PSDrive C` до и после сборки — свободное место не уменьшается.

## 3. Запуск (локально, без удалённого сервера)

Откройте **два** терминала PowerShell в корне репозитория.

**Терминал 1 — сервер:**

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\dev-server.ps1
```

Ожидаемый вывод:

```
Svyaz node listening on http://0.0.0.0:8088
  local    : http://127.0.0.1:8088
  LAN      : http://192.168.1.42:8088
  USB      : adb reverse tcp:8088 tcp:8088  ->  http://127.0.0.1:8088
  data dir : G:\Messeger\svyaz-data
  relay dir: G:\Messeger\svyaz-data\tmp_relay
  relay TTL: 24 h, GC every 60 s
```

Сервер слушает все интерфейсы, чтобы телефон в той же Wi-Fi-сети мог подключиться.
Только для loopback: `$env:MESSENGER_BIND = "127.0.0.1"` перед запуском.

**Терминал 2 — два клиента:**

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\dev-two-clients.ps1
```

Скрипт собирает фронтенд (`pnpm build`) и debug-бинарник **один раз**, затем запускает два окна:

* окно 1 → профиль `alice` → `G:\Messeger\.local-profiles\alice\`
* окно 2 → профиль `bob`   → `G:\Messeger\.local-profiles\bob\`

React-интерфейс встроен в бинарник (`custom-protocol`), поэтому окна грузят
`http://tauri.localhost` и **не требуют запущенного Vite** (`pnpm dev`).
Изменения во фронтенде попадают в бинарник при следующем запуске скрипта:
`tauri-build` отслеживает `dist/` и пересобирает клиент.

Профили изолированы: своя SQLite, свой медиа-кэш, свой профиль WebView2 и свой лимит
кэша, поэтому окна не
мешают друг другу.

### Сценарий проверки

1. В окне 1 войдите как `alice`, в окне 2 — как `bob`.
2. В окне 1 введите `bob` в поле «Никнейм собеседника» и нажмите `+`.
3. В окне 2 введите `alice` и нажмите `+`.
4. Отправьте текст, фото, голосовое, видео или кружок.

В консоли сервера появится ровно такая цепочка:

```
INFO [relay] UPLOADED media=3f1c… kind=photo size=182344 mime=image/jpeg from=alice to=[bob] ttl=24h
INFO [relay] DELIVERED media=3f1c… by=bob pending=0
INFO [relay] DELETED FROM SERVER media=3f1c… (all recipients confirmed, 0 Б freed)
```

И `svyaz-data\tmp_relay\` будет пуст. Если получатель офлайн — файл лежит в буфере,
а после его подключения сервер сам пришлёт `PendingMedia`, клиент скачает и подтвердит.

### Android: сборка и запуск (этап 2)

```powershell
# debug APK (arm64-v8a для телефона + x86_64 для эмулятора)
powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1

# только телефон / только эмулятор
powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1 -Abi arm64

# release APK
powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1 -Release

# собрать + сразу установить на подключённое устройство
powershell -ExecutionPolicy Bypass -File .\scripts\build-android.ps1 -Install
```

Скрипт печатает точный путь и готовую команду установки. Debug APK лежит здесь:

```
apps\client\src-tauri\gen\android\app\build\outputs\apk\universal\debug\app-universal-debug.apk
adb install -r <путь к app-universal-debug.apk>
```

Подключение телефона/эмулятора к ПК:

1. Включите на телефоне «Для разработчиков» → «Отладка по USB», подключите кабель,
   подтвердите RSA-ключ.
2. `powershell -ExecutionPolicy Bypass -File .\scripts\adb-reverse.ps1` — пробросит
   `tcp:8088` с телефона на ПК (эмулятор тоже поддерживается).
3. В приложении на экране входа укажите `http://127.0.0.1:8088` (после `adb reverse`)
   или `http://<IP-ПК>:8088` (та же Wi-Fi-сеть; IP печатает сервер при старте).
4. Войдите под другим никнеймом и создайте чат с пользователем из Windows-окна.

Первый видеокружок запросит разрешения `CAMERA` и `RECORD_AUDIO`; wry сам превращает
`getUserMedia` в системный runtime-запрос. `usesCleartextTraffic=true` уже включён
(relay работает по HTTP/WS в локальной сети), а origin `http://tauri.localhost`
разрешён в CORS на сервере.

### Android-эмулятор (без физического телефона)

На этой машине уже создан AVD `messeger_avd` (Android 35, `default;x86_64`, профиль
`pixel_6`). Все образы и диски AVD лежат на `G:`:

```
C:\Users\...\Android\Sdk\system-images  ->  G:\Messeger\.cache\android-system-images
ANDROID_AVD_HOME                         =  G:\Messeger\.cache\avd
```

Запуск, установка свежего APK и `adb reverse` одной командой:

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\run-android-emulator.ps1
```

Скрипт:

1. вызывает `emulator -webcam-list` и показывает найденные камеры хоста;
2. если камера есть — запускает эмулятор с `-camera-front <cam> -camera-back <cam>`
   (по умолчанию выбирается Camo/Iriun/EpocCam, иначе первая камера);
3. если камеры нет — запускает `virtualscene` и печатает предупреждение;
4. ждёт `sys.boot_completed=1`, делает `adb reverse tcp:8088 tcp:8088`,
   ставит `app-universal-debug.apk` и открывает `app.svyaz.node`.

Полезные ключи: `-VirtualScene` (принудительно синтетическая камера), `-NoInstall`,
`-NoLaunch`, `-WipeData`. Пример ручного запуска с камерой печатается в конце работы
скрипта. Для эмулятора удобнее адрес `http://127.0.0.1:8088` после `adb reverse`;
если эмулятор без проброса — `http://10.0.2.2:8088` (host loopback).

> Android 15 принудительно включает edge-to-edge для targetSdk 35+. Чтобы композер
> не уезжал под системную навигацию, `MainActivity.kt` добавляет нижний inset
> `systemBars().bottom` к content root.

### Камера и видеокружки

* кнопка «⭕» в композере открывает камеру: квадратный 1:1 preview в круглой маске;
* запись 480×480, 24–30 fps, ~700 кбит/с видео + ~40 кбит/с Opus/AAC, лимит 60 секунд;
* таймер, переключение фронтальной/тыловой камеры, «Стоп и отправить», «Отмена»;
* если камера/микрофон недоступны — предложение выбрать готовый видеофайл;
* в ленте кружок показывается круглой маской, клик — play/pause, вокруг контура
  растёт прогресс-кольцо (для WebM без метаданных длительности используется
  `media_duration_ms`, поэтому кольцо движется с первого кадра).

Эмулятор получает камеру хоста как `camera2`, поэтому в нём работает тот же сценарий,
что и на телефоне: разрешения → preview → запись → отправка → воспроизведение в
Windows-окне. Если камера хоста занята или не подключена, эмулятор покажет
`virtualscene`; это проверяет UI, но не реальный видеопоток.

## 4. Zero-Server протокол

```
Отправитель                    Сервер (relay)                      Получатель
    │ compress (photo 1280/q75)     │                                    │
    ├── POST /api/media/upload ────►│ tmp_relay/<media_id>.blob           │
    │                               ├── WS media_available ─────────────►│
    │                               │                     GET /api/media/ │
    │                               │◄────────────────────── {media_id} ──┤
    │                               │   сохранил в media_cache            │
    │                               │◄── POST …/delivered ────────────────┤
    │                               │ pending == 0 → fs::remove_file      │
```

* Медиа-метаданные: `media_id`, `type`, `mime`, `size_bytes`, `sha256`, `width/height`, `duration_ms`.
* Подтверждение: `MEDIA_DELIVERED (media_id)` — по HTTP и по WS.
* Удаление: немедленно, когда `media_recipients.state = 'delivered'` у всех.
* Фоновая очистка: TTL 24 ч, интервал 60 с, плюс удаление «осиротевших» `.part`-файлов.

### Сквозное шифрование (E2E, этап 3)

Сервер остаётся «слепым»: он не видит ни текст сообщений, ни байты медиа.

* **Ключи.** У каждого профиля постоянная X25519-пара в локальной SQLite
  (`settings.identity_secret` / `identity_public`). При логине клиент отправляет только
  `identity_public` (base64); сервер хранит его в `users.public_key` и отдаёт участникам
  чата через `GET /api/chats/{chat_id}/members`.
* **Сообщение.** Открытый текст — JSON `MessagePayload` (`body` + опциональные
  `media_key_b64`, `media_nonce_b64`, `media_mime`, `media_plaintext_sha256`,
  `media_duration_ms`). Клиент генерирует `msg_key` (32 Б) и `msg_nonce` (24 Б),
  одноразовую X25519-пару, для каждого получателя (и себя) считает
  `ECDH(ephemeral_secret, recipient_public)` → HKDF-SHA256 (info = `messeger-e2e-v1` +
  `chat_id`) и заворачивает `msg_key` в `wrapped_key`. На сервер уходит только
  `E2eEnvelope { e2e_version, ephemeral_public, ciphertext, nonce, wrapped_keys }`;
  `messages.body` для E2E-сообщений — `NULL`.
* **Медиа.** Отправитель сжимает файл, сохраняет открытую копию в локальный кэш и
  считает `plaintext_sha256`. Затем шифрует байты случайным 32-байтным `media_key`
  (XChaCha20-Poly1305, 24-байтная nonce) и загружает только шифртекст
  (`Content-Type: application/octet-stream`, без имени файла и исходного MIME).
  Сервер считает `ciphertext_sha256`, хранит шифртекст в `tmp_relay/` и удаляет его
  после `MEDIA_DELIVERED`.
* **Получатель.** Разворачивает свой `wrapped_key`, расшифровывает сообщение, проверяет
  `media_plaintext_sha256`, кладёт открытый файл в кэш с настоящим MIME и только после
  этого отправляет ack. При ошибке AEAD/хеша: ничего не кэшируется, ack не уходит,
  UI показывает «Не удалось расшифровать сообщение».
* **Смена ключа.** Если пользователь публикует новый `public_key`, сервер рассылает
  `peer_key_changed`; клиенты помечают старые сообщения как нерасшифровываемые и
  показывают предупреждение.
* **UI.** В шапке чата — значок `🔒 E2E`; по клику открывается панель с короткими
  отпечатками (первые 16 hex-символов, сгруппированы по 4) свой и собеседников.
  Старые сообщения без конверта рендерятся как обычные (legacy), E2E-сообщения
  помечены замком.

Сервер сохраняет обратную совместимость: запрос без `envelope` по-прежнему принимает
открытый `body` (для старых клиентов и raw-API тестов).

### HTTP API

| Метод | Путь | Назначение |
|---|---|---|
| GET | `/api/server-info` | публичный `{invite_required, turn_configured, version}` |
| POST | `/api/auth/register` | регистрация: никнейм + пароль (+ `invite_code`, `display_name`, `public_key`, `device_name`) → `{token, user}` |
| POST | `/api/auth/login` | вход по паролю (+ `public_key`, `device_name`) → `{token, user}` |
| POST | `/api/auth/logout` | завершить текущую сессию (WS закрывается сразу) |
| GET | `/api/auth/sessions` | список устройств аккаунта (`is_current`) |
| DELETE | `/api/auth/sessions/{id}` | завершить выбранную сессию, её WS получает `session_revoked` и закрывается |
| POST | `/api/auth/change-password` | смена пароля; `revoke_other_sessions` закрывает остальные сессии |
| POST/GET | `/api/admin/invites` | создать/список кодов приглашений (только `is_server_admin`) |
| GET | `/api/calls/ice-config` | STUN/TURN от сервера; TURN-креденшелы — HMAC-SHA1 с TTL 1 ч |
| GET | `/api/me` | проверка токена |
| GET/POST | `/api/chats` | список / создание direct-чата по никнейму |
| POST | `/api/chats/group` | создание группы: `{title, members[]}` → `ChatDto` (kind `group`), участникам уходит WS `chat_created` |
| GET | `/api/chats/{id}/members` | публичные ключи участников (`ChatMemberKey[]`) |
| GET/POST | `/api/messages` | история (`after_seq`) / отправка текста (`body` или `envelope`) |
| POST | `/api/media/upload` | multipart: `chat_id, message_id, kind, e2e, file` (шифртекст) |
| GET | `/api/media/{id}` | скачать блоб (только участникам чата, всегда `octet-stream`) |
| POST | `/api/media/{id}/delivered` | подтверждение доставки → автоудаление |
| WS | `/ws?token=…` | `ready`, `new_message`, `media_available`, `pending_media`, `history_batch`, `peer_key_changed`, `chat_created`, `session_revoked` |

## 5. Локальный кэш и `MediaCacheManager`

Таблица `media_cache` (`id, message_id, chat_id, type, local_path, size_bytes,
created_at, last_accessed_at, evicted, sha256, mime`).

Правила (реализованы в `crates/client-core/src/cache.rs`):

1. Файл пишется атомарно: `<id>.part` → `rename` → запись в БД → подрезка кэша.
2. `total_size > limit` → удаляем самые старые файлы (`last_accessed_at ASC`,
   затем `created_at ASC`) по одному, пока не уложимся.
3. Файл не удаляется из БД — только `evicted = 1`; сообщение остаётся, UI рисует
   заглушку «Медиа удалено из локального кэша».
4. **Файл больше лимита**: старые файлы вытесняются, новый файл сохраняется,
   цикл завершается, в UI уходит предупреждение (`over_limit`), паники нет.
5. Уменьшение лимита ползунком запускает подрезку немедленно.
6. «Очистить кэш» удаляет все файлы и переводит все строки в `evicted = 1`.

## 6. Сжатие

| Тип | Что делает клиент |
|---|---|
| Фото | ресайз до 1280 px по длинной стороне, JPEG q75 (`image`, чистый Rust) |
| Голосовое | запись `MediaRecorder` Opus 40 kbps; при необходимости `ffmpeg` → Ogg/Opus |
| Видео | `FfmpegTranscoder`: H.264 CRF 30, 1280 px, `+faststart` |
| Кружок (`video_note`) | Windows: `ffmpeg scale/crop 480×480`; Android: `MediaRecorder` 480×480 ~700 кбит/с |
| Файл | без изменений |

Если `ffmpeg` не найден, `FfmpegTranscoder::is_available()` = false и включается
`PassthroughTranscoder` — отправка не падает.

На Android системного `ffmpeg` нет по определению. Поэтому `MediaTranscoder` разделён
через `#[cfg(target_os = "android")]`: мобильный билд не запускает внешний процесс, а
проверяет размер (жёсткий лимит 64 МБ для видео, 12 МБ для аудио), MIME (`video/*`,
`audio/*`) и сохраняет уже сжатый поток `MediaRecorder` через `MediaCacheManager`.

## 7. Схемы БД

**Сервер** (`svyaz-data/server.db`): `users` (+ `public_key`, `password_hash`, `is_server_admin`),
`sessions` (+ `id`, `device_name`, `last_used_at`, `expires_at` — TTL 30 дней), `invite_codes`,
`chats`, `chat_members`, `messages` (+ `e2e_envelope`), `media_blobs`, `media_recipients`.

**Клиент** (`<profile>/client.db`): `chats`, `messages` (+ `media_kind`, `media_mime`,
`media_size`, `media_duration_ms`, `media_state`, `e2e_envelope`, `encrypted`,
`decrypt_error`), `media_cache`, `settings` (+ `identity_secret`, `identity_public`), `outbox`.

## 8. Настройки и интерфейс (этап 4)

Шестерёнка в левом верхнем углу:

* занято / лимит (`14.2 МБ / 50 МБ`) и процент;
* разбивка по типам: фото, видео, кружки, голосовые, файлы (байты + количество);
* ползунок на 10 позиций: 5 МБ, 10 МБ, 25 МБ, 50 МБ, 100 МБ, 500 МБ, 1 ГБ, 2 ГБ, 5 ГБ, 10 ГБ;
* кнопка «Очистить кэш» с подтверждением;
* тема `🌙 Тёмная` / `☀ Светлая` — CSS-переменные на `<html data-theme>`, значение
  хранится в локальной SQLite (`settings.theme`, через `get_setting`/`set_setting`);
* переключатель «Звук уведомлений» (`settings.notify_sound`) — короткий Web Audio
  сигнал для сообщений в неактивном чате.

Группы и медиа:

* «Новая группа» в сайдбаре: название + никнеймы (через запятую/пробел/Enter).
  Неизвестный или некорректный никнейм показывается ошибкой и группа не создаётся.
* В шапке группы — название, число участников и `🔒 E2E`; клик по шапке открывает
  список участников с отпечатками ключей.
* В групповых сообщениях над входящим пузырём — имя и детерминированный цвет автора.
* Голосовое: 32 полосы волны (`decodeAudioData`, при ошибке — детерминированный
  fallback), клик/стрелки для перемотки, `0:07 / 0:23`, скорость `1x → 1.5x → 2x`.
* Видеокружок: кольцо прогресса, длительность, состояние загрузки/расшифровки;
  одновременное воспроизведение голосового/кружка/видео исключено общим реестром.
* Фото: тёмный полноэкранный lightbox (MIME, размер, `🔒 E2E`), закрытие кнопкой,
  `Esc` или кликом по фону. Для `evicted` медиа lightbox не открывается — остаётся
  заглушка.
* Живой чат: разделители дат `Сегодня` / `Вчера` / дата, счётчики непрочитанного в
  списке (сбрасываются при открытии), заголовок окна Windows `(2) Связь — профиль alice`,
  кнопка `↓` и автопрокрутка только когда пользователь уже внизу.
* Android Back: `OnBackPressedCallback` вызывает `window.__messegerBack()` — сначала
  закрываются lightbox/модалки/настройки, затем чат, затем `moveTaskToBack(true)`
  (процесс не убивается).

Код UI разделён на `apps/client/src/components/` (`Sidebar`, `ChatView`, `MessageBubble`,
`VoicePlayer`, `VideoNotePlayer`, `Lightbox`, `StorageSettings`, `SettingsScreen`,
`CreateGroupModal`, `E2eInfoModal`, `CallStartModal`, `IncomingCallModal`, `CallOverlay`,
`Composer`, `LoginScreen`); сеть, БД, крипто и кэш остаются в Rust (`client-core`).

## 9. Звонки P2P (этап 5)

Zero-Server сохраняется: сервер только создаёт комнату и пересылает сигналинг
(SDP/ICE) по уже открытому WS; звук и видео идут напрямую между клиентами
(WebRTC mesh, `DTLS-SRTP`, без TURN по умолчанию).

* Кнопки `📞` / `📹` в шапке чата. В личном чате звонок стартует сразу, в группе
  сначала открывается `CallStartModal`: чекбоксы участников, «Выбрать всех» /
  «Снять всех», счётчик и переключатель аудио/видео. Приглашены только отмеченные —
  остальные не получают `CallIncoming` и не могут принять звонок или слать сигналы.
* `IncomingCallModal`: инициатор, название группы, тип звонка, другие приглашённые,
  синтезированный рингтон (учитывает `settings.notify_sound`) и Принять/Отклонить.
* `CallOverlay`: 1:1 — большое видео собеседника + свой PiP; группа — сетка плиток
  (2×2 / 3×N), имя, статус (`Звоним…`, `Подключение…`, `Вышел`), `🔇`, таймер,
  `🔒 P2P DTLS-SRTP`; управление микрофоном, камерой, сменой камеры и сбросом.
  Свернуть (`▾`) оставляет полосу сверху; Android Back сворачивает, но не завершает.
* Glare-free: оффер создаёт только участник с меньшим `user_id`, второй отвечает.
* Видеозвонок без камеры (или камера не ответила за 8 с) продолжается как аудио +
  `recvonly` видео: собеседники видят заглушку. При завершении все дорожки
  останавливаются и все `RTCPeerConnection` закрываются.
* Сервер (`CallManager`, только память): проверка членства и занятости, таймаут
  дозвона 45 с (`MESSENGER_CALL_RING_TIMEOUT_SECS`, `0` — выключить), авто-завершение
  когда остался один участник, `Left` при обрыве WS, логи `[call] STARTED/JOINED/
  DECLINED/LEFT/ENDED reason=…`.

## 10. Аккаунты и безопасность (этап 6B)

Никнейм больше не является пропуском: у аккаунта есть пароль, сессии и (опционально)
коды приглашений.

* **Пароли.** Argon2id (`argon2` + `password-hash`, чистый Rust) считается в
  `spawn_blocking`, в `users.password_hash` лежит только PHC-строка `$argon2id$…`.
  Минимум 8 символов. Неверный пароль/неизвестный никнейм → `401` «Неверный логин
  или пароль», `public_key` при этом не перезаписывается. Аккаунты, созданные в
  этапе 5 без пароля (`password_hash IS NULL`), отвечают `403 legacy_password_unset`,
  пока администратор не задаст пароль.
* **Никнейм.** 3–32 символа: латиница, цифры, `_`, `-`. Занятый никнейм → `409`.
  Первый пользователь пустой БД становится `is_server_admin = 1`.
* **Сессии.** У каждого входа свой токен и отдельный `id`. В настройках видно список
  устройств («Текущее устройство»), любую другую сессию можно завершить — сервер
  удаляет её из БД, отправляет `session_revoked` и сразу закрывает WS; токен
  перестаёт работать и для HTTP. `change-password` с `revoke_other_sessions` делает
  то же для всех остальных устройств (причина `password_changed`). TTL сессии 30 дней.
* **Приглашения.** При `MESSEGER_REQUIRE_INVITE=true` (алиас `MESSENGER_…`) новые
  аккаунты регистрируются только по коду. Код проверяется и потребляется атомарно
  (`uses < max_uses`, срок не истёк); первый пользователь и
  `MESSEGER_BOOTSTRAP_INVITE=true` освобождены от кода. Администратор создаёт коды в
  настройках (`max_uses`, `ttl_hours`); не-администратору — `403`.
* **Антиперебор.** Лимитер в памяти: ~10 попыток за 60 с на логин/никнейм → `429`
  с `Retry-After`. Настройки: `MESSEGER_AUTH_RATE_LIMIT`,
  `MESSEGER_AUTH_RATE_WINDOW_SECS`.
* **Звонки через интернет.** Сервер выдаёт STUN/TURN в `GET /api/calls/ice-config`:
  `MESSEGER_STUN_URLS`, `MESSEGER_TURN_URLS`, `MESSEGER_TURN_SECRET`
  (coturn `use-auth-secret`: `username = "<unix_expiry>:<user_id>"`,
  `credential = base64(HMAC-SHA1(secret, username))`, TTL 3600 с) или статические
  `MESSEGER_TURN_USERNAME` / `MESSEGER_TURN_PASSWORD`. Клиент забирает конфиг до
  звонка, кэширует его на половину TTL и при недоступности сервера молча
  откатывается на локальный P2P/ручной список. Настройки показывают
  «Локальный P2P» / «STUN активен» / «STUN + TURN активны».
* **UI.** На экране входа вкладки «Вход»/«Регистрация», показ/скрытие пароля, поле
  кода приглашения при `invite_required`. `session_revoked` очищает токен и
  возвращает на экран входа, не удаляя историю и кэш профиля. В настройках —
  «Безопасность и сессии»: смена пароля, список устройств, блок приглашений
  администратора и «Выйти из аккаунта» (`POST /api/auth/logout`).

## 11. Тесты

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\test-all.ps1
# или
cargo test --workspace
```

Покрыто:

* сервер: полный цикл `UPLOADED → DELIVERED → DELETED FROM SERVER`, пустой `tmp_relay`,
  групповой чат (ждём всех), GC по TTL, удаление orphan-файлов, права на чтение блоба;
* сервер, интеграционный тест на живом axum-сервере (`crates/server/tests/relay_cycle.rs`):
  логин двух пользователей → чат → multipart-загрузка → событие `MediaAvailable` по WS →
  скачивание → подтверждение → блоб исчез и `tmp_relay` пуст; отдельный тест офлайн-
  получателя (`PendingMedia` после переподключения);
* клиентское ядро против живого сервера (`crates/client-core/tests/engine_cycle.rs`):
  два `Engine` (alice/bob), текст, медиа, скачивание в локальный кэш, ack, сохранение
  копии у отправителя;
* клиент: вытеснение по лимиту, уменьшение лимита, «файл больше лимита», очистка кэша,
  разбивка по типам, LRU-обновление, сообщение остаётся с `evicted`;
* сжатие: даунскейл до 1280, отсутствие апскейла, fallback битого файла, passthrough;
* крипто (`crates/client-core/src/crypto.rs`): roundtrip двух ключей, посторонний не
  расшифровывает, порча 1 байта ломает тег, порча медиа, формат отпечатка;
* слепой relay (`crates/server/tests/e2e_blind.rs`): в `messages.body` нет открытого
  текста, `tmp_relay/*.blob` — только шифртекст, нет сигнатур JPEG/WebM/PNG/GIF/RIFF/
  Ogg/PDF, MIME в БД — `application/octet-stream`;
* целостность (`crates/client-core/tests/e2e_tamper.rs`): порча 1 байта конверта или
  relay-файла → клиент не сохраняет сообщение/медиа, не отправляет `MEDIA_DELIVERED`,
  блоб остаётся на сервере;
* групповой E2E (`crates/client-core/tests/group_e2e.rs`): alice, bob, charlie читают
  одно текстовое сообщение и один файл, eve (не участник) не имеет ни чата, ни медиа
  и не может развернуть `wrapped_key`; панель `chat_e2e_info` показывает 3 отпечатка;
* групповое создание по HTTP (`crates/server/tests/e2e_blind.rs`): `POST /api/chats/group`
  виден всем участникам с одним названием и `kind=group`, `/members` отдаёт 3 ключа,
  неизвестный никнейм → `404` без частично созданной группы;
* звонки (`crates/server/tests/calls.rs`): полный жизненный цикл 1:1, выборочный
  групповой звонок (неотмеченный участник не получает `CallIncoming`, его
  `AcceptCall`/`CallSignal` отклоняются), завершение при обрыве WS инициатора,
  завершение после отказа всех приглашённых, таймаут дозвона;
* живой прогон на Android-эмуляторе (Android 35, x86_64, камера хоста Camo):
  runtime-разрешения `CAMERA`/`RECORD_AUDIO`, preview 480×480, запись кружка
  3–4 с (165–274 КБ WebM), голосовое 8.7 КБ, текст в обе стороны, скачивание
  и удаление блобов после ack; после перезапуска сервера клиенты сами
  переподключаются по WS.
* живой 1:1 видеозвонок Windows ↔ Android и групповой mesh из трёх клиентов:
  ICE `connected`, звук/видео в обе стороны, mute/камера/сворачивание/сброс,
  освобождение камеры после звонка; выборочный звонок не доходит до четвёртого
  участника группы;
* аккаунты (`crates/server/tests/security.rs`): регистрация кладёт в БД настоящий
  `$argon2id$`-хеш и делает первого пользователя админом; неверный пароль → `401`
  с неизменным `public_key`; дубликат ника → `409`; `429` + `Retry-After`;
  приглашения (нет кода / истёк / исчерпан / валидный с ростом `uses`); отзыв сессии
  и смена пароля закрывают WS и убивают старый токен; `ice-config` отдаёт
  `username="<expiry>:<user_id>"` и проверяемый независимым HMAC-SHA1 `credential`;
* живые прогоны 6B: два Windows-профиля + сервер — регистрация с паролем, неверный
  пароль, две сессии, мгновенный кик второй сессии, смена пароля, админский код
  приглашения, `ice-config` с TURN.

## 12. Ограничения

* iOS собирается только на macOS/Xcode (код под него архитектурно готов: `client-core`
  не зависит от ОС). На Windows проверяем Windows + Android.
* Для E2E оба участника должны обновиться до клиента с ключами: если у собеседника ещё
  нет `public_key`, отправка вернёт понятную ошибку вместо тихой отправки открытым текстом.
* После смены ключа/переустановки профиля старые E2E-сообщения остаются
  нерасшифровываемыми — это ожидаемое свойство forward secrecy, UI помечает их ошибкой.
* Регистрация — по никнейму и паролю (Argon2id); SMS/email и восстановление пароля
  не предусмотрены, сброс делает администратор сервера.
* На этой машине нет физического Android-телефона, но есть AVD `messeger_avd`:
  сборка, установка, runtime-разрешения, запись видеокружка/голосового и обмен
  сообщениями с Windows-клиентом проверены на эмуляторе с камерой хоста.
* Release APK подписывается debug-ключом Tauri; для публикации нужен свой keystore.
* Android Back обрабатывается приложением (модалки → чат → фон), но системный
  жест «домой» по-прежнему сворачивает приложение — это ожидаемо.
* Группы нельзя переименовать или покинуть из UI (серверный `leave` есть, кнопки нет);
  состав участников задаётся при создании.
