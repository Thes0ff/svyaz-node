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
    pub max_upload_mb: u32,
    pub max_users: Option<u32>,
    pub media_retention_days: Option<u32>,
}

impl Policies {
    pub(crate) fn valid(&self) -> bool {
        matches!(
            self.registration_mode.as_str(),
            "open" | "invite_only" | "closed"
        ) && matches!(
            self.federation_policy.as_str(),
            "disabled" | "open" | "allowlist" | "blocklist"
        ) && (1..=MAX_MEDIA_BYTES >> 20).contains(&u64::from(self.max_upload_mb))
            && self.max_users != Some(0)
            && self
                .media_retention_days
                .map_or(true, |days| (1..=3650).contains(&days))
    }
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
