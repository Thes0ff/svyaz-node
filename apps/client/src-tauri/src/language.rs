use std::sync::atomic::{AtomicBool, Ordering};

static RU: AtomicBool = AtomicBool::new(cfg!(test));

pub fn set(ru: bool) {
    messeger_client_core::i18n::set_language(ru);
    RU.store(ru, Ordering::Relaxed);
}
pub fn russian() -> bool {
    RU.load(Ordering::Relaxed)
}

#[cfg(desktop)]
pub fn unread(count: i64) -> &'static str {
    if !russian() {
        return if count == 1 {
            "unread message"
        } else {
            "unread messages"
        };
    }
    match (count % 10, count % 100) {
        (1, n) if n != 11 => "непрочитанное сообщение",
        (2..=4, n) if !(12..=14).contains(&n) => "непрочитанных сообщения",
        _ => "непрочитанных сообщений",
    }
}

pub fn text(english: &'static str) -> &'static str {
    if !russian() {
        return english;
    }
    match english {
        "Local hosting is available only on desktop" => "Локальный сервер можно запустить только на компьютере",
        "While you were away" => "Пока вас не было",
        "Sign in to your account" => "Войдите в аккаунт",
        "Unknown node document" => "Неизвестный документ узла",
        "Node unavailable" => "Узел недоступен",
        "Node response too large" => "Слишком большой ответ узла",
        "Invalid node response" => "Некорректный ответ узла",
        "Could not verify keys or transition chain. Check the connection and v3/fed3 support." => "Не удалось проверить ключи или цепочку переходов. Проверьте соединение и поддержку v3/fed3.",
        "Check your local password and node support for v3" => "Проверьте локальный пароль и поддержку v3 на узле",
        "BLE/LAN offline routing is unavailable for chats with upgraded encryption" => "Офлайн-маршрут BLE/LAN недоступен для чатов с обновлённым шифрованием",
        "Session expired. Unlock storage and check device keys." => "Сессия устарела. Разблокируйте хранилище и проверьте ключи устройств.",
        "Secure E2EE storage locked" => "Защищённое хранилище E2EE заблокировано",
        "Could not verify secure call" => "Не удалось проверить защищённый звонок",
        "Use the signed update in Settings" => "Используйте подписанное обновление в настройках",
        "empty update path" => "пустой путь к обновлению",
        "update file not found" => "файл обновления не найден",
        "Update already in progress" => "Обновление уже выполняется",
        "automatic updates are available only on desktop" => "автоматическое обновление доступно только в настольном приложении",
        "Linux automatic updates require AppImage" => "Автообновление Linux доступно только для AppImage",
        "No SHA-256 for this platform" => "Нет SHA-256 для этой платформы",
        "Invalid installer SHA-256" => "Некорректный SHA-256 установщика",
        "Release changed. Check for updates again." => "Релиз изменился. Проверьте обновления ещё раз.",
        "No new versions found" => "Новых версий не найдено",
        "Enter an HTTPS installer URL without credentials" => "Нужен HTTPS-адрес установщика без учётных данных",
        "The server does not yet offer an update for this version. Download the installer manually." => "Сервер ещё не отдаёт обновление для этой версии. Скачайте установщик вручную.",
        "Download timed out" => "Истекло время ожидания загрузки",
        "End the call or microphone test and retry installation" => "Завершите звонок или проверку микрофона и повторите установку",
        "Installer SHA-256 does not match the manifest" => "SHA-256 установщика не совпадает с манифестом",
        "only HTTP(S) links allowed" => "разрешены только http(s)-ссылки",
        "file not downloaded yet" => "файл ещё не скачан",
        "could not locate downloads folder" => "не удалось определить папку загрузок",
        "file not found on device" => "файл не найден на устройстве",
        "opening files is unavailable on this device" => "открытие файлов на этом устройстве недоступно",
        "this device cannot show a file in its folder" => "показать файл в папке на этом устройстве нельзя",
        "file missing from local cache" => "файл отсутствует в локальном кэше",
        "Secure calls require end-to-end frame encryption" => "Защищённый звонок требует сквозного шифрования кадров",
        "📷 Photo" => "📷 Фото",
        "🎥 Video" => "🎥 Видео",
        "⭕ Video message" => "⭕ Видеосообщение",
        "🎤 Voice message" => "🎤 Голосовое сообщение",
        "🎵 Audio" => "🎵 Аудио",
        "📎 File" => "📎 Файл",
        "New message" => "Новое сообщение",
        "Svyaz" => "Связь",
        "Open Svyaz" => "Открыть Связь",
        "My server: —" => "Мой сервер: —",
        "Start my server" => "Запустить мой сервер",
        "Restart my server" => "Перезапустить мой сервер",
        "Minimize to tray" => "Свернуть в трей",
        "Quit" => "Выйти",
        "Home node" => "Домашний узел",
        "Remove the trailing / from the external address" => "Внешний адрес должен быть без хвостового /",
        "Enter a bridge HTTPS address without a path" => "Укажите HTTPS-адрес моста без пути",
        "port must be between 1 and 65535" => "порт должен быть в диапазоне 1–65535",
        "node name cannot be empty" => "имя узла не может быть пустым",
        "node name exceeds 64 characters" => "имя узла длиннее 64 символов",
        "choose a node data directory" => "выберите каталог данных узла",
        "svyaz-server not found. Build the node (`cargo build -p messeger-server`) or install the release next to the app." => "Не найден svyaz-server: соберите узел (`cargo build -p messeger-server`) \
             или установите релиз рядом с приложением.",
        "Bundled server missing from the app directory. Reinstall Svyaz or choose another startup method." => "Встроенный сервер не найден: компонент сервера отсутствует рядом с \
             приложением. Переустановите «Связь» или выберите другой способ запуска.",
        "svyaz-server not found" => "Не найден svyaz-server",
        "log is empty" => "журнал пуст",
        "running" => "работает",
        "stopped" => "остановлен",
        "not found" => "не найден",
        "Check the action and local node address" => "Проверьте действие и локальный адрес узла",
        "Could not start node management" => "Не удалось запустить управление узлом",
        "Action unavailable. Check node version, expiration and existing links" => "Операция недоступна. Проверьте версию узла, срок и существующие привязки",
        "Invalid local node response" => "Некорректный ответ локального узла",
        "folder picker closed" => "диалог выбора каталога закрылся",
        "SSH connection failed. Check the VPS address, port and firewall." => "Не удалось подключиться по SSH. Проверьте адрес, порт и фаервол VPS.",
        "Timed out. Check your network and VPS status." => "Время ожидания истекло. Проверьте сеть и состояние VPS.",
        "Connection interrupted. Check installation status on the VPS." => "Соединение прервано. Проверьте состояние установки на VPS.",
        "Check the host, port (1–65535), username and node domain or IPv4 address." => "Проверьте хост, порт (1–65535), имя пользователя и домен или IPv4 узла.",
        "[setup link hidden]" => "[setup-ссылка скрыта]",
        "token=[hidden]" => "token=[скрыт]",
        "port closed or SSH service stopped (connection refused)" => "порт закрыт или SSH-служба не запущена (connection refused)",
        "TCP connection timed out" => "истекло время ожидания TCP-соединения",
        "permission denied" => "соединение запрещено (permission denied)",
        "network unreachable" => "сеть недоступна (network unreachable)",
        "host unreachable" => "хост недоступен (host unreachable)",
        "address not available" => "адрес недоступен (address not available)",
        "server sent an unknown key" => "сервер прислал неизвестный ключ",
        "invalid server key signature" => "неверная подпись ключа сервера",
        "SSH connection timed out" => "таймаут SSH-соединения",
        "server closed SSH connection" => "сервер закрыл SSH-соединение",
        "SSH key or signature error" => "ошибка ключа или подписи SSH",
        "invalid SSH client configuration" => "некорректная конфигурация SSH-клиента",
        "Installation incomplete. Check the GitHub release, DNS, ports 80/443 and HTTPS certificate issuance." => "Установка не завершена. Проверьте релиз на GitHub, DNS, порты 80/443 и выпуск HTTPS-сертификата.",
        " No exit code received." => " Код выхода не получен.",
        "Check TURN address. Passwords in URLs are prohibited." => "Проверьте адрес TURN. Пароли в URL запрещены.",
        "Installation already in progress" => "Установка уже выполняется",
        "Canceled. Changes already made on the VPS remain in effect." => "Операция отменена. Уже выполненные изменения на VPS сохраняются.",
        "Enter a password or key up to 64 KiB" => "Введите пароль или ключ до 64 КиБ",
        "SSH key changed! Check the VPS and retrieve the fingerprint again." => "Ключ SSH изменился! Проверьте VPS и получите отпечаток заново.",
        "Signing in via SSH" => "Вход по SSH",
        "Checking OS, privileges, curl, disk space and GitHub access" => "Проверка ОС, прав, curl, места и доступа к GitHub",
        "Running install.sh" => "Запуск install.sh",
        "Ubuntu or Debian with systemd required" => "Нужен Ubuntu или Debian с systemd",
        "Root or passwordless sudo required" => "Нужен root или sudo без запроса пароля",
        "Install curl on the VPS." => "На VPS нет curl. Установите пакет curl.",
        "At least 1 GB of free space required in /var" => "Нужно не менее 1 ГБ свободного места в /var",
        "VPS cannot reach github.com" => "VPS не может подключиться к github.com",
        "[hidden]" => "[скрыт]",
        "TCP port 443 is occupied" => "TCP 443 занят",
        "UDP port 357" => "UDP 357",
        "Port 443 is in use. Choose proxy-only on the VPS and connect the existing proxy." => "Порт 443 занят. Выберите proxy-only на VPS и подключите существующий прокси.",
        "Free UDP ports 3578/3579 on the VPS and allow them in the hosting provider’s firewall." => "Освободите UDP 3578/3579 на VPS и разрешите их в сетевом экране хостера.",
        "Not enough disk space" => "Мало места",
        "Free space in /var on the VPS." => "Освободите место в /var на VPS.",
        "signed GitHub release is unavailable" => "Недоступен подписанный релиз",
        "Check access to GitHub Releases from the VPS and verify a signed release exists." => "Проверьте доступ VPS к GitHub Releases и наличие подписанного релиза.",
        "No link for this address. Check the node and run svyaz-server --print-setup on the VPS." => "Нет ссылки для этого адреса. Проверьте узел и выполните svyaz-server --print-setup на VPS.",
        "Enter a valid private key without a passphrase" => "Нужен корректный приватный ключ без парольной фразы",
        "Sign-in rejected. Check your username, password or SSH key." => "Вход отклонён. Проверьте пользователя, пароль или ключ SSH.",
        "Checking node" => "Проверка узла",
        "Downloading server" => "Загрузка сервера",
        "Configuring HTTPS" => "Настройка HTTPS",
        "Configuring service and ports" => "Настройка службы и портов",
        "Checking node readiness" => "Проверка готовности узла",
        "Svyaz is already running" => "Связь уже запущена",
        "Invalid link" => "Некорректная ссылка",
        "Only HTTP(S) links are allowed" => "Разрешены только HTTP(S)-ссылки",
        "Could not open link. Check that a browser is installed." => "Не удалось открыть ссылку. Проверьте, установлен ли браузер.",
        "Could not open or share the file." => "Не удалось открыть файл или поделиться им.",
        "UnifiedPush registration failed" => "Ошибка регистрации UnifiedPush",
        "Could not update subscription on node" => "Не удалось обновить подписку на узле",
        "Unknown UnifiedPush command" => "Неизвестная команда UnifiedPush",
        _ => english,
    }
}

// Format only the selected variant. Explicit arguments keep macro hygiene.
macro_rules! localized {
    ("{text} from {title}", $text:expr,$title:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("{text} от {title}" $(, $arg)*, text=$text,title=$title)} else {format!("{text} from {title}" $(, $arg)*, text=$text,title=$title)} }};
    ("{text} in “{title}”", $text:expr,$title:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("{text} в «{title}»" $(, $arg)*, text=$text,title=$title)} else {format!("{text} in “{title}”" $(, $arg)*, text=$text,title=$title)} }};
    ("({unread}) Svyaz — profile {profile}", $unread:expr,$profile:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("({unread}) Связь — профиль {profile}" $(, $arg)*, unread=$unread,profile=$profile)} else {format!("({unread}) Svyaz — profile {profile}" $(, $arg)*, unread=$unread,profile=$profile)} }};
    ("Svyaz — profile {profile}", $profile:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("Связь — профиль {profile}" $(, $arg)*, profile=$profile)} else {format!("Svyaz — profile {profile}" $(, $arg)*, profile=$profile)} }};
    ("Minisign signature error: {e}", $e:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("Ошибка подписи Minisign: {e}" $(, $arg)*, e=$e)} else {format!("Minisign signature error: {e}" $(, $arg)*, e=$e)} }};
    ("Network error: {}" $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("Ошибка сети: {}" $(, $arg)*)} else {format!("Network error: {}" $(, $arg)*)} }};
    ("Download failed: {e}", $e:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("Ошибка загрузки: {e}" $(, $arg)*, e=$e)} else {format!("Download failed: {e}" $(, $arg)*, e=$e)} }};
    ("Installation failed: {e}", $e:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("Ошибка установки: {e}" $(, $arg)*, e=$e)} else {format!("Installation failed: {e}" $(, $arg)*, e=$e)} }};
    ("downloads folder: {e}", $e:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("папка загрузок: {e}" $(, $arg)*, e=$e)} else {format!("downloads folder: {e}" $(, $arg)*, e=$e)} }};
    ("could not open file: {e}", $e:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("не удалось открыть файл: {e}" $(, $arg)*, e=$e)} else {format!("could not open file: {e}" $(, $arg)*, e=$e)} }};
    ("could not open folder: {e}", $e:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("не удалось открыть папку: {e}" $(, $arg)*, e=$e)} else {format!("could not open folder: {e}" $(, $arg)*, e=$e)} }};
    ("unknown role: {role}", $role:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("неизвестная роль: {role}" $(, $arg)*, role=$role)} else {format!("unknown role: {role}" $(, $arg)*, role=$role)} }};
    ("create folder: {e}", $e:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("создать папку: {e}" $(, $arg)*, e=$e)} else {format!("create folder: {e}" $(, $arg)*, e=$e)} }};
    ("write file: {e}", $e:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("запись файла: {e}" $(, $arg)*, e=$e)} else {format!("write file: {e}" $(, $arg)*, e=$e)} }};
    ("unknown call mode: {other}", $other:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("неизвестный режим звонка: {other}" $(, $arg)*, other=$other)} else {format!("unknown call mode: {other}" $(, $arg)*, other=$other)} }};
    ("unknown SDP type: {other}", $other:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("неизвестный тип SDP: {other}" $(, $arg)*, other=$other)} else {format!("unknown SDP type: {other}" $(, $arg)*, other=$other)} }};
    ("profile directory: {error}", $error:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("каталог профиля: {error}" $(, $arg)*, error=$error)} else {format!("profile directory: {error}" $(, $arg)*, error=$error)} }};
    ("node configuration: {error}", $error:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("конфигурация узла: {error}" $(, $arg)*, error=$error)} else {format!("node configuration: {error}" $(, $arg)*, error=$error)} }};
    ("data directory {}: {error}", $error:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("каталог данных {}: {error}" $(, $arg)*, error=$error)} else {format!("data directory {}: {error}" $(, $arg)*, error=$error)} }};
    ("node log {}: {error}", $error:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("журнал узла {}: {error}" $(, $arg)*, error=$error)} else {format!("node log {}: {error}" $(, $arg)*, error=$error)} }};
    ("node log: {error}", $error:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("журнал узла: {error}" $(, $arg)*, error=$error)} else {format!("node log: {error}" $(, $arg)*, error=$error)} }};
    ("could not start {binary}: {error}", $binary:expr,$error:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("не удалось запустить {binary}: {error}" $(, $arg)*, binary=$binary,error=$error)} else {format!("could not start {binary}: {error}" $(, $arg)*, binary=$binary,error=$error)} }};
    ("Node did not respond on port {}. {}" $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("Узел не ответил на порту {}. {}" $(, $arg)*)} else {format!("Node did not respond on port {}. {}" $(, $arg)*)} }};
    ("stop node: {error}", $error:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("остановка узла: {error}" $(, $arg)*, error=$error)} else {format!("stop node: {error}" $(, $arg)*, error=$error)} }};
    ("My server: {state}", $state:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("Мой сервер: {state}" $(, $arg)*, state=$state)} else {format!("My server: {state}" $(, $arg)*, state=$state)} }};
    ("network error: {err}", $err:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("сетевая ошибка: {err}" $(, $arg)*, err=$err)} else {format!("network error: {err}" $(, $arg)*, err=$err)} }};
    ("no common SSH algorithm ({kind:?})", $kind:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("нет общего SSH-алгоритма ({kind:?})" $(, $arg)*, kind=$kind)} else {format!("no common SSH algorithm ({kind:?})" $(, $arg)*, kind=$kind)} }};
    ("SSH error: {error}", $error:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("ошибка SSH: {error}" $(, $arg)*, error=$error)} else {format!("SSH error: {error}" $(, $arg)*, error=$error)} }};
    ("{NETWORK} Reason: {}.", $NETWORK:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("{NETWORK} Причина: {}." $(, $arg)*, NETWORK=$NETWORK)} else {format!("{NETWORK} Reason: {}." $(, $arg)*, NETWORK=$NETWORK)} }};
    (" Exit code: {code}.", $code:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!(" Код выхода: {code}." $(, $arg)*, code=$code)} else {format!(" Exit code: {code}." $(, $arg)*, code=$code)} }};
    (" Signal: {}." $(, $arg:expr)*) => {{ if $crate::language::russian() {format!(" Сигнал: {}." $(, $arg)*)} else {format!(" Signal: {}." $(, $arg)*)} }};
    (" Installer error:\n{stderr}", $stderr:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!(" Ошибка установщика:\n{stderr}" $(, $arg)*, stderr=$stderr)} else {format!(" Installer error:\n{stderr}" $(, $arg)*, stderr=$stderr)} }};
    ("Profile “{profile}” is already running but the window is not responding.\n\nEnd the unresponsive svyaz-node.exe process in Task Manager and restart Svyaz.", $profile:expr $(, $arg:expr)*) => {{ if $crate::language::russian() {format!("Профиль «{profile}» уже запущен, но окно не отвечает.\n\n\
         Закройте зависший процесс svyaz-node.exe в Диспетчере задач и запустите Связь снова." $(, $arg)*, profile=$profile)} else {format!("Profile “{profile}” is already running but the window is not responding.\n\nEnd the unresponsive svyaz-node.exe process in Task Manager and restart Svyaz." $(, $arg)*, profile=$profile)} }};
}
pub(crate) use localized;
