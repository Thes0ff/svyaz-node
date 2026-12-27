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
  `ttl_days` (90 дней) или `forever`. В `forever` отключена базовая очистка
  по возрасту, но отдельный лимит `media_retention_days` сохраняет силу.
  Базовая политика меняется без рестарта через
  `PATCH /api/admin/node/settings` (`media_retention_mode`,
  `media_max_disk_gb`, `media_ttl_days`) и в UI «Хранилище медиа».
* Метаданные в `media_blobs`: `size_bytes`, `is_preview`, `created_at`,
  `last_accessed_at`, `deleted_reason`. Для E2EE-вложений имя и MIME
  не записываются в эти поля. О восстановлении ключей см. [SECURITY.md](../../SECURITY.md).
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
  резолвятся через `resolve_migration_peer`. Если мигрировавший аккаунт был локальным
  на старом узле (`cert.old_node_id == own_node_id`), старый узел после проверки
  закреплённого `identity_pubkey`, монотонного `migration_seq` и подтверждения нового
  владельца создаёт теневого `new_username@new_node_id`, переносит на него членство в
  активных локальных direct-чатах и федеративных группах (сохраняя `local_chat_id` и
  историю), регистрирует алиас `fed-` chat id, шлёт `ContactMigrated` локальным
  собеседникам и `identity.chat_rebind` (с исходным `local_chat_id`) новому узлу.
  `MigrationNodeStatus.status` — `confirmed`/`queued`/`rejected`/`failed` (с
  `message`); ответ 4xx пира на `identity.migrated` никогда не считается
  подтверждённой доставкой и переводит запись outbox в `dead`.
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
