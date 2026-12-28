//! Operator preferences. The portable profile is an explicit allowlist, never a dump of node_settings.
use crate::{
    db::{Db, DbError, DbResult},
    ServerConfig,
};
use messeger_shared::{now_ms, MAX_MEDIA_BYTES};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policies {
    pub registration_mode: String,
    pub federation_policy: String,
    pub guest_calls_enabled: bool,
    #[serde(default = "news_default")]
    pub official_news_enabled: bool,
    #[serde(default = "news_default")]
    pub developer_feedback_enabled: bool,
    pub max_upload_mb: u32,
    pub max_users: Option<u32>,
    pub media_retention_days: Option<u32>,
}

fn news_default() -> bool {
    true
}

// Validate before deserializing unsigned fields so negative, fractional and
// overflowing JSON numbers get the same field-specific response.
pub(crate) fn validate_limits(
    data: &serde_json::Value,
    fields: &[(&str, u64, &str)],
) -> Result<(), String> {
    for &(key, max, message) in fields {
        if let Some(value) = data.get(key) {
            if value.is_null() && key != "max_upload_mb" {
                continue;
            }
            if !value.as_u64().is_some_and(|n| (1..=max).contains(&n)) {
                return Err(message.to_owned());
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_patch(data: &serde_json::Value) -> Result<(), String> {
    use messeger_shared::MAX_UPLOAD_MIB;
    validate_limits(
        data,
        &[
            (
                "max_upload_mb",
                u64::from(MAX_UPLOAD_MIB),
                &format!("Макс. загрузка: целое число от 1 до {MAX_UPLOAD_MIB} МиБ"),
            ),
            (
                "media_retention_days",
                3650,
                "Срок хранения медиа: от 1 до 3650 целых дней или пустое поле",
            ),
            (
                "max_users",
                u64::from(u32::MAX),
                "Максимум пользователей: целое число от 1 до 4294967295 или пустое поле",
            ),
        ],
    )?;
    if data
        .get("registration_mode")
        .is_some_and(|v| !matches!(v.as_str(), Some("open" | "invite_only" | "closed")))
    {
        return Err("Регистрация: выберите open, invite_only или closed".into());
    }
    if data.get("federation_policy").is_some_and(|v| {
        !matches!(
            v.as_str(),
            Some("disabled" | "open" | "allowlist" | "blocklist")
        )
    }) {
        return Err("Федерация: выберите disabled, open, allowlist или blocklist".into());
    }
    Ok(())
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Branding {
    pub display_name: String,
    pub description: String,
    pub rules_markdown: String,
    pub accent_color: String,
    pub logo_url: String,
    pub support_url: String,
    pub support_label: String,
}

impl Branding {
    pub(crate) fn valid(&self) -> bool {
        self.display_name.chars().count() <= 120
            && self.support_label.chars().count() <= 120
            && self.description.len() <= 4096
            && self.rules_markdown.len() <= 32768
            && matches!(self.logo_url.as_str(), "" | "/api/node/logo")
            && (self.accent_color.is_empty()
                || self
                    .accent_color
                    .strip_prefix('#')
                    .is_some_and(|s| s.len() == 6 && s.bytes().all(|c| c.is_ascii_hexdigit())))
            && (self.support_url.is_empty()
                || (self.support_url.len() <= 2048
                    && self.support_url.starts_with("https://")
                    && !self.support_url.chars().any(char::is_whitespace)
                    && reqwest::Url::parse(&self.support_url).is_ok_and(|url| {
                        url.has_host() && url.username().is_empty() && url.password().is_none()
                    })))
    }
}

/// Stage 6: operator legal documents. The struct is stored as JSON in
/// `node_settings` under [`LEGAL_KEY`]; a node without a stored row serves the
/// built-in RU templates below, which keep the software author and the node
/// operator visibly separate.
pub const LEGAL_KEY: &str = "legal";

/// Default Terms of Use template. It is a starting point: the operator must
/// review it for their jurisdiction before publishing it to users.
pub const DEFAULT_TERMS_MARKDOWN: &str = "# Условия использования узла\n\n\
**Черновик. До публичного запуска юрист должен проверить текст для юрисдикции оператора узла.**\n\n\
Оператор: [наименование, адрес, реквизиты]. Узел: [домен]. Дата: [дата]. \
Право и порядок рассмотрения споров: [юрисдикция, процедура].\n\n\
Этот документ описывает правила работы с узлом «Связь». Узел — самостоятельный \
сервер, который поднимает и обслуживает его оператор.\n\n\
## 1. Кто отвечает за узел\n\n\
Узел администрирует его оператор: он определяет правила, принимает новых \
участников, хранит сервер и отвечает за законность своей деятельности. \
Разработка ПО «Связь» сама по себе не даёт прав управления этим узлом.\n\n\
## 2. Что видит узел\n\n\
Переписка по умолчанию защищена сквозным шифрованием: тексты, имена файлов и \
их содержимое создаются и расшифровываются на устройствах участников. Узел \
видит служебные метаданные, необходимые для доставки: идентификаторы \
участников и чатов, время, размер и маршрут сообщений, состояние доставки. \
Подробнее — в Политике конфиденциальности.\n\n\
## 3. Допустимое использование\n\n\
Запрещены: незаконный контент, угрозы и преследование, распространение \
вредоносного кода, массовые рассылки и попытки нарушить работу узла или \
других участников. Оператор вправе ограничить доступ, заблокировать учётную \
запись или удалить узел при нарушении этих правил.\n\n\
## 4. Данные и резервные копии\n\n\
Узел хранит данные в объёме, необходимом для работы сервиса, и удаляет их по \
своей политике хранения. Делайте собственные резервные копии важных данных: \
оператор не обязан восстанавливать утраченную переписку.\n\n\
## 5. Доступность и изменения\n\n\
Сервис предоставляется «как есть». Оператор может менять правила, ограничения \
и состав функций, а также приостановить работу узла для обслуживания. \
Актуальная версия этого документа всегда доступна по адресу узла.\n\n\
## 6. Обратная связь\n\n\
По вопросам работы узла обращайтесь к его оператору по контакту, указанному \
в этом документе или в описании узла.\n";

/// Default Privacy Policy template.
pub const DEFAULT_PRIVACY_MARKDOWN: &str = "# Политика конфиденциальности узла\n\n\
**Черновик. До публичного запуска юрист должен проверить текст для юрисдикции оператора узла.**\n\n\
Узел «Связь»: [домен]. Оператор: [наименование, адрес, контакты]. Дата: [дата].\n\n\
## 1. Сквозное шифрование\n\n\
В переписке с E2EE тексты, содержимое файлов, имена файлов и метаданные вложений \
шифруются на устройствах участников. Сервер не хранит их в открытом виде и \
не может прочитать. В гостевых и обычных SFU-звонках без покадрового E2EE сервер имеет доступ к аудио и видео.\n\n\
## 2. Какие данные видит узел\n\n\
- учётные данные: никнейм, хеш пароля, идентификаторы устройств и сессий;\n\
- служебные метаданные: участники и чаты, время отправки и доставки, \
  размер зашифрованных файлов, состояние прочтения;\n\
- технические журналы: адрес подключения, время запросов, коды ошибок;\n\
- зашифрованные файлы — временно или в пределах политики хранения узла.\n\n\
## 3. Зачем это нужно\n\n\
Только для работы сервиса: аутентификация, доставка сообщений и файлов, \
борьба со спамом, диагностика сбоев и выполнение требований оператора узла. \
Основания по каждой цели: [заполнить]. Получатели и страны обработки: \
[хостинг, федерация, мост, push, обновления, трансграничная передача].\n\n\
## 4. Срок хранения\n\n\
Оператор задаёт политику хранения: узел может удалять зашифрованные файлы по \
сроку или при заполнении диска. [Указать TTL, квоты, сроки хранения профиля, \
согласий, сообщений, логов и копий, процедуру уничтожения и исключения.]\n\n\
## 5. Ваши действия\n\n\
Вы можете изменить профиль, выйти со всех устройств, удалить переписку у себя \
и запросить у оператора удаление учётной записи. Помните, что собеседник \
хранит свою копию переписки на своём устройстве.\n\n\
## 6. Контакт\n\n\
Запросы на доступ, исправление, удаление и отзыв согласия: [адрес, способ \
проверки личности, сроки ответа, порядок обжалования].\n";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Legal {
    #[serde(default)]
    pub terms_markdown: String,
    #[serde(default)]
    pub privacy_markdown: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub processing_markdown: String,
    #[serde(default)]
    pub contact: String,
    /// Monotonic document version, bumped by the server when the body changes.
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub require_acceptance: bool,
}

impl Default for Legal {
    fn default() -> Self {
        Self {
            terms_markdown: DEFAULT_TERMS_MARKDOWN.to_string(),
            privacy_markdown: DEFAULT_PRIVACY_MARKDOWN.to_string(),
            processing_markdown: String::new(),
            contact: String::new(),
            version: 1,
            require_acceptance: false,
        }
    }
}

impl Legal {
    pub fn required_checks(&self) -> messeger_shared::LegalChecks {
        messeger_shared::LegalChecks {
            terms: self.has_terms(),
            privacy: self.has_privacy(),
            processing: !self.processing_markdown.trim().is_empty(),
        }
    }

    pub fn has_terms(&self) -> bool {
        !self.terms_markdown.trim().is_empty()
    }

    pub fn has_privacy(&self) -> bool {
        !self.privacy_markdown.trim().is_empty()
    }

    fn has_documents(&self) -> bool {
        self.has_terms() || self.has_privacy()
    }

    pub(crate) fn valid(&self) -> bool {
        self.terms_markdown.len() <= 32_768
            && self.privacy_markdown.len() <= 32_768
            && self.processing_markdown.len() <= 32_768
            && (self.processing_markdown.trim().is_empty() || self.has_privacy())
            && self.contact.chars().count() <= 256
            && !self.contact.chars().any(char::is_control)
            // Requiring acceptance of nothing would lock every new account out.
            && (!self.require_acceptance || self.has_documents())
    }

    /// Stored values are normalised on read: a node without documents cannot
    /// demand acceptance, and a zero version becomes the first published one.
    fn normalize(mut self) -> Self {
        self.contact = self.contact.trim().to_string();
        if !self.has_documents() {
            self.require_acceptance = false;
        } else if self.version == 0 {
            self.version = 1;
        }
        self
    }

    pub(crate) fn public_view(mut self) -> Self {
        if !self.has_documents() {
            self.version = 0;
        }
        self
    }

    pub fn summary(&self) -> messeger_shared::LegalSummary {
        messeger_shared::LegalSummary {
            version: self.version,
            require_acceptance: self.require_acceptance,
            has_terms: self.has_terms(),
            has_privacy: self.has_privacy(),
            has_processing: self.required_checks().processing,
            contact: self.contact.clone(),
        }
    }

    pub fn documents(&self) -> messeger_shared::LegalDocuments {
        messeger_shared::LegalDocuments {
            version: self.version,
            require_acceptance: self.require_acceptance,
            contact: self.contact.clone(),
            terms_markdown: self.terms_markdown.clone(),
            privacy_markdown: self.privacy_markdown.clone(),
            processing_markdown: self.processing_markdown.clone(),
        }
    }

    /// True when the published document bodies differ. Only a change here
    /// forces every account to accept the new version again.
    pub fn body_changed(&self, other: &Legal) -> bool {
        self.terms_markdown != other.terms_markdown
            || self.privacy_markdown != other.privacy_markdown
            || self.processing_markdown != other.processing_markdown
    }
}

pub(crate) fn current_legal(conn: &Connection) -> DbResult<Legal> {
    let stored: Option<Legal> = read(conn, LEGAL_KEY)?;
    // Keep the stored revision for edits and pack imports, even after removal.
    Ok(stored.unwrap_or_default().normalize())
}

/// Read the legal documents; an unreadable row falls back to the templates
/// instead of failing a public endpoint that must never be unavailable.
pub fn legal(db: &Db) -> DbResult<Legal> {
    Ok(current_legal(&db.conn())?.public_view())
}

pub(crate) fn save_legal(conn: &Connection, legal: &Legal) -> DbResult<()> {
    save(conn, LEGAL_KEY, legal)
}

#[test]
fn wave2c_legal_republish() {
    let db = Db::open_in_memory().unwrap();
    let old = Legal::default();
    let mut empty = Legal::default();
    empty.terms_markdown.clear();
    empty.privacy_markdown.clear();
    empty.version = next_legal_version(&old, &empty, old.version);
    save_legal(&db.conn(), &empty).unwrap();
    assert_eq!(legal(&db).unwrap().version, 0);
    let current = current_legal(&db.conn()).unwrap();
    let mut new = old.clone();
    new.terms_markdown.push_str(" updated");
    assert!(next_legal_version(&current, &new, 0) > old.version);
}

/// The version an update should publish. A body change always moves the
/// version forward; an unchanged body keeps it, so toggling the acceptance
/// switch alone does not force everybody to re-read the documents.
pub(crate) fn next_legal_version(current: &Legal, incoming: &Legal, requested: u32) -> u32 {
    let base = current.version.max(requested).max(1);
    if current.body_changed(incoming) {
        base.max(current.version.saturating_add(1))
    } else {
        base
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rule {
    pub target: String,
    pub rule_type: String,
    #[serde(default)]
    pub note: String,
    #[serde(default = "now_ms")]
    pub created_at: i64,
}

impl Rule {
    pub fn normalize(&mut self) -> bool {
        self.target = self
            .target
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        matches!(self.rule_type.as_str(), "allow" | "block")
            && self.note.len() <= 1024
            && self.target.len() <= 253
            && self.target.split('.').all(|part| {
                (1..=63).contains(&part.len())
                    && !part.starts_with('-')
                    && !part.ends_with('-')
                    && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    }
    pub fn save(&self, conn: &Connection) -> DbResult<()> {
        conn.execute("INSERT OR REPLACE INTO federation_rules(target,rule_type,note,created_at) VALUES(?1,?2,?3,?4)",params![self.target,self.rule_type,self.note,self.created_at])?;
        Ok(())
    }
}

pub(crate) fn rules(conn: &Connection) -> DbResult<Vec<Rule>> {
    let mut stmt = conn
        .prepare("SELECT target,rule_type,note,created_at FROM federation_rules ORDER BY target")?;
    let rows = stmt.query_map([], |r| {
        Ok(Rule {
            target: r.get(0)?,
            rule_type: r.get(1)?,
            note: r.get(2)?,
            created_at: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub(crate) fn read<T: DeserializeOwned>(conn: &Connection, key: &str) -> DbResult<Option<T>> {
    let value: Option<String> = conn
        .query_row("SELECT value FROM node_settings WHERE key=?1", [key], |r| {
            r.get(0)
        })
        .optional()?;
    value
        .map(|s| serde_json::from_str(&s).map_err(|_| DbError::Invalid(format!("invalid {key}"))))
        .transpose()
}
pub(crate) fn save(conn: &Connection, key: &str, value: &impl Serialize) -> DbResult<()> {
    let json = serde_json::to_string(value).map_err(|_| DbError::Invalid(key.into()))?;
    conn.execute(
        "INSERT OR REPLACE INTO node_settings(key,value,updated_at) VALUES(?1,?2,?3)",
        params![key, json, now_ms()],
    )?;
    Ok(())
}
pub(crate) fn current(conn: &Connection, config: &ServerConfig) -> DbResult<Policies> {
    Ok(read(conn, "policies")?.unwrap_or_else(|| Policies {
        registration_mode: config.registration_mode().into(),
        federation_policy: if config.federation_mode.enabled() {
            config.federation_mode.as_str()
        } else {
            "disabled"
        }
        .into(),
        guest_calls_enabled: true,
        official_news_enabled: true,
        developer_feedback_enabled: true,
        max_upload_mb: (MAX_MEDIA_BYTES >> 20) as u32,
        max_users: None,
        media_retention_days: None,
    }))
}
pub fn load(db: &Db, config: &ServerConfig) -> DbResult<Policies> {
    current(&db.conn(), config)
}
pub fn branding(db: &Db) -> DbResult<Branding> {
    Ok(read(&db.conn(), "branding")?.unwrap_or_default())
}
pub(crate) fn retention_days(db: &Db) -> DbResult<Option<u32>> {
    Ok(read::<Policies>(&db.conn(), "policies")?.and_then(|p| p.media_retention_days))
}
pub(crate) fn record(conn: &Connection, actor: &str, action: &str, target: &str) -> DbResult<()> {
    conn.execute(
        "INSERT INTO admin_audit_log(actor_user_id,action,target,created_at) VALUES(?1,?2,?3,?4)",
        params![actor, action, target, now_ms()],
    )?;
    Ok(())
}
pub fn audit(db: &Db, actor: &str, action: &str, target: &str) -> DbResult<()> {
    record(&db.conn(), actor, action, target)
}
