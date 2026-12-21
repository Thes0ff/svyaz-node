# Svyaz BLE probe — Windows x64, PowerShell 5.1

Скопируйте четыре файла комплекта в `C:\svyaz-ble-probe`, сохранив `.venv`
с Python 3.12 и bleak. Rust и сервер на ноутбуке не нужны. Сверьте часы.
Оставьте рядом только один тестовый Android `app.svyaz.node`: скрипт выбирает
единственный видимый сервис, UUID не удостоверяет устройство. Отключите сеть,
оставьте Bluetooth, используйте уже открытый аккаунт. Разрешите Bluetooth
и включите офлайн-режим. Перед smoke и новым прогоном выключите и включите
режим **на тестовом профиле**: это очищает всю радиоочередь, включая чужие
пакеты. Не отправляйте другие сообщения во время проверки.

В отдельной консоли с подключённым телефоном: `adb logcat -s SvyazBle:V`.

```powershell
cd C:\svyaz-ble-probe
.\.venv\Scripts\python.exe .\probe.py scan --seconds 330
.\.venv\Scripts\python.exe .\probe.py smoke
.\.venv\Scripts\python.exe .\probe.py inject --seconds 30
.\.venv\Scripts\python.exe .\probe.py watch
```

* `scan`: для быстрого поиска хватит 10 с. Тег из scan response меняется
  раз в 5 минут; CHANGED сравнивает теги в пределах одного адреса.
  При смене адреса появится новый номер. `pending` — ещё нет 8 байт тега.
* `smoke`: нужны RX write, TX read, отказ ATT 0x0D (13) на 4 байта и пустой TX
  за 5 с. Если WinRT скрыл код, проверьте `write rejected len=4 att=13`.
* `inject`: каждый запуск создаёт две временные стороны BlePair. Ожидаются
  single 1→0, fragmented 1→0 (запись в обратном порядке), hop2 2→1 с успешной
  расшифровкой и проверкой подписи на ноутбуке. Проверка дубликата требует
  минимум двух появлений hop2: между ними single должен встретиться один раз.
  При маленьком MTU увеличьте `--seconds` до 60. Кадр ≤ min(MTU−3, 512);
  при MTU < 170 даже минимальная капсула фрагментируется. hop0, hop3 и broken
  должны отсутствовать за время наблюдения. ATT success подтверждает запись.
  Отсутствие на TX не доказывает конкретную причину отбрасывания.
* `watch`: Ctrl+C для остановки, после разрыва повторный поиск по UUID.
  TX циклический. `valid:null` — сборка продолжается. `valid:true` проверяет
  формат, размер, срок и digest. Только inject имеет ключи текущего прогона.
  Укажите `--helper .\svyaz-ble-helper.exe` для другого расположения EXE.

Транзит не требует контакта. Тестовые ключи не закреплены на Android, поэтому
сообщение в чате не появится. Для штатного чтения нужен принятый личный чат
одного узла, свежие пины устройств и подписи (24 ч), подготовленные заранее
через сведения E2E с включённым BLE. После теста остановите режим.

## Хелпер отдельно

```powershell
$cases = .\svyaz-ble-helper.exe gen --max-frame 182 | ConvertFrom-Json
($cases | Where-Object { $_.case -eq 'fragmented' }).frames | .\svyaz-ble-helper.exe inspect
```

`inspect` принимает hex по строкам или аргументами. `gen --max-frame N --live`
после JSON-массива читает такие же строки до EOF, сохраняя ключи только в памяти.
Сборка из корня репозитория на машине разработчика после `. .\scripts\env.ps1`:

```powershell
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --offline --release -p messeger-crypto --example svyaz-ble-helper
```
