# AGENTS.md — ядро правил проекта «Связь»

> Загружается на каждом ходе: только инварианты, карта workspace, гейты, критичные грабли и ссылки на подробные спецификации. Детали этапов и подсистем лежат в `docs/architecture/` — читай только нужный файл перед правкой соответствующей области.

## 1. Цель и границы репозитория

«Связь» (`Svyaz`) — лёгкий **суверенный self-hosted мессенджер**:

* один Rust-бинарник `svyaz-server` (crate `messeger-server`) + SQLite, без Redis/Postgres/Node/внешних брокеров;
* встроенные SFU (`str0m`) и TURN/STUN в том же бинарнике;
* E2E для переписки по умолчанию. Узлу видны метаданные доставки (идентификаторы, время, размеры); официальные публикации и системные события могут быть открытыми. В режиме `server` узел может восстановить секрет устройства из резервной копии. В групповых и гостевых звонках DTLS-SRTP завершается на SFU;
* децентрализованная федерация узлов, гостевые SFU-звонки, переносимая личность и узлы-мосты за CGNAT.

Репозиторий — чистый **форк узла**: никаких чужих доменов, IP и платёжных ссылок в коде по умолчанию. Внутренние протокольные имена `messeger-*`, `MESSENGER_*`, `MESSEGER_*`, `dpi.rs`, `DPI_*`, `dpi_quic` **не переименовывать** (совместимость). В UI использовать формулировки «адаптивный QUIC-транспорт», «устойчивое соединение», «сквозное шифрование (E2E)» — без слов «обход блокировок», «анти-DPI», «СКЗИ».

Все этапы дорожной карты **0–6 реализованы** (версия `1.2.4`, `versionCode 1002004`).

## 2. Идентификаторы, порты и Workspace

* **Клиент:** `app.svyaz.node`, `productName = Svyaz`, exe `svyaz-node.exe`, профиль `%LOCALAPPDATA%\svyaz-node`, deep link `svyaz-node://invite/<CODE>` и `svyaz-node://setup?...` (`svyaz://` и `messeger://` принимаются на вход), префикс web storage/событий `svyaz-node-`.
* **Сервер:** бинарник `svyaz-server`, ключ узла `<data_dir>/node_identity.key` (Ed25519, `0600`), unit `svyaz-server.service`, каталог `./svyaz-data` (dev) / `/var/lib/svyaz` (prod).
* **Порты:** `8443` (prod HTTP/API/WS), `8088` (dev HTTP), `3578/udp` (TURN/STUN), `3579/udp` (SFU), `49352–49452/udp` (TURN relay), `5179`/`5180` (Vite dev Tauri/PWA).
* **Crates:** `shared` (DTO/WS/порты), `crypto` (X25519/HKDF/XChaCha20-Poly1305/SVYZCH01/recovery; `crypto-wasm` вне workspace), `media-sanitize`, `transport` (адаптивный UDP/QUIC), `media-sfu` (`str0m` + STUN/TURN), `audio-engine` + `native-call`, `server` (axum + rusqlite + `BlobStore`), `client-core` (`Engine`), `apps/client` (Tauri v2 + React + PWA `src/web/`), `third-party/str0m-rust-crypto`.

## 3. Жёсткие инварианты

1. **Хранение медиа на узле:** зашифрованные блобы хранятся в `<data_dir>/blobs/` (`BlobStore`), `tmp_relay/` — только временные чанки. Политика узла (`max_disk_gb`/`ttl_days`/`forever`) определяет вытеснение, оригиналы удаляются раньше превью. Отдельный лимит `media_retention_days`, если задан, действует и при `forever`.
2. **Хранение E2E-сообщений:** `messages.body = NULL`, текст, имя файла и MIME находятся внутри зашифрованной нагрузки, relay отдаёт `application/octet-stream`. В режиме восстановления `server` (по умолчанию) узел может расшифровать копию секрета устройства и получить доступ к защищённым этим ключом данным. При переходе на `strict` узел очищает `identity_backup` и отклоняет новые загрузки копии. В старых резервных копиях БД она может сохраниться.
3. **E2E v2:** `msg_key` заворачивается на каждое устройство участников (`wrapped_keys`); конверт v1 читается; устройства без `public_key` пропускаются.
4. **Только pure Rust:** без системного OpenSSL, CMake, `aws-lc-rs`, C++ (`RustCrypto`, `rustls`/`ring`, `rusqlite` bundled, патч `str0m`).
5. **Секреты:** не логируются и не коммитятся (токены в логах — только префиксом); ключевой материал в `SecretBytes`/`SecretVec` с `zeroize`. Приватный `IdentityRootKey` и пароль снимка никогда не уходят на сервер. В режиме `server` резервируется отдельный секрет устройства (§3.2). Ключ подписи обновлений Tauri и пароль хранятся вне репозитория (`~/.svyaz-keys/updater.key`, `updater.pass`), в GitHub Actions — секреты `TAURI_SIGNING_PRIVATE_KEY` и `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
6. **SQLite:** миграции строго аддитивные (`CREATE TABLE IF NOT EXISTS`, `ensure_column`); `CREATE INDEX` по новой колонке — только после миграции. Мьютекс БД не реентрантный; не держать guard через `.await`/сеть.
7. **Права и каналы:** чужой чат/сообщение → `404` (pending-приглашение → `403`); звонки в каналах (`is_channel || is_official`) запрещены (`group_call_unavailable`); гостевой JWT изолирован своей SFU-комнатой (`403 guest_forbidden` на остальных API). Без покадрового E2EE оператор SFU может получить звук и видео групповых и гостевых звонков. Экспериментальный профиль покадрового E2EE по умолчанию выключен.
8. **Кодировка скриптов:** `.ps1` и `.nsh` с кириллицей — только UTF-8 **с BOM**.
9. **`BOOSTY_URL`:** единственная JS-константа в `apps/client/src/projectLinks.ts` (и константа в `crates/server/src/download_page.rs`), значение `https://boosty.to/svyaznode`, подпись кнопки — «Наш Boosty», открытие только через `openExternal`.
10. **Никаких чужих адресов:** адрес узла задаётся конфигом/env, релиз с dev-адресом не собирать.
11. **Синхронизация публичных текстов и новостей:** после каждого изменения сверять `README.md` (EN) и `README.ru.md` (RU) с кодом и текущей версией. Во всех публичных текстах сохранять нейтральный тон self-hosted проекта, различать автора ПО и оператора узла, не обещать абсолютную анонимность или обход блокировок.
    * Для каждого `vX.Y.Z` обновлять оба README при упоминании версии или изменении поведения, оба журнала (`CHANGELOG.md`, `CHANGELOG.ru.md`) и заметки `docs/releases/vX.Y.Z.en.md` + `docs/releases/vX.Y.Z.md`. После публикации сверять на GitHub оба README и текст Release (EN → `---` → RU) с подготовленными файлами.
    * При каждом релизе и при изменениях модели угроз, хранения ключей или медиа, внешних соединений, поддерживаемых веток, зависимостей или порядка раскрытия уязвимостей проверять и при необходимости обновлять обе части `SECURITY.md` (EN/RU).
    * Для каждого релиза готовить по заметкам один пост RU + EN в корневом `news.json` (общие `title` и `body`, без новых полей). Обновлять и переподписывать только через `scripts/publish-news.ps1`, не править вручную в обход `signature`, не коммитить и не логировать приватный ключ. Без ключа или подтверждения публикации предоставить готовые тексты RU + EN и точные команды подписи и публикации.
    * После публикации подписанного файла в `main` проверить пост в «Новостях Связи»: при `official_news_enabled=true` узел синхронизирует ленту автоматически. Не дублировать через API или интерфейс.

## 4. Инварианты Desktop (Tauri / Windows)

* **Нет блокировок главного потока:** любая `#[tauri::command]`, трогающая `Db`, файлы, сеть, Argon2 или аудио-устройства, обязана быть `async fn` + `blocking(...)` (`spawn_blocking`).
* **Обработчики окна (`CloseRequested`, `Focused`):** не вызывать `Engine::db()` — флаги оболочки живут в атомиках `ShellSettings`, работа с БД уходит в отдельный поток.
* **Чистый выход:** перед `app.exit(0)` всегда ставить `IS_QUITTING`, чтобы `prevent_close()` не оставлял зомби-процесс и мёртвый трей; sidecar и аудио гасятся с таймаутом (бюджет 1.5 с + watchdog 5 с).
* **Оверлей, фокус, инстансы:** не вызывать `show()/unminimize()/set_focus()` на уже видимом окне; `toast`-оверлей прячется на `Focused(true)`; один процесс на профиль через `src-tauri/src/instance.rs`; лог оболочки — `shell-desktop.log`.
* **Трей:** tooltip принадлежит unread-бейджу; статус локального узла писать только в `tray_node_status`.
* **Sidecar:** `bundle.externalBin` живёт только в overlay-конфиге `apps/client/src-tauri/tauri.sidecar.conf.json` и передаётся через `--config src-tauri/tauri.sidecar.conf.json` при релизной сборке (NSIS/AppImage/deb); базовый `tauri.conf.json` без `externalBin`, `build.rs` его не подмешивает, чтобы `cargo check`/`tauri dev` работали с пустой `src-tauri/binaries/`.

## 5. Окружение и обязательные гейты

На `C:` мало места — перед сборкой выполнять `. .\scripts\env.ps1` (размещает кэши в `.cache\` от корня репозитория, здесь `CARGO_HOME=G:\svyaz-node\.cache\cargo-home`, и задаёт `MESSEGER_DEV_SERVER_URL=http://127.0.0.1:8088`).

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check --manifest-path apps/client/src-tauri/Cargo.toml --target aarch64-linux-android
pnpm --dir apps/client test
pnpm --dir apps/client build
pnpm --dir apps/client build:web
```

* Не запускать `pnpm --dir apps/client build` параллельно с `cargo build/test` клиента (`tauri-build` встраивает `dist/`).
* Каждый новый frontend-тест добавлять в явный список `apps/client/package.json` → `scripts.test` (`node --test` strip-only: без `enum`, `namespace`, parameter properties).
* Android `minSdkVersion = 28` обязателен (AAudio); `apps/client/src-tauri/gen/` и `.local-profiles/` не коммитить; после смены `identifier` перегенерировать `tauri android init`.
* Ресурсы: не более 1–2 субагентов одновременно; не дублировать чтение одних и тех же файлов.
* Не читать `target/`, `dist/`, `node_modules/`, `Cargo.lock`, `pnpm-lock.yaml`, `gen/`.
* Если правка не помогла — откатить её и пересмотреть причину, а не накручивать фиксы поверх ошибки.

## 6. Главные грабли

* `ensure_device_key_published` после входа/restore обязателен (`NoWrappedKey` ≠ `IntegrityError`); `catchUp`/`catch_up_all` — после каждого открытия WS, restore и возврата вкладки.
* `listen` событий Tauri должен быть стабильным; `blob:` URL освобождать при вытеснении из LRU; не ставить внешнюю `.avatar`-обёртку вокруг `<Avatar>`; не вешать `backdrop-filter` на постоянный хром (ломает мобильный скролл).
* `--setup-info-file` держать только в каталоге профиля, не логировать и не коммитить.
* В `str0m` SFU каждый раунд обязателен `Input::Timeout` от pump, иначе ICE не стартует; в групповом звонке `transceiver.direction = "sendonly"` до `createAnswer()`, `<RemoteAudio>` выше `if (minimized)`.
* При смене `mainBinaryName` обновить `taskkill` в `nsis/hooks.nsh`.

## 7. Карта подробной документации (`docs/architecture/`)

Читай только релевантный файл перед изменениями в соответствующей подсистеме:

| Если меняешь… | Читай файл |
| :--- | :--- |
| Ядро сервера/клиента, онбординг 1A–1B, TOFU, sidecar 1C, транспорт, TURN/SFU, аудио, нативные звонки, Windows/Android/iOS | `docs/architecture/core-and-subsystems.md` |
| Федерацию 2A–2C (S2S, DM, каталог, PoW, «Запросы»), федеративные группы 3A и звонки 3B | `docs/architecture/federation.md` |
| Постоянное хранилище медиа и превью 2D, переносимую личность 4A, узлы-мосты за CGNAT 4B | `docs/architecture/storage-identity-bridge.md` |
| Гостевые звонки, политики, брендинг, Админ-пак 5, правовые доки и автообновления 6, `BOOSTY_URL`, Docker/deploy, чеклист версий и релизов | `docs/architecture/admin-legal-deploy.md` |
| Публичные тексты, безопасность, релиз и новости | [README EN](README.md), [RU](README.ru.md), [CHANGELOG EN](CHANGELOG.md), [RU](CHANGELOG.ru.md), [SECURITY.md](SECURITY.md), [чек-лист](docs/RELEASE_CHECKLIST.md), [news.json](news.json), [скрипт подписи](scripts/publish-news.ps1) |
