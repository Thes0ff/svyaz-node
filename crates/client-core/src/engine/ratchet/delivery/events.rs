use super::*;
use serde_json::Value;

#[derive(Serialize, Deserialize)]
struct Change {
    author: String,
    revision: u64,
    id: String,
    kind: String,
    data: Value,
}
impl State<'_> {
    pub(super) fn event_class(&self, chat: &str, event: &EventV1) -> Result<&'static str> {
        let channel: bool =
            self.tx
                .query_row("SELECT is_channel FROM chats WHERE id=?", [chat], |r| {
                    r.get(0)
                })?;
        match event.kind.as_str() {
            "read" | "reaction.set" | "reaction.remove" => Ok("feedback"),
            "comment" if channel => Ok("comment"),
            "text" | "post" | "media" | "edit" | "delete" => {
                Ok(if channel { "publish" } else { "chat" })
            }
            _ => anyhow::bail!("unsupported durable event"),
        }
    }
    pub(super) fn apply(
        &self,
        e: &RatchetEnvelope,
        sender: &DeviceAddress,
        event: &EventV1,
    ) -> Result<()> {
        let author = &sender.identity_id;
        let id = &e.event_id;
        let chat = &e.chat_id;
        match event.kind.as_str() {
            "read" => {
                let cursor = event.data.as_u64().context("missing read cursor")?;
                let key = serde_json::to_string(&(chat, author))?;
                let last = self.get::<u64>("read", &key)?.unwrap_or_default();
                self.put("read", &key, &cursor.max(last))?;
            }
            "reaction.set" | "reaction.remove" | "edit" | "delete" => {
                let target = event
                    .target
                    .as_ref()
                    .filter(|x| !x.is_empty() && x.len() <= 256)
                    .context("missing target")?;
                let change = Change {
                    author: author.clone(),
                    revision: event.revision.context("missing revision")?,
                    id: id.clone(),
                    kind: event.kind.clone(),
                    data: event.data.clone(),
                };
                if let Some((origin, owner)) = self.get::<(String, String)>("origin", target)? {
                    ensure!(origin == *chat, "wrong chat");
                    self.change(target, &owner, &change)?;
                } else {
                    let key = serde_json::to_string(&(chat, target))?;
                    let mut waiting: Vec<Change> = self.get("waiting", &key)?.unwrap_or_default();
                    ensure!(waiting.len() < 32, "pending change limit");
                    waiting.push(change);
                    self.put("waiting", &key, &waiting)?;
                }
            }
            _ => {
                self.put("origin", id, &(chat, author))?;
                self.put("content", id, &event.data)?;
                let key = serde_json::to_string(&(chat, id))?;
                if let Some(waiting) = self.get::<Vec<Change>>("waiting", &key)? {
                    for c in waiting {
                        self.change(id, author, &c)?;
                    }
                    self.remove("waiting", &key)?;
                }
            }
        }
        self.put("event", id, event)
    }
    fn change(&self, target: &str, owner: &str, c: &Change) -> Result<()> {
        let reaction = c.kind.starts_with("reaction.");
        if !reaction && c.author != owner {
            return Ok(());
        }
        if self.load("tombstone", target)?.is_some() {
            return Ok(());
        }
        let slot = if reaction {
            let emoji = c
                .data
                .as_str()
                .filter(|x| !x.is_empty() && x.len() <= 64)
                .context("invalid reaction")?;
            serde_json::to_string(&(target, &c.author, emoji))?
        } else {
            target.to_string()
        };
        let version = (c.revision, c.id.clone());
        if c.kind != "delete"
            && self
                .get::<(u64, String)>("revision", &slot)?
                .is_some_and(|v| v >= version)
        {
            return Ok(());
        }
        self.put("revision", &slot, &version)?;
        match c.kind.as_str() {
            "delete" => {
                self.remove("content", target)?;
                self.put("tombstone", target, &true)
            }
            "edit" => self.put("content", target, &c.data),
            _ => self.put("reaction", &slot, &(c.kind == "reaction.set")),
        }
    }
}
impl Vault {
    pub fn content(&self, db: &Db, id: &str) -> Result<Option<Value>> {
        self.write(db, |s| s.get("content", id))
    }
    pub fn reaction(&self, db: &Db, target: &str, author: &str, emoji: &str) -> Result<bool> {
        self.write(db, |s| {
            Ok(s.load("tombstone", target)?.is_none()
                && s.get(
                    "reaction",
                    &serde_json::to_string(&(target, author, emoji))?,
                )?
                .unwrap_or_default())
        })
    }
    pub fn read_cursor(&self, db: &Db, chat: &str, author: &str) -> Result<u64> {
        self.write(db, |s| {
            Ok(s.get("read", &serde_json::to_string(&(chat, author))?)?
                .unwrap_or_default())
        })
    }
}
