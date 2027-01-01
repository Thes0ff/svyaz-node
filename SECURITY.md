**English** | [Русский](#политика-безопасности)

## Security Policy

Svyaz is a self-hosted messenger. Each node has its own operator. The software
author does not operate other people's servers. This policy explains how to
report a vulnerability, where the trust boundaries lie and which security
properties every release must preserve.

### Reporting a vulnerability

1. **Do not open a public issue** or publish details until the vulnerability is fixed.
2. Use the contact listed by the node operator under “Contact for complaints
   and requests” in the node's legal documents, or contact the fork author
   privately on GitHub (Security → Report a vulnerability) if enabled.
3. Include the version (`Settings → About`), platform, steps to reproduce,
   expected and actual behavior, and impact on data confidentiality.

Remove tokens, keys and user data from examples. Include your contact details,
your terms for disclosing the report and whether you would like credit after the fix.

### Threat model

| Threat | Mitigation |
| --- | --- |
| Access to node storage | For E2EE messages, `messages.body = NULL`. Encrypted files are stored in `blobs/`. Consider the key recovery mode (see below). |
| Node impersonation during connection | Signed `/api/node/info` (Ed25519), trust-on-first-use (TOFU) pinning of the key and fingerprint, and recomputation of `node_id` |
| Forged S2S event | `svyaz-s2s-v1` signature, timestamp within ±5 minutes, single-use nonce and checks against `sender_node_id` spoofing |
| First-contact spam | Proof of work, a Requests folder and a limit of one message until the request is accepted |
| Device theft | Local history may contain device secrets and decrypted messages. Protect the OS account, disk and browser profile. A PIN locks the interface. |
| Update tampering | The independent client update feed uses an Ed25519 signature on `SHA256SUMS.txt` and SHA-256 hashes of the manifest and downloads. Tauri Updater uses separate artifact signatures. |
| Session secret exposed through SQLite or a URL | `sessions.token` stores a SHA-256 hash. The client sends the secret in the first `/ws` frame. When upgrading, check old proxy logs and backups: the migration does not scrub them. |
| Untrusted federation peer | `disabled`/`allowlist`/`blocklist`/`open` policy, a pinned peer key and an SSRF filter |

New registrations and administrator setup use `strict`. Existing accounts keep
their mode. In `server`, the operator can decrypt the device secret backup and
read data it protects. Switching to `strict` clears `identity_backup` and rejects
new uploads. SQLite secure deletion and a WAL checkpoint target the live database.
Readers can delay truncation. This cannot guarantee erasure of earlier backups,
filesystem or VM snapshots, exported copies or physical remnants on SSDs.
Switching modes does not revoke a secret someone already copied.

Keep the personal key offline. Its text export is unencrypted. A password or
administrator code restores account access. Without any surviving devices,
personal key or other usable backup, old history in strict mode is lost permanently.
The client encrypts a package containing the current device, the available
matching identity root and additional history keys, including the original
escrow device during migration. It reads legacy single-device packages too.
Native clients and the PWA store additional history keys separately for each node and account.
Older profile-wide history keys remain on disk. Because their owner is unknown,
the client ignores them when decrypting messages and creating new packages.
This isolation cannot remove keys already included in earlier packages.
Messages addressed only to another device, missing roots, expired files and
E2EE v3 sessions may not be recoverable. Keep original devices and snapshots.
When replacing a key keep both until success: before commit the previous key works;
after commit use the saved new one. Recovery validates the sealed escrow and history
keys: conflicting device secrets are rejected and temporary recovery material is
cleared. If an exchange is interrupted, the client repeats `prepare` and verifies
the stored package before repeating `exchange`. Device ownership is checked
atomically, and account bans revoke pending 2FA challenges and block recovery by
administrator code or legacy key after credential verification. Upgrade old
clients for registration, mode changes and personal recovery. TLS protects
transport; E2EE protects message content.
In both modes the node can see
participant and chat IDs, timestamps and sizes. Official channel posts and
system events may be in plaintext. Also consider whether you trust the node
that serves the PWA.

### Developer mailbox

Desktop and Android pin `SVYAZ_DEV_FEEDBACK_URL`, `SVYAZ_DEV_FEEDBACK_KEY_ID` and `SVYAZ_DEV_FEEDBACK_PUBLIC_KEY_B64` at compile time. Web/PWA embeds `VITE_DEVELOPER_FEEDBACK_URL`, `VITE_DEVELOPER_FEEDBACK_KEY_ID` and `VITE_DEVELOPER_FEEDBACK_PUBLIC_KEY_B64`; trust the host serving the web bundle. Use an HTTPS origin (HTTP only on loopback), a 1–64 character ID from `[A-Za-z0-9._-]` and a nonzero 32-byte public key in standard Base64. Missing or invalid settings, `SVYAZ_DEV_FEEDBACK_ENABLED=false` or `VITE_DEVELOPER_FEEDBACK_ENABLED=false` disable that build’s sender.

The active node supplies only a permission via `GET /api/node/info`: `policies.developer_feedback_enabled` defaults to true on older nodes. A failed check blocks sending, including before sign-in. Only an explicit submission sends a sealed bug report or suggestion to `/api/developer-feedback`, without session authorization, cookies or redirects. Complaints alone use `/api/feedback`; there is no fallback. Review optional logs (up to 65,536 bytes, full user agent omitted): technical IDs, contact details or free text may identify you to readers. Browser requests may disclose Origin and User-Agent. For cross-origin PWA delivery, the serving node must set `DEVELOPER_FEEDBACK_URL` to allow that specific origin in CSP `connect-src`; the receiver must allow CORS. This CSP setting cannot choose the recipient or key.

Only the designated receiver should set `DEVELOPER_FEEDBACK_RECEIVER_ENABLED=true` and list accepted key IDs in `DEVELOPER_FEEDBACK_ALLOWED_KEY_IDS` (comma-separated). Public submissions are unauthenticated. The receiver checks the envelope structure but cannot verify the encrypted content or sender. It sees timing, size and IP address (used for rate limiting in memory; proxies may log it). The mailbox stores ciphertext, key ID, record ID, status and timestamps. Entries older than 90 days are removed on submission or listing. Submissions that would exceed 2,000 entries or 256 MiB of serialized envelopes are refused.

Desktop reads the selected private key file locally. Rust decrypts reports from the active node in memory. Locking or leaving the inbox, signing out or changing nodes clears the loaded key and drops the displayed reports. Protect the original file separately; the app leaves it in place.

`DEVELOPER_FEEDBACK_READER_USER_IDS` grants access to list, update and delete by exact account ID (comma-separated). An empty list denies everyone, including node admins. Keep the decryption key offline: `svyaz-server developer-feedback-keygen` prints both keys to stdout. Never commit or log the output. Compromise of the private key exposes retained reports for that key. Optional `DEVELOPER_FEEDBACK_URL` permits the specified HTTP(S) origin in the PWA connection policy; it triggers no upload.

### Bridge trust boundary (§7.10)

A bridge node (VPS) serves home servers behind CGNAT. It **does not extend**
end-to-end encryption (E2E):

* E2E envelopes and encrypted media pass through without decryption. The node's
  keys are never sent to the bridge.
* TLS terminates at the VPS, so the bridge operator can see HTTP headers,
  session tokens and request metadata. Use a trusted VPS.
* The public URL `https://<VPS>/bridge/<home_node_id>` uses a single origin.
  The same VPS serves static assets and the PWA. IndexedDB and the TOFU pin
  are scoped by home node prefix.
* The bridge forwards only `/api/*` and `/ws`. The S2S signature covers the path
  **without** the `/bridge/<id>` prefix. The bridge strips only that prefix.

### Guest calls

* A guest link grants access only to an active SFU room. The node stores a
  SHA-256 hash of the token and shows the token in the URL only once.
* A `role=guest` JWT lasts one hour and allows only ICE and WebSocket signaling
  for its room. Other APIs return `403 guest_forbidden`.
* **DTLS-SRTP terminates at the SFU.** The node operator can access audio and
  video in guest calls and in regular SFU calls without frame-level E2EE.
  The [experimental profile](docs/architecture/sfu-frame-implementation.md)
  is off by default. Direct one-to-one calls do not use the SFU.

### Secrets and logs

* Never log passwords, keys, setup links or account snapshot contents. Use only
  session token prefixes for diagnostics. Exclude paths containing guest tokens
  from proxy logs.
* Never commit `server.env` or `.secrets/`.
* The node's legal documents and news are public. Keep users' personal data out of them.

### Supported versions

Only the latest minor release receives security fixes. Update the node and
clients: older builds do not receive patches.

---

[English](#security-policy) | **Русский**

## Политика безопасности

«Связь» — self-hosted мессенджер: у каждого узла свой оператор, а автор ПО не
является оператором чужих серверов. Этот документ объясняет, как сообщить об
уязвимости, что считается границей доверия и какие свойства обязаны
сохраняться в любом релизе.

### Как сообщить об уязвимости

1. **Не создавайте публичный issue** и не публикуйте детали до исправления.
2. Напишите на контакт, указанный оператором узла (поле «Контакт для жалоб и
   запросов» в правовых документах узла), или автору форка через приватный
   канал GitHub (Security → Report a vulnerability), если он включён.
3. Укажите: версию (`Настройки → О приложении`), платформу, шаги
   воспроизведения, ожидаемое и фактическое поведение, влияние на
   конфиденциальность данных.

Удалите из примеров токены, ключи и данные пользователей. Укажите, как с вами
связаться, условия раскрытия отчёта и хотите ли вы упоминания после исправления.

### Модель угроз

| Угроза | Защита |
| --- | --- |
| Доступ к хранилищу узла | Для E2EE-сообщений `messages.body = NULL`, зашифрованные файлы хранятся в `blobs/`. Учитывайте режим восстановления ключей (ниже). |
| Подмена узла при подключении | Подписанный `/api/node/info` (Ed25519), TOFU-пиннинг ключа и отпечатка, пересчёт `node_id` |
| Подделка S2S-события | Подпись `svyaz-s2s-v1`, timestamp ±5 мин, одноразовый nonce, анти-спуфинг `sender_node_id` |
| Спам первого контакта | Proof-of-Work, папка «Запросы», лимит одного сообщения до принятия |
| Кража устройства | В локальной истории могут быть секреты устройств и расшифрованные сообщения. Защитите учётную запись ОС, диск и профиль браузера. PIN блокирует интерфейс. |
| Подмена обновления | Для независимой ленты клиента — Ed25519-подпись `SHA256SUMS.txt`, SHA-256 манифеста и загрузок; у Tauri Updater отдельная подпись артефактов |
| Утечка сессии из SQLite или URL | В `sessions.token` хранится SHA-256; клиент передаёт секрет в первом кадре `/ws`. При обновлении проверьте старые журналы прокси и резервные копии: миграция их не очищает. |
| Чужой узел в федерации | Политика `disabled`/`allowlist`/`blocklist`/`open`, закреплённый ключ пира, SSRF-фильтр |

Новые аккаунты и первый администратор создаются в `strict`. Существующие
аккаунты сохраняют режим. В `server` оператор может расшифровать копию секрета
устройства и прочитать защищённые им данные. При переходе на `strict` узел
очищает `identity_backup` и отклоняет новые загрузки. Очистка SQLite и свёртка
WAL затрагивают текущую БД. Активные читатели могут задержать усечение WAL.
Удаление старых резервных копий, снимков ФС или ВМ, экспортов и физических
остатков на SSD не гарантируется. Если секрет уже скопирован, смена режима
не отзывает его.

Храните личный ключ отдельно. Текстовый экспорт не зашифрован. Пароль или код
администратора возвращает доступ к аккаунту. В строгом режиме при утрате всех
устройств, личного ключа и других пригодных копий история потеряна безвозвратно.
Клиент шифрует в пакете секрет текущего устройства, доступный соответствующий
корневой ключ и дополнительные ключи истории, включая исходную серверную копию
при миграции. Сохранено чтение прежнего одноключевого формата.
Нативные клиенты и PWA хранят дополнительные ключи истории отдельно для каждого узла
и аккаунта. Старые общие ключи профиля остаются на диске. Их владелец неизвестен,
поэтому клиент не использует их для расшифровки сообщений и создания новых пакетов.
Эта изоляция не удаляет ключи, уже попавшие в прежние пакеты. Сообщения только
для другого устройства, отсутствующие корневые ключи, файлы с истёкшим сроком
и сеансы E2EE v3 могут остаться недоступны. Сохраните исходные устройства и снимки.
До подтверждения замены храните оба ключа: до фиксации работает старый, после —
сохранённый новый. Восстановление проверяет запечатанную копию и ключи истории:
конфликтующие секреты устройства отклоняются, временные материалы очищаются.
При прерванном обмене клиент повторяет `prepare` и сверяет сохранённый пакет перед
повтором `exchange`. Владение устройством проверяется атомарно, а бан аккаунта
отзывает ожидающие 2FA-вызовы и блокирует восстановление по коду администратора
или старому ключу только после проверки учётных данных. Для регистрации, смены
режима и восстановления личным ключом обновите старые клиенты. TLS защищает
транспорт, E2EE — содержимое сообщений.
В обоих режимах видны идентификаторы участников и чатов, время
и размеры. Публикации официального канала и системные события могут быть
открытыми. Учитывайте также доверие к узлу, с которого загружается PWA.

### Ящик разработчика

Desktop и Android фиксируют `SVYAZ_DEV_FEEDBACK_URL`, `SVYAZ_DEV_FEEDBACK_KEY_ID` и `SVYAZ_DEV_FEEDBACK_PUBLIC_KEY_B64` при компиляции. Web/PWA встраивает `VITE_DEVELOPER_FEEDBACK_URL`, `VITE_DEVELOPER_FEEDBACK_KEY_ID` и `VITE_DEVELOPER_FEEDBACK_PUBLIC_KEY_B64`; важно доверять хосту, который отдаёт веб-сборку. Нужны HTTPS origin (HTTP только на loopback), ID из 1–64 символов `[A-Za-z0-9._-]` и ненулевой 32-байтный публичный ключ в стандартном Base64. При отсутствии или ошибке этих параметров, `SVYAZ_DEV_FEEDBACK_ENABLED=false` или `VITE_DEVELOPER_FEEDBACK_ENABLED=false` отправка в соответствующей сборке отключена.

Текущий узел выдаёт только разрешение через `GET /api/node/info`: при отсутствии `policies.developer_feedback_enabled` на старом узле действует `true`. Сбой проверки блокирует отправку, в том числе до входа. Только по действию пользователя ошибки и предложения уходят зашифрованными на `/api/developer-feedback` без авторизации сессии, cookie и редиректов. На `/api/feedback` уходят только жалобы, автоматической переадресации при ошибке нет. Проверяйте необязательные логи (до 65 536 байт, без полного user agent): технические ID, контакты и произвольный текст могут раскрыть личность читателям. Браузер может передать Origin и User-Agent. Для отправки PWA на другой origin узел, отдающий приложение, должен явно разрешить именно этот origin в CSP `connect-src` через `DEVELOPER_FEEDBACK_URL`, а приёмник — разрешить CORS. Настройка CSP не выбирает получателя и ключ.

Только на узле приёма задайте `DEVELOPER_FEEDBACK_RECEIVER_ENABLED=true` и перечислите допустимые идентификаторы ключей через запятую в `DEVELOPER_FEEDBACK_ALLOWED_KEY_IDS`. Приём публичный, без аутентификации. Узел проверяет структуру конверта, но не может проверить зашифрованное содержимое или отправителя. Ему видны время, размер и IP-адрес (для ограничения частоты в памяти; прокси может вести журналы). Ящик хранит шифротекст, идентификаторы ключа и записи, статус и время. При вставке или запросе списка удаляются записи старше 90 дней. Узел отклоняет обращения, которые превысили бы лимит в 2 000 записей или 256 МиБ сериализованных конвертов.

Desktop читает выбранный файл приватного ключа локально. Rust расшифровывает обращения с активного узла в памяти. При блокировке, закрытии ящика, выходе из аккаунта или смене узла клиент сбрасывает загруженный ключ и убирает расшифрованные записи с экрана. Защитите исходный файл отдельно: приложение оставляет его на месте.

`DEVELOPER_FEEDBACK_READER_USER_IDS` разрешает просмотр, изменение статуса и удаление по точному ID аккаунта (список через запятую). Пустой список запрещает доступ всем, включая администраторов узла. Храните ключ расшифровки офлайн: `svyaz-server developer-feedback-keygen` выводит оба ключа в stdout. Не сохраняйте вывод в Git или журналах. Утечка приватного ключа раскрывает сохранённые обращения для этого ключа. Необязательный `DEVELOPER_FEEDBACK_URL` разрешает указанный HTTP(S) origin в политике подключений PWA. Само задание адреса не запускает отправку.

### Граница доверия моста (§7.10)

Узел-мост (VPS) нужен домашним серверам за CGNAT, но **не расширяет** E2E:

* E2E-конверты и зашифрованные медиа проходят без расшифровки; ключи узла не
  передаются мосту.
* TLS завершается на VPS, поэтому оператор моста видит HTTP-уровень:
  заголовки, токены сессий, метаданные запросов. Используйте доверенный VPS.
* Публичный адрес `https://<VPS>/bridge/<home_node_id>` — один origin; статика
  и PWA раздаются тем же VPS, IndexedDB и TOFU-пин разделены по префиксу дома.
* Мост пропускает только `/api/*` и `/ws`; S2S-подпись покрывает путь **без**
  префикса `/bridge/<id>`, мост снимает только его.

### Гостевые звонки

* Гостевая ссылка даёт вход только в активную SFU-комнату; токен хранится на
  узле как SHA-256, в URL показывается один раз.
* JWT `role=guest` живёт 1 час и разрешает только ICE и WS сигналинг своей
  комнаты; остальные API отвечают `403 guest_forbidden`.
* **DTLS-SRTP заканчивается на SFU**: оператор узла технически может
  получить звук и видео гостевого звонка и обычного SFU-звонка без
  покадрового E2EE. [Экспериментальный профиль](docs/architecture/sfu-frame-implementation.md)
  выключен по умолчанию. Прямые звонки 1-на-1 не проходят через SFU.

### Секреты и логи

* Не записывайте в логи пароли, ключи, setup-ссылки и содержимое снимка
  аккаунта. Для диагностики используйте только префиксы токенов сессий.
  На прокси исключите из журналов пути с гостевыми токенами.
* `server.env` и `.secrets/` не коммитятся.
* Правовые документы и новости узла — публичные данные; не вставляйте в них
  персональные данные пользователей.

### Поддерживаемые версии

Исправления безопасности выходят в последнем минорном релизе. Обновляйте узел
и клиентов: старые сборки не получают патчи.
