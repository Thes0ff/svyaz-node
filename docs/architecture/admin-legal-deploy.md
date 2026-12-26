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
  (по умолчанию true), `max_upload_mb` (1–32768 МиБ на шифртекст,
  по умолчанию 200; свыше 200 — только по частям на локальном узле), `max_users?`,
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
  `processing_markdown` (необязательный отдельный текст согласия на обработку данных),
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
* **Согласия (3D).** При `require_acceptance=true` `POST /api/auth/register`
  требует `accepted_legal_version` и `checks` с `true` отдельно для каждого
  опубликованного документа (`terms`, `privacy`, `processing`), иначе
  `400 legal_acceptance_required`. Пропущенный флаг равен `false`. Непустой
  `processing_markdown` требует политики и добавляет `has_processing: true`
  в подписанную сводку. `POST /api/account/accept-legal { version, checks }`
  использует те же подтверждения (`409 legal_version_mismatch` при устаревании).
  `users.legal_accepted_version` / `legal_accepted_at` остаются в `UserDto`.
  `legal_consents` хранит первое серверное время в мс по пользователю, виду
  документа и общей редакции; старые значения не разворачиваются в отдельные
  согласия. Перед включением обновить клиенты. [Шаблоны](../legal/operator.md).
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
  `pub_date`, `platforms` с `signature`/`url`/`sha256`) плюс секции `server` и
  `android` (`version`, `url`, `sha256`, `notes`). Собирается
  `scripts/release-manifest.mjs` из артефактов workflow. Клиентский
  `apps/client/src/updateFeed.ts` чист: `parseUpdateManifest` (semver,
  HTTPS, sha256), `pickManifestAsset`, `resolveAppUpdate` (только строго
  новее), `isInstallableAsset`; тесты — `updateFeed.test.mjs`.
* Независимая лента клиента требует рядом с `latest.json` файлы `SHA256SUMS.txt`
  и `SHA256SUMS.txt.sig`. Клиент проверяет Ed25519-подпись байтов списка
  встроенным ключом релиза, затем единственную запись `latest.json` и SHA-256
  байтов манифеста. Для выпуска нужен `SVYAZ_SERVER_SIGNING_KEY`; без него
  workflow не создаёт подпись и клиент отклоняет ленту. Пользовательская лента
  PWA должна разрешать CORS для всех трёх файлов без редиректов. Штатный
  Tauri Updater отдельно проверяет подпись установщика своим ключом.
* **Desktop.** `tauri.conf.json plugins.updater` содержит публичный ключ
  оператора в `pubkey` и `endpoints` → `latest.json` релизов
  `Thes0ff/svyaz-node` (приватный ключ и пароль хранятся вне репозитория,
  `~/.svyaz-keys/`). Tauri-команда `check_app_update` (`async`, GET манифеста) и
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
  падает; упавшая сборка desktop/Android блокирует публикацию неполного
  релиза. `release-server.yml` оставлен ручным dry-run серверной части и не
  публикует теги (единственный публикатор — `release.yml`). `SECURITY.md` — раскрытие уязвимостей и модель угроз (включая
  границу моста §7.10 и DTLS-SRTP гостевых звонков);
  `docs/RELEASE_CHECKLIST.md` — единый чек-лист тега.
* Проверки: `cargo test -p messeger-server --test stage6_legal_and_updates`,
  `updateFeed.test.mjs`, `stage6Legal.test.mjs`, `nodeSetup.test.mjs`
  (4-частная подпись профиля).

## 9. Точки размещения `BOOSTY_URL`

Ссылка на поддержку живёт **ровно в одной константе** и нигде не
дублируется литералом:

1. `apps/client/src/projectLinks.ts` — `export const BOOSTY_URL = "https://boosty.to/svyaznode";`
   (единственный источник рядом с `PROJECT_REPO_URL`; тексты
   `SUPPORT_TITLE` = «Наш Boosty», `SUPPORT_TEXT`, `SUPPORT_CTA` — в
   `support.ts`).
2. `apps/client/src/components/SupportProject.tsx` — `SupportProjectLink`
   (href из `projectLinks.ts` и обработчик внешнего браузера), модалка «Наш
   Boosty», карточка `SupportProjectCard` и `BoostyPerksCard` («Связь на
   Boosty») берут URL из `projectLinks.ts`, тексты из `support.ts`.
3. `apps/client/src/components/Sidebar.tsx` — кнопка-пилюля «Наш Boosty»
   внизу списка чатов видна по умолчанию и открывает модалку без сетевого запроса.
   Скрыть при сборке: `VITE_SHOW_BOOSTY_SIDEBAR=false`. [Сетевые вызовы](../network-audit.md).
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
старых платёжных URL, а `boosty.to` встречается только в `projectLinks.ts`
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
* Для отключения `svyaz-update --auto` укажите `SVYAZ_AUTO_UPDATE=0` в
  `server.env` (также принимаются `false` и `no`). После запуска новой версии
  скрипт ждёт подтверждения до 45 секунд. После отката он записывает номер
  версии в `/etc/<layout>/failed-update-version`, где `<layout>` — `svyaz-node`
  или `svyaz`. Автообновление пропускает эту версию. `sudo svyaz-update`
  позволяет повторить установку вручную; успешное обновление удаляет отметку.
  Шаблоны `deploy/svyaz-update-trigger.*.example` не включаются установщиком.
* Формат серверных релизов (контракт `install.sh` и
  `.github/workflows/release.yml`, ручной dry-run — `release-server.yml`):
  голые musl-бинарники `svyaz-server-linux-x86_64` и
  `svyaz-server-linux-aarch64`, архив PWA `svyaz-web-dist.tar.gz`
  (распаковывается в корень веб-каталога) и `SHA256SUMS.txt`. Workflow
  собирает их `cargo zigbuild`; по тегу `v*` публикует в GitHub Release
  (`releases/latest/download`) `release.yml`, по `workflow_dispatch` — только
  артефакты прогона. `install.sh` не требует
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
* Оба варианта сайта `svyaz-node` задают `client_max_body_size 280M;`
  (200 МиБ × 4/3 при base64 + около 13 МиБ на E2EE и multipart),
  `proxy_request_buffering off;` и `proxy_read_timeout 3600s;`.
  Это запас на один запрос. Обычные бинарные PUT не требуют base64,
  но кадр в 1 МиБ с обрамлением уже превышает стандартный `1m` Nginx.
  `/bridge/` попадает в `location /`. Для существующего сайта проверьте
  `nginx -T` на каждом прокси, включая переопределения в `location`.
  При необходимости увеличьте число в `server` по максимальному телу
  запроса. `client_max_body_size 0;` отключает проверку только в Nginx;
  применяйте лишь при независимых ограничениях размера, частоты и числа
  соединений. Проверьте запас RAM/диска и лимиты приложения, затем
  `nginx -t && systemctl reload nginx`. Для загрузки по частям увеличивать
  лимит прокси до размера всего файла не требуется.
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

Текущая версия — **1.0.1** (`versionCode 1000001`). Бампать синхронно:
`Cargo.toml` + `Cargo.lock` (записи `messeger-*`); `crates/crypto-wasm/Cargo.toml`
+ его `Cargo.lock`; `package.json`, `src-tauri/tauri.conf.json`;
`public/sw.js` (`svyaz-node-<v>`),
`index.html`, `manifest`, `src/web/push.ts`, `src/web/commands.ts` — иконки
`?v=<v>`; `src/web/engine.ts` (`APP_VERSION`); тесты `crates/server/tests/*`.
Tauri вычисляет Android `versionCode` из версии приложения при сборке.

Релизы:

* `scripts/build-windows-release.ps1 -ServerUrl https://<узел>` — NSIS +
  `TAURI_SIGNING_*`; ключ апдейтера в `~/.svyaz-keys/` вне репозитория
  (не терять).
* `scripts/build-android-release.ps1 -ServerUrl https://<узел>` — arm64
  APK, keystore в `.secrets/` (**не терять**).
* В `tauri.conf.json` (`plugins.updater`) вписан публичный `pubkey`
  оператора и `endpoints` → `https://github.com/Thes0ff/svyaz-node/releases/latest/download/latest.json`;
  приватный ключ и пароль (`~/.svyaz-keys/updater.key`, `updater.pass`)
  никогда не коммитятся и задаются секретами GitHub Actions
  `TAURI_SIGNING_PRIVATE_KEY` / `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
