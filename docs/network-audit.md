# Исходящие соединения и проверка отслеживаемых файлов (3D)

Статический срез клиента, сервера и манифестов. В проверенных путях не обнаружены сторонние SDK аналитики, маяки посещений или автоматическая выгрузка диагностического журнала разработчику. Это не трассировка всех платформ и зависимостей.

| Инициатор | Назначение, момент и данные |
| --- | --- |
| Сервер, `crates/server/src/community.rs` | **Включено по умолчанию.** Через 60 с после запуска, затем через 7200 с после попытки: GET `https://raw.githubusercontent.com/Thes0ff/svyaz-node/main/news.json` с возможным `If-None-Match`. Источник и возможные получатели перенаправлений видят IP выхода узла, время и HTTP-метаданные; ETag может связать запросы. Нет тела, JWT, ID пользователей, списка подписчиков или событий чтения. После проверки Ed25519 посты и список поддержки импортируются локально. Клиент читает их с узла. |
| Оператор новостей | Снять «Получать официальные новости Связи» (`official_news_enabled=false`): проверка политики до HTTP. Для изоляции с первого старта задать пустое значение `SVYAZ_NEWS_PUBKEY_B64` в окружении службы; для своего подписанного источника заменить ключ и `SVYAZ_NEWS_URL` (HTTPS). Не помещать секреты в URL. |
| Клиент, `App.tsx`, `SettingsScreen.tsx`, `updateFeed.ts` | При запуске нативный `check_update` проверяет канал узла (`auto_update_check=0` отключает); в PWA эта команда возвращает `null`. Ручная проверка в настройках — GitHub Releases (`api.github.com` для PWA, `github.com` для манифеста) либо заданная лента. Получатель видит IP клиента, время, версию HTTP/заголовки, возможный origin. Загрузка артефактов может перейти на CDN. |
| Сервер и установка | `/api/admin/update-check` по запросу администратора — GitHub Releases или `SVYAZ_UPDATE_FEED_URL`. Мастер SSH и установщик обращаются к GitHub за проверкой доступности, скриптом и релизами. Проверить отдельно таймеры обновлений ОС. |
| Соединения по функциям | HTTP/WS — выбранный узел, настроенный мост; федерация — другие узлы (маршрутизация, каталог, метаданные доставки). Звонки — ICE, адреса участников, STUN/TURN/SFU узла. Обнаружение LAN/mDNS, опциональный UPnP — локальная сеть. Логотип узла ограничен `/api/node/logo`. |
| Уведомления | При настройке и подписке — APNs, Google OAuth/FCM, Web Push или адрес UnifiedPush. Сервис доставки получает идентификатор назначения и сведения о доставке. Узел не отправляет в FCM текст сообщения, но событие может содержать имя отправителя или звонящего и идентификаторы. Без сервисной учётной записи на узле FCM отключён. Учесть поставщиков и страны в политике. |
| Жалоба | Только по выбору пользователя — `/api/feedback` текущего узла. Администратор читает жалобу и прикреплённые логи. |
| Ошибка или предложение | Проверка `GET /api/node/info` текущего узла при открытии настроенной формы и перед отправкой. `policies.developer_feedback_enabled=false` или сбой проверки блокирует отправку; отсутствующее поле означает `true`. По нажатию пользователя — зашифрованный `POST /api/developer-feedback` на заданный при сборке origin без Authorization, cookie и редиректов. Нет переотправки на `/api/feedback`. Приёмник видит IP, время, размер, ID ключа, возможны Origin и User-Agent. |

Параметры сборки: префикс `SVYAZ_DEV_FEEDBACK_` (Desktop/Android) или `VITE_DEVELOPER_FEEDBACK_` (Web/PWA) и суффиксы `URL`, `KEY_ID`, `PUBLIC_KEY_B64`, `ENABLED`. Без корректного получателя либо при `ENABLED=false` внешней отправки нет. Серверный `DEVELOPER_FEEDBACK_URL` добавляет только явно указанный origin в CSP `connect-src` PWA, без `*` или `https:`. Для другого origin нужен CORS на приёмнике. `diagnostics.ts` фильтрует до 400 локальных записей. Логи прикладываются по согласию после возможности предпросмотра (до 65 536 байт с заголовком без полного user agent).

## Git-tracked secrets and local paths

Scope: files tracked by Git in this checkout, reviewed for accidentally
committed credentials/private keys and machine-specific absolute paths. The
untracked `screenshots/` directory was not included. Generated/build and
dependency data (`gen/`, `target/`, `node_modules/`, lockfiles) were not opened.

## Findings

- No committed credential files were found in the tracked path inventory
  (private-key, keystore, environment-secret, or `.secrets/` paths).
- No actionable embedded credential was identified in the source/configuration
  paths inspected. The repository's documented updater and release credentials
  are references to externally supplied secrets, not embedded values.
- A Windows user-profile path appears in
  `apps/client/src-tauri/src/autostart.rs` only as a unit-test input/output
  fixture (`C:\Users\Иван\...`); it is synthetic test data, not a deployed
  path or credential.
- A `C:\work` value in `apps/client/src-tauri/src/instance.rs` is likewise a
  test fixture. It does not configure runtime storage.
- `apps/client/src-tauri/tauri.conf.json` contains the public updater key and
  public release-feed URL; these are verification inputs, not private signing
  material.

## External-link check

`SupportProjectLink` uses `openSupportProject` → `openExternal` with the fixed
`BOOSTY_URL` and no internal parameters. PWA uses `noopener,noreferrer`;
Tauri invokes the system browser. The anchor also sets `rel="noopener noreferrer"`.
The sidebar support entry is visible by default. To hide it, build with
`VITE_SHOW_BOOSTY_SIDEBAR=false`.
The flag applies to the client build, across nodes. Settings, installation
help and `/download` retain separate links. Opening the sidebar modal makes
no Boosty request. Following a link exposes the browser IP and potentially
existing cookies to that site. Operator support links are separately configured.

This is a repository snapshot audit, not a substitute for checking deployment
environment files, release secrets, or Git history for previously committed
secret values.
