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
* При первом PATCH политик администратором ранее одобренные `allowed`
  переносятся в правила `allow` по `node_id` в той же транзакции. Блокировки
  сохраняют приоритет. При последующем сохранении, в том числе после удаления
  правила, список не дополняется. Для уже сохранённой пустой политики старые
  одобрения нужно проверить и при необходимости вернуть вручную.
  Автоматическое обнаружение по правилу сохраняет ключ как `tofu`:
  доступ даёт само правило. Обнаружение не заменяет явное одобрение пира
  для режима личных сообщений `trusted_nodes` и не снимает блокировку.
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
* `POST /api/federation/delivery` с `chat_id` и `message_ids` (до 500)
  возвращает участнику `off` и `states` только для его исходящих сообщений.
  `pending` — очередь, `retry` — временная ошибка, `dead` — попытки прекращены,
  `delivered` — удалённый узел подтвердил `accepted` или `duplicate`.
  Прочтение учитывается отдельно. Отсутствие статуса не подтверждает доставку.
  Для групп проверяются все события `group.submit` или `group.fanout` этого
  сообщения в локальной очереди. Дальнейшая доставка участникам за пределами
  локальной очереди неизвестна.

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
  `POST .../blobs/:media_id/ack`. Отправитель отмечает доставку и хранит блоб
  по политике узла. Клиент никогда не ходит на чужой узел: скачивание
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
* Полный ответ HTTP 200 дополнительно содержит `snapshot: {updated_at, signature}`.
  Подпись Ed25519 (обычный Base64) проверяется закреплённым ключом отвечающего
  узла. Подписаны строки через LF: `svyaz-directory-snapshot-v1`, nonce запроса,
  время в мс, число записей, затем подписи записей в порядке ответа.
  Снимок отзывает отсутствующие записи только своего узла, включая последнюю
  при `entries: []`. Время последнего снимка сохраняется, старые записи из
  gossip не восстанавливаются. Сетевые ошибки, частичный ответ и неверная
  подпись не отзывают записи. У старых узлов и при превышении 10 000 локальных
  записей снимка нет: работает слияние подписанных записей с обычным TTL.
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
