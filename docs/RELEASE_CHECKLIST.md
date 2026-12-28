# Чек-лист релиза «Связь»

До тега `v*` завершить подготовку. После публикации проверить артефакты и коммуникацию.

## 1. Версия

- [ ] `Cargo.toml` + `Cargo.lock` (`messeger-*`)
- [ ] `crates/crypto-wasm/Cargo.toml` + его `Cargo.lock`
- [ ] `apps/client/package.json`, `apps/client/src-tauri/tauri.conf.json`
- [ ] Проверить в выводе `aapt2 dump badging` версию APK. Tauri берёт
      `versionName` из `tauri.conf.json` и вычисляет `versionCode` по формуле
      `major * 1000000 + minor * 1000 + patch` (для `1.2.5` это `1002005`).
      Сгенерированный `tauri.properties` в Git не добавлять.
- [ ] `apps/client/public/sw.js` (`svyaz-node-<version>`), `index.html`,
      `manifest.webmanifest`, `apps/client/src/web/push.ts`,
      `apps/client/src/web/commands.ts` — иконки `?v=<version>`
- [ ] `apps/client/src/web/engine.ts` (`APP_VERSION`)
- [ ] версии в тестах `crates/server/tests/*`

- [ ] Сверить лицензии, NOTICE и авторство для каждой платформы. Приложить к бинарникам и APK архив с `LICENSE`, `THIRD_PARTY_NOTICES.md` и [LICENSES/](../LICENSES/README.md). Проверить доступность исходников MPL именно этих версий; при изменениях опубликовать изменённые исходники под MPL и обновить ссылки.

## 2. Гейты (обязательно чисто)

```powershell
. .\scripts\env.ps1
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check --manifest-path apps/client/src-tauri/Cargo.toml --target aarch64-linux-android
pnpm --dir apps/client test
pnpm --dir apps/client build
pnpm --dir apps/client build:web
```

- [ ] Все восемь команд зелёные.
- [ ] `git status --short -uall` не содержит сгенерированных файлов
      (`dist*`, `gen/`, `node_modules`, `src-tauri/target`).

## 3. Правовые документы узла

- [ ] `GET /api/node/legal` отдаёт актуальные ToS и Privacy (или шаблоны).
- [ ] В админке заполнен «Контакт для жалоб и запросов».
- [ ] Если узел публичный — включено «Требовать согласие при регистрации».
- [ ] Новая редакция увеличила `legal_version`; у залогиненных появилась
      плашка принятия.
- [ ] На экране подключения, в регистрации, в «О сервере» и в гостевом звонке
      документы открываются и не содержат сырого HTML.
- [ ] Правовые документы не противоречат `SECURITY.md` (модель угроз, граница
      моста, DTLS-SRTP гостевых звонков).

## 4. Независимые обновления

- [ ] `latest.json` собран workflow `Release` и содержит `version`, `notes`,
      `pub_date`, `platforms` (Windows/Linux), `server`, `android`.
- [ ] Каждый артефакт, включая `platforms`, имеет `sha256` в манифесте.
      Суммы совпадают с `SHA256SUMS.txt`, в котором есть одна строка `latest.json`.
- [ ] Задан секрет `SVYAZ_SERVER_SIGNING_KEY`; `svyaz-server release-verify
      --file SHA256SUMS.txt --sig SHA256SUMS.txt.sig` проходит со встроенным ключом.
- [ ] `tauri.conf.json` → `plugins.updater.pubkey` заменён на публичный ключ
      оператора (`pnpm exec tauri signer generate`), `endpoints` указывают на
      его `latest.json`.
- [ ] Автопроверка обновлений в клиенте: выключение даёт ноль фоновых
      запросов; кнопка «Проверить обновления» показывает версию и notes.
- [ ] Админская кнопка «Проверить обновления узла» отвечает
      `update_available` и не делает фоновых запросов.

## 5. Артефакты

- [ ] `svyaz-server-linux-x86_64`, `svyaz-server-linux-aarch64` (musl).
- [ ] `svyaz-third-party-licenses-<тег>.zip` приложен к релизу и учтён в `SHA256SUMS.txt`.
- [ ] `svyaz-web-dist.tar.gz` содержит `index.html` в корне и тот же комплект в `licenses/`. После распаковки проверить комплект и убедиться, что открытие `/licenses/LICENSES/Apache-2.0.txt` не меняет офлайн-копию `/`. В уже установленных PWA исключение `/licenses/` вступит в силу после обновления и активации `sw.js` в следующем релизе.
- [ ] Windows NSIS + `.sig`, Linux AppImage + `.sig`.
- [ ] Android APK (arm64, `minSdk 28`, пакет `app.svyaz.node`).
- [ ] `SHA256SUMS.txt`, `SHA256SUMS.txt.sig` и `latest.json` приложены к релизу.

## 6. Узел и установка

- [ ] Сверить `install.sh` с проверенным подписанным списком сумм релиза,
      затем протестировать `sudo bash install.sh` на чистой Ubuntu и Debian
      (x86_64 и, если есть, aarch64).
- [ ] `SVYAZ_PUBLIC_URL` задан до старта, QR ведёт на публичный адрес.
- [ ] Первый админ создан, `setup_required` погас, повторный claim → 409/410.
- [ ] TURN/SFU порты открыты, звонок 1-на-1 и групповой звонок проходят.
- [ ] Медиа: загрузка, превью, докачка `Range`, удаление по политике.
- [ ] Федерация: ping, DM, группа (если включена), блок-лист.
- [ ] Мост (если используется): статус `connected`, E2E DM через префикс.

## 7. Коммуникация

- [ ] До тега сверить и актуализировать обе версии `README.md` / `README.ru.md`, добавить запись со ссылкой на заметки в `CHANGELOG.md` / `CHANGELOG.ru.md`. Проверить переключатели языков и относительные ссылки.
- [ ] Подготовить два непустых файла `docs/releases/vX.Y.Z.en.md` (English) и `docs/releases/vX.Y.Z.md` (Русский, прежний путь). Сверить изменения, ограничения, миграции и команды. Для GitHub Release использовать абсолютные ссылки. Ссылку `**Full Changelog**` указать один раз в конце русского блока.
- [ ] Из корня выполнить `bash .github/release-notes.sh vX.Y.Z` с реальным тегом: проверить EN → `---` → RU. Один непустой файл публикуется отдельно только как запасной вариант. Если нет обоих, `release.yml` сохраняет ручной текст при повторе или генерирует заметки. Отсутствие перевода блокирует плановый релиз.
- [ ] До тега проверить и при необходимости обновить [EN](../SECURITY.md#security-policy) и [RU](../SECURITY.md#политика-безопасности) в `SECURITY.md`: модель угроз, хранение ключей и медиа, внешние соединения, поддерживаемые ветки и зависимости, раскрытие уязвимостей. Сверить этот чек-лист.
- [ ] Для публикации использовать `release.yml`. Ручной `release-server.yml` проверять на ветке: на теге `v*` он может создать релиз и заменить серверные артефакты.
- [ ] После публикации на GitHub сверить `README.md` и `README.ru.md` с версией и поведением релиза, а текст опубликованного Release — с выводом `release-notes.sh` (EN → `---` → RU).
- [ ] По заметкам релиза подготовить один анонс RU + EN для [news.json](../news.json) в общих `title` и `body`. Из корня обновить и переподписать ленту: `./scripts/publish-news.ps1 -Id 'release-vX.Y.Z' -Kind release -ServerVersion 'X.Y.Z' -Title $title -Body $body`. Подставить версию и тексты; для исправления сохранить прежний `id`. Проверить diff и опубликовать подписанный файл через PR в `main` (скрипт меняет файл только локально). Без ключа или согласования оставить черновик и команды, пункт не закрывать.
- [ ] На узле со стандартным источником и `official_news_enabled=true` после автосинхронизации проверить один пост с обоими языками в «Новостях Связи». Первый опрос через минуту после запуска, далее каждые два часа. При первом импорте видны только три последних поста. Не дублировать анонс вручную.
- [ ] `AGENTS.md` обновлён (этап, инварианты, новые команды).
- [ ] Ссылка «Наш Boosty» — единственная константа `BOOSTY_URL` в
      `apps/client/src/projectLinks.ts`, чужих платёжных адресов нет.
