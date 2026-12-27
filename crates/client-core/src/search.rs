//! On-device full-text index for decrypted message bodies and file names.
//!
//! Search is a purely local concern: plaintext never leaves the device, so the
//! index lives in `<profile>/search_index` next to `client.db` and is rebuilt
//! from SQLite whenever it is missing, empty, corrupt or written by an older
//! schema version.
//!
//! * The `body` and `filename` fields are analysed with a Russian Snowball
//!   stemmer, so `машина` / `машиной` / `машину` collapse to one term.
//! * A second, *unstemmed* copy (`body_prefix`) plus the `filename` field power
//!   prefix matching for incremental typing (`догов` → `договор аренды`). The
//!   index holds whole word forms, so a plain `PrefixQuery` would miss
//!   inflections; a `RegexQuery("<term>.*")` anchored at the term start covers
//!   them instead.
//! * The index is fed from [`crate::db::ClientDb`] mutation points, never from
//!   the UI, and the SQLite `LIKE` scan remains a transparent fallback while a
//!   rebuild is running.
//!
//! Batch rebuilds run on a background thread that shares the same
//! `SearchIndex` behind a mutex: the writer can only be open once per index,
//! so the thread commits in chunks of [`REBUILD_BATCH`] documents and releases
//! the lock between chunks instead of blocking the UI.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OpenFlags};
use tantivy::collector::TopDocs;
use tantivy::directory::error::OpenReadError;
use tantivy::query::{BooleanQuery, Occur, Query, RegexQuery, TermQuery};
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TantivyDocument, TextFieldIndexing, TextOptions, Value as _,
    FAST, STORED, STRING,
};
use tantivy::tokenizer::{
    Language, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer, TextAnalyzer, TokenStream,
};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyError, Term};
use tracing::warn;

/// Version 2 rebuilds Tantivy 0.22 segments with 0.27 and its new stemmer.
pub const SEARCH_SCHEMA_VERSION: &str = "2";

const VERSION_FILE: &str = "svyaz-search.version";
const BODY_ANALYZER: &str = "svyaz_body_ru";
const PREFIX_ANALYZER: &str = "svyaz_prefix";
/// Same cap as `RemoveLongFilter`: tokens longer than this are not indexed.
const MAX_TOKEN_LEN: usize = 40;
/// Documents per commit while rebuilding from SQLite.
const REBUILD_BATCH: usize = 500;
/// Writers flush on their own after this many pending documents…
const COMMIT_BATCH: usize = 64;
/// …or after this long (single live messages commit right away).
const COMMIT_INTERVAL: Duration = Duration::from_millis(300);
/// Tantivy heap budget for the writer; kept small for low-end Android devices.
const WRITER_HEAP_BYTES: usize = 20_000_000;
/// Hard cap on candidate documents fetched before the relevance/freshness sort.
const MAX_FETCH: usize = 1_000;

const COUNT_INDEXABLE_SQL: &str = "SELECT COUNT(*) FROM messages
     WHERE deleted = 0
       AND (COALESCE(body, '') <> '' OR COALESCE(media_name, '') <> '')";

/// `(id, chat_id, created_at, body, media_name)` row used by the rebuild.
type IndexableRow = (String, String, i64, Option<String>, Option<String>);

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("{prefix}: {0}", prefix = crate::i18n::text("Индекс поиска", "Search index"))]
    Tantivy(#[from] tantivy::TantivyError),
    #[error("{prefix}: {0}", prefix = crate::i18n::text("Файловая система", "Filesystem"))]
    Io(#[from] std::io::Error),
    #[error("{prefix}: {0}", prefix = crate::i18n::text("SQLite", "SQLite"))]
    Sqlite(#[from] rusqlite::Error),
    #[error(
        "{}",
        crate::i18n::text("Индекс поиска не открыт", "Search index is not open")
    )]
    Unavailable,
    #[error(
        "{}",
        crate::i18n::text(
            "Не удалось согласовать перестроенный индекс поиска",
            "Search index rebuild did not converge"
        )
    )]
    RebuildMismatch,
}

pub type SearchResult<T> = Result<T, SearchError>;

/// One message to put into (or remove from) the index.
#[derive(Debug, Clone, Copy)]
pub struct SearchInput<'a> {
    pub message_id: &'a str,
    pub chat_id: &'a str,
    pub created_at: i64,
    pub body: Option<&'a str>,
    pub filename: Option<&'a str>,
}

/// A raw index hit; metadata (`chat_title`, `sender_id`, …) is resolved from
/// SQLite by the caller so the index stays small and always reflects edits.
#[derive(Debug, Clone)]
pub struct SearchDoc {
    pub message_id: String,
    pub chat_id: String,
    pub created_at: i64,
    pub body: String,
}

#[derive(Debug, Clone, Copy)]
struct SearchSchema {
    msg_id: Field,
    chat_id: Field,
    created_at: Field,
    body: Field,
    body_prefix: Field,
    filename: Field,
}

fn build_schema() -> (Schema, SearchSchema) {
    let mut builder = Schema::builder();

    let body_options = TextOptions::default().set_stored().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(BODY_ANALYZER)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let prefix_options = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(PREFIX_ANALYZER)
            .set_index_option(IndexRecordOption::WithFreqs),
    );

    let fields = SearchSchema {
        msg_id: builder.add_text_field("msg_id", STRING | STORED),
        chat_id: builder.add_text_field("chat_id", STRING | FAST | STORED),
        created_at: builder.add_i64_field("created_at", FAST | STORED),
        body: builder.add_text_field("body", body_options),
        body_prefix: builder.add_text_field("body_prefix", prefix_options.clone()),
        filename: builder.add_text_field("filename", prefix_options),
    };
    (builder.build(), fields)
}

fn body_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(MAX_TOKEN_LEN))
        .filter(LowerCaser)
        .filter(Stemmer::new(Language::Russian))
        .build()
}

fn prefix_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(MAX_TOKEN_LEN))
        .filter(LowerCaser)
        .build()
}

/// Split a user query the same way `SimpleTokenizer` does (non-alphanumeric
/// characters separate tokens) so the prefix terms match indexed tokens.
fn raw_query_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    for ch in query.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            terms.push(std::mem::take(&mut current));
        }
        if terms.len() >= 16 {
            break;
        }
    }
    if !current.is_empty() && terms.len() < 16 {
        terms.push(current);
    }
    terms
}

/// Lower-cased query terms plus their Russian stems, OR-ed together by the
/// SQLite fallback.
///
/// The fallback runs while the tantivy index is being rebuilt (first start,
/// after logout, after a transient write failure). A plain substring scan finds
/// `машина` inside `машину` but not `машиной`, so each term is also reduced to
/// its stem (`машин`); this keeps inflection matching working even without the
/// index.
pub fn fallback_terms(query: &str) -> Vec<String> {
    let mut analyzer = body_analyzer();
    let mut terms = Vec::new();
    for raw in raw_query_terms(query) {
        let lower = raw.to_lowercase();
        let stem = {
            let mut stream = analyzer.token_stream(&lower);
            if stream.advance() {
                let stem = stream.token().text.clone();
                if !stem.is_empty() && stem != lower {
                    Some(stem)
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(stem) = stem {
            terms.push(stem);
        }
        terms.push(lower);
    }
    terms.sort();
    terms.dedup();
    terms
}

struct SearchIndex {
    index: Index,
    reader: IndexReader,
    /// Created on the first write. An `IndexWriter` reserves its whole heap
    /// budget (20 MiB) up front, so opening it just to answer read-only queries
    /// or to serve as the SQLite fallback wasted memory on every cold start.
    writer: Option<IndexWriter>,
    schema: SearchSchema,
    body_analyzer: TextAnalyzer,
    pending: usize,
    last_commit: Instant,
}

fn needs_recreation(error: &TantivyError) -> bool {
    match error {
        TantivyError::DataCorruption(_)
        | TantivyError::SchemaError(_)
        | TantivyError::IncompatibleIndex(_)
        | TantivyError::OpenReadError(
            OpenReadError::FileDoesNotExist(_) | OpenReadError::IncompatibleIndex(_),
        ) => true,
        TantivyError::IoError(io_error)
        | TantivyError::OpenReadError(OpenReadError::IoError { io_error, .. }) => {
            matches!(
                io_error.kind(),
                ErrorKind::InvalidData | ErrorKind::UnexpectedEof
            )
        }
        _ => false,
    }
}

impl SearchIndex {
    fn open_or_create(dir: &Path) -> SearchResult<Self> {
        let marker = dir.join(VERSION_FILE);
        let (schema, fields) = build_schema();
        match std::fs::read(&marker) {
            Ok(version) if version.trim_ascii() == SEARCH_SCHEMA_VERSION.as_bytes() => {
                // Segment files are only opened by the reader. Drop all handles
                // before replacing a broken index, especially on Windows.
                let opened = Index::open_in_dir(dir).and_then(|index| {
                    if index.schema() != schema {
                        return Err(TantivyError::SchemaError("search schema changed".into()));
                    }
                    Self::from_index(index, fields)
                });
                match opened {
                    Ok(search) => return Ok(search),
                    Err(error) if needs_recreation(&error) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }

        wipe_dir(dir)?;
        let search = Self::from_index(Index::create_in_dir(dir, schema)?, fields)?;
        std::fs::write(marker, SEARCH_SCHEMA_VERSION)?;
        Ok(search)
    }

    fn from_index(index: Index, fields: SearchSchema) -> tantivy::Result<Self> {
        index.tokenizers().register(BODY_ANALYZER, body_analyzer());
        index
            .tokenizers()
            .register(PREFIX_ANALYZER, prefix_analyzer());

        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;

        Ok(Self {
            index,
            reader,
            writer: None,
            schema: fields,
            body_analyzer: body_analyzer(),
            pending: 0,
            last_commit: Instant::now(),
        })
    }

    /// Lazily create the single-writer. One writer thread: rebuilds are
    /// explicitly batched and low-end Android devices must not spawn a pool of
    /// indexing threads.
    fn writer(&mut self) -> SearchResult<&mut IndexWriter> {
        if self.writer.is_none() {
            self.writer = Some(self.index.writer_with_num_threads(1, WRITER_HEAP_BYTES)?);
        }
        Ok(self.writer.as_mut().expect("writer just created"))
    }

    #[cfg(test)]
    fn has_writer(&self) -> bool {
        self.writer.is_some()
    }

    fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    fn upsert(&mut self, input: &SearchInput<'_>) -> SearchResult<()> {
        self.upsert_deferred(input)?;
        self.maybe_commit()
    }

    /// Add/update a document without committing. Used by the batched rebuild.
    fn upsert_deferred(&mut self, input: &SearchInput<'_>) -> SearchResult<()> {
        let body = input.body.unwrap_or("");
        let filename = input.filename.unwrap_or("");

        // A message with neither a caption nor a file name is not searchable.
        // Removing it keeps `num_docs()` equal to the SQLite count.
        if body.trim().is_empty() && filename.trim().is_empty() {
            return self.delete_deferred(input.message_id);
        }

        // Copy the field handles first: `writer()` borrows all of `self`, so
        // reading `self.schema` afterwards would conflict with the writer.
        let fields = self.schema;
        let writer = self.writer()?;
        writer.delete_term(Term::from_field_text(fields.msg_id, input.message_id));

        let mut doc = TantivyDocument::new();
        doc.add_text(fields.msg_id, input.message_id);
        doc.add_text(fields.chat_id, input.chat_id);
        doc.add_i64(fields.created_at, input.created_at);
        doc.add_text(fields.body, body);
        doc.add_text(fields.body_prefix, body);
        doc.add_text(fields.filename, filename);
        writer.add_document(doc)?;
        self.pending += 1;
        Ok(())
    }

    fn delete_deferred(&mut self, message_id: &str) -> SearchResult<()> {
        let msg_id = self.schema.msg_id;
        let writer = self.writer()?;
        writer.delete_term(Term::from_field_text(msg_id, message_id));
        self.pending += 1;
        Ok(())
    }

    fn delete(&mut self, message_id: &str) -> SearchResult<()> {
        self.delete_deferred(message_id)?;
        self.maybe_commit()
    }

    fn delete_chat(&mut self, chat_id: &str) -> SearchResult<()> {
        let chat_field = self.schema.chat_id;
        let writer = self.writer()?;
        writer.delete_term(Term::from_field_text(chat_field, chat_id));
        self.pending += 1;
        self.commit()
    }

    fn clear(&mut self) -> SearchResult<()> {
        self.writer()?.delete_all_documents()?;
        self.pending += 1;
        self.commit()
    }

    fn maybe_commit(&mut self) -> SearchResult<()> {
        if self.pending >= COMMIT_BATCH || self.last_commit.elapsed() >= COMMIT_INTERVAL {
            self.commit()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> SearchResult<()> {
        if self.pending > 0 {
            self.commit()?;
        }
        Ok(())
    }

    fn commit(&mut self) -> SearchResult<()> {
        if self.pending == 0 {
            return Ok(());
        }
        let writer = self.writer.as_mut().ok_or(SearchError::Unavailable)?;
        writer.commit()?;
        self.reader.reload()?;
        self.pending = 0;
        self.last_commit = Instant::now();
        Ok(())
    }

    /// Russian stemming of one raw query token, as the index analysed it.
    fn stemmed_terms(&self, raw: &str) -> Vec<String> {
        let mut analyzer = self.body_analyzer.clone();
        let mut stream = analyzer.token_stream(raw);
        let mut terms = Vec::new();
        while stream.advance() {
            let token = stream.token();
            if !token.text.is_empty() {
                terms.push(token.text.clone());
            }
        }
        terms
    }

    fn search(
        &mut self,
        chat_id: Option<&str>,
        query: &str,
        limit: usize,
    ) -> SearchResult<Vec<SearchDoc>> {
        self.flush()?;

        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for raw in raw_query_terms(query) {
            for stem in self.stemmed_terms(&raw) {
                clauses.push((
                    Occur::Should,
                    Box::new(TermQuery::new(
                        Term::from_field_text(self.schema.body, &stem),
                        IndexRecordOption::WithFreqs,
                    )),
                ));
            }
            let lower = raw.to_lowercase();
            // A single character is too broad for a prefix expansion.
            if lower.chars().count() >= 2 {
                let pattern = format!("{lower}.*");
                clauses.push((
                    Occur::Should,
                    Box::new(RegexQuery::from_pattern(&pattern, self.schema.body_prefix)?),
                ));
                clauses.push((
                    Occur::Should,
                    Box::new(RegexQuery::from_pattern(&pattern, self.schema.filename)?),
                ));
            }
        }

        let Some((_, first)) = clauses.pop() else {
            return Ok(Vec::new());
        };
        let mut inner: Box<dyn Query> = if clauses.is_empty() {
            first
        } else {
            clauses.push((Occur::Should, first));
            Box::new(BooleanQuery::new(clauses))
        };

        if let Some(chat_id) = chat_id {
            inner = Box::new(BooleanQuery::new(vec![
                (
                    Occur::Must,
                    Box::new(TermQuery::new(
                        Term::from_field_text(self.schema.chat_id, chat_id),
                        IndexRecordOption::Basic,
                    )) as Box<dyn Query>,
                ),
                (Occur::Must, inner),
            ]));
        }

        let fetch = limit.saturating_mul(6).max(limit).clamp(1, MAX_FETCH);
        let searcher = self.reader.searcher();
        let top_docs =
            searcher.search(inner.as_ref(), &TopDocs::with_limit(fetch).order_by_score())?;

        let mut hits = Vec::with_capacity(top_docs.len());
        for (score, address) in top_docs {
            let doc: TantivyDocument = searcher.doc(address)?;
            let Some(message_id) = doc
                .get_first(self.schema.msg_id)
                .and_then(|value| value.as_str())
            else {
                continue;
            };
            let Some(chat) = doc
                .get_first(self.schema.chat_id)
                .and_then(|value| value.as_str())
            else {
                continue;
            };
            let created_at = doc
                .get_first(self.schema.created_at)
                .and_then(|value| value.as_i64())
                .unwrap_or(0);
            let body = doc
                .get_first(self.schema.body)
                .and_then(|value| value.as_str())
                .unwrap_or("")
                .to_string();
            hits.push((
                score,
                SearchDoc {
                    message_id: message_id.to_string(),
                    chat_id: chat.to_string(),
                    created_at,
                    body,
                },
            ));
        }

        // Relevance first, newest first on equal scores. The tie-breaker is a
        // stable message id so the order never flickers between keystrokes.
        hits.sort_by(|left, right| {
            right
                .0
                .partial_cmp(&left.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| right.1.created_at.cmp(&left.1.created_at))
                .then_with(|| right.1.message_id.cmp(&left.1.message_id))
        });
        hits.truncate(limit);

        let mut seen = std::collections::HashSet::with_capacity(hits.len());
        Ok(hits
            .into_iter()
            .map(|(_, doc)| doc)
            .filter(|doc| seen.insert(doc.message_id.clone()))
            .collect())
    }
}

impl Drop for SearchIndex {
    fn drop(&mut self) {
        // Persist the last live messages instead of forcing a full rebuild on
        // the next start just because the process exited within the debounce.
        if self.pending > 0 {
            if let Some(writer) = self.writer.as_mut() {
                let _ = writer.commit();
            }
        }
    }
}

fn wipe_dir(dir: &Path) -> SearchResult<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    std::fs::create_dir_all(dir)?;
    Ok(())
}

fn lock_inner(inner: &Mutex<Option<SearchIndex>>) -> MutexGuard<'_, Option<SearchIndex>> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Shared handle used by [`crate::db::ClientDb`].
///
/// `ready == false` while a background (re)build runs and `failed == true`
/// after an index I/O error (a killed tantivy writer cannot be revived).
/// Either state makes `search_messages` fall back to the SQLite scan instead of
/// blocking the UI or silently returning nothing.
pub struct LocalSearch {
    db_path: PathBuf,
    dir: PathBuf,
    inner: Arc<Mutex<Option<SearchIndex>>>,
    ready: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    rebuilding: Arc<AtomicBool>,
}

impl LocalSearch {
    /// A handle that never indexes anything (used before the profile opens).
    pub fn disabled() -> Self {
        Self {
            db_path: PathBuf::new(),
            dir: PathBuf::new(),
            inner: Arc::new(Mutex::new(None)),
            ready: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
            rebuilding: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn open(db_path: &Path, dir: PathBuf, indexable_messages: u64) -> Self {
        let handle = Self {
            db_path: db_path.to_path_buf(),
            dir,
            inner: Arc::new(Mutex::new(None)),
            ready: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
            rebuilding: Arc::new(AtomicBool::new(false)),
        };
        match SearchIndex::open_or_create(&handle.dir) {
            Ok(index) => {
                let count = index.num_docs();
                *lock_inner(&handle.inner) = Some(index);
                if count == indexable_messages {
                    handle.ready.store(true, Ordering::SeqCst);
                } else {
                    handle.spawn_rebuild(false);
                }
            }
            Err(error) => {
                // An unwritable/corrupt index must never break the app: keep
                // the SQLite fallback and retry opening + rebuilding in the
                // background (Windows can briefly deny writes to a fresh file).
                warn!("search index unavailable: {error}");
                handle.failed.store(true, Ordering::SeqCst);
                handle.ready.store(false, Ordering::SeqCst);
                handle.spawn_rebuild(true);
            }
        }
        handle
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn is_open(&self) -> bool {
        lock_inner(&self.inner).is_some()
    }

    pub fn is_available(&self) -> bool {
        self.ready.load(Ordering::SeqCst) && !self.failed.load(Ordering::SeqCst) && self.is_open()
    }

    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.is_available() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.is_available()
    }

    pub fn upsert(&self, input: &SearchInput<'_>) {
        let error = {
            let mut guard = lock_inner(&self.inner);
            match guard.as_mut() {
                Some(index) => index.upsert(input).err(),
                None => None,
            }
        };
        if let Some(error) = error {
            self.mark_broken("upsert", &error);
        }
    }

    pub fn delete(&self, message_id: &str) {
        let error = {
            let mut guard = lock_inner(&self.inner);
            match guard.as_mut() {
                Some(index) => index.delete(message_id).err(),
                None => None,
            }
        };
        if let Some(error) = error {
            self.mark_broken("delete", &error);
        }
    }

    pub fn delete_chat(&self, chat_id: &str) {
        let error = {
            let mut guard = lock_inner(&self.inner);
            match guard.as_mut() {
                Some(index) => index.delete_chat(chat_id).err(),
                None => None,
            }
        };
        if let Some(error) = error {
            self.mark_broken("chat delete", &error);
        }
    }

    pub fn flush(&self) {
        let error = {
            let mut guard = lock_inner(&self.inner);
            match guard.as_mut() {
                Some(index) => index.flush().err(),
                None => None,
            }
        };
        if let Some(error) = error {
            self.mark_broken("flush", &error);
        }
    }

    pub fn search(
        &self,
        chat_id: Option<&str>,
        query: &str,
        limit: usize,
    ) -> SearchResult<Vec<SearchDoc>> {
        // Commit pending live writes first; a failure here means the writer is
        // gone and the caller must fall back to SQLite.
        self.flush();
        if self.failed.load(Ordering::SeqCst) {
            return Err(SearchError::Unavailable);
        }
        let mut guard = lock_inner(&self.inner);
        match guard.as_mut() {
            Some(index) => index.search(chat_id, query, limit),
            None => Err(SearchError::Unavailable),
        }
    }

    /// Re-open an index that was removed on logout. Called after a new login;
    /// if SQLite still holds history the rebuild runs in the background.
    pub fn ensure_open(&self, indexable_messages: u64) {
        if self.is_open() {
            return;
        }
        self.failed.store(false, Ordering::SeqCst);
        self.ready.store(false, Ordering::SeqCst);
        match SearchIndex::open_or_create(&self.dir) {
            Ok(index) => {
                let count = index.num_docs();
                *lock_inner(&self.inner) = Some(index);
                if count == indexable_messages {
                    self.ready.store(true, Ordering::SeqCst);
                } else {
                    self.spawn_rebuild(false);
                }
            }
            Err(error) => {
                warn!("search index reopen failed: {error}");
                self.failed.store(true, Ordering::SeqCst);
                self.ready.store(false, Ordering::SeqCst);
                self.spawn_rebuild(true);
            }
        }
    }

    /// Close the index and delete it from disk (logout / profile cleanup).
    pub fn purge(&self) {
        {
            // Dropping the writer/reader releases the memory maps and file
            // locks, which Windows requires before `remove_dir_all`.
            let mut guard = lock_inner(&self.inner);
            *guard = None;
        }
        self.failed.store(false, Ordering::SeqCst);
        self.ready.store(false, Ordering::SeqCst);
        if let Err(error) = std::fs::remove_dir_all(&self.dir) {
            if error.kind() != ErrorKind::NotFound {
                warn!("search index purge failed: {error}");
            }
        }
    }

    /// The writer thread died (Windows can return `Access denied` for a freshly
    /// created segment file). Stop answering from the broken index and rebuild
    /// it from SQLite on a background thread.
    fn mark_broken(&self, context: &str, error: &SearchError) {
        warn!("search index {context} failed, rebuilding: {error}");
        self.failed.store(true, Ordering::SeqCst);
        self.spawn_rebuild(true);
    }

    fn spawn_rebuild(&self, reopen: bool) {
        if self.rebuilding.swap(true, Ordering::SeqCst) {
            return;
        }
        self.ready.store(false, Ordering::SeqCst);
        let inner = Arc::clone(&self.inner);
        let ready = Arc::clone(&self.ready);
        let failed = Arc::clone(&self.failed);
        let rebuilding = Arc::clone(&self.rebuilding);
        let db_path = self.db_path.clone();
        let dir = self.dir.clone();
        let spawned = std::thread::Builder::new()
            .name("svyaz-search-rebuild".into())
            .spawn(move || {
                // A freshly created segment file can be temporarily locked on
                // Windows (indexer/antivirus reading it right after creation),
                // which kills the tantivy writer. Keep retrying for a while
                // before giving up for this session.
                let outcome = (|| {
                    let deadline = Instant::now() + Duration::from_secs(10);
                    let mut failures = 0u64;
                    loop {
                        // First retry re-opens the index (a killed writer cannot
                        // be revived); later retries recreate it from scratch,
                        // which also heals a meta file that opens but cannot be
                        // committed to.
                        let result = if failures == 0 && !reopen {
                            rebuild_index(&inner, &db_path)
                        } else {
                            reopen_and_rebuild(&inner, &dir, &db_path, failures >= 2)
                        };
                        match result {
                            Ok(()) => return Ok(()),
                            Err(error) => {
                                if Instant::now() >= deadline {
                                    return Err(error);
                                }
                                failures += 1;
                                std::thread::sleep(Duration::from_millis(150 * failures.min(8)));
                            }
                        }
                    }
                })();
                match outcome {
                    Ok(()) => failed.store(false, Ordering::SeqCst),
                    Err(error) => {
                        // Keep answering from SQLite rather than from an empty
                        // index; the next start retries the rebuild.
                        warn!("search index rebuild failed: {error}");
                        failed.store(true, Ordering::SeqCst);
                    }
                }
                ready.store(true, Ordering::SeqCst);
                rebuilding.store(false, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.rebuilding.store(false, Ordering::SeqCst);
            self.ready.store(true, Ordering::SeqCst);
        }
    }
}

fn reopen_and_rebuild(
    inner: &Arc<Mutex<Option<SearchIndex>>>,
    dir: &Path,
    db_path: &Path,
    wipe: bool,
) -> SearchResult<()> {
    // A killed writer cannot be revived: drop the whole index (releasing the
    // memory maps and file locks) and open it again before replaying SQLite.
    {
        let mut guard = lock_inner(inner);
        *guard = None;
    }
    if wipe {
        wipe_dir(dir)?;
    }
    let index = SearchIndex::open_or_create(dir)?;
    {
        let mut guard = lock_inner(inner);
        *guard = Some(index);
    }
    rebuild_index(inner, db_path)
}

fn rebuild_index(inner: &Arc<Mutex<Option<SearchIndex>>>, db_path: &Path) -> SearchResult<()> {
    for _attempt in 0..3 {
        {
            let mut guard = lock_inner(inner);
            let index = guard.as_mut().ok_or(SearchError::Unavailable)?;
            index.clear()?;
        }

        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_secs(5))?;

        let mut last_created = 0i64;
        let mut last_id = String::new();
        let mut first_page = true;

        loop {
            let rows: Vec<IndexableRow> = {
                let sql = if first_page {
                    "SELECT id, chat_id, created_at, body, media_name FROM messages
                     WHERE deleted = 0
                       AND (COALESCE(body, '') <> '' OR COALESCE(media_name, '') <> '')
                     ORDER BY created_at ASC, id ASC LIMIT ?1"
                } else {
                    "SELECT id, chat_id, created_at, body, media_name FROM messages
                     WHERE deleted = 0
                       AND (COALESCE(body, '') <> '' OR COALESCE(media_name, '') <> '')
                       AND (created_at > ?2 OR (created_at = ?2 AND id > ?3))
                     ORDER BY created_at ASC, id ASC LIMIT ?1"
                };
                let mut stmt = conn.prepare(sql)?;
                let mapped = if first_page {
                    stmt.query_map(params![REBUILD_BATCH as i64], |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?
                } else {
                    stmt.query_map(
                        params![REBUILD_BATCH as i64, last_created, last_id],
                        |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                            ))
                        },
                    )?
                    .collect::<Result<Vec<_>, _>>()?
                };
                mapped
            };

            if rows.is_empty() {
                break;
            }

            {
                let mut guard = lock_inner(inner);
                let index = guard.as_mut().ok_or(SearchError::Unavailable)?;
                for (id, chat_id, created_at, body, filename) in &rows {
                    index.upsert_deferred(&SearchInput {
                        message_id: id,
                        chat_id,
                        created_at: *created_at,
                        body: body.as_deref(),
                        filename: filename.as_deref(),
                    })?;
                }
                index.commit()?;
            }

            let last = rows.last().expect("non-empty batch");
            last_created = last.2;
            last_id = last.0.clone();
            first_page = false;
        }

        let indexed = {
            let guard = lock_inner(inner);
            guard.as_ref().map(SearchIndex::num_docs).unwrap_or(0)
        };
        let expected: i64 = conn.query_row(COUNT_INDEXABLE_SQL, [], |row| row.get(0))?;
        if indexed == expected.max(0) as u64 {
            return Ok(());
        }
    }
    Err(SearchError::RebuildMismatch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_terms_split_like_the_simple_tokenizer() {
        assert_eq!(
            raw_query_terms("Договор аренды, №42!"),
            vec!["Договор", "аренды", "42"]
        );
        assert_eq!(raw_query_terms("   "), Vec::<String>::new());
        assert_eq!(raw_query_terms("a_b"), vec!["a", "b"]);
    }

    #[test]
    fn writer_is_created_only_on_the_first_write() {
        let dir = tempfile::tempdir().expect("dir");
        let mut index = SearchIndex::open_or_create(dir.path()).expect("open");
        // Opening an existing profile must not reserve the 20 MiB writer heap
        // before anything is indexed (cold start + read-only search).
        assert!(!index.has_writer());
        assert_eq!(index.search(None, "машина", 10).expect("search").len(), 0);
        assert!(!index.has_writer());

        index
            .upsert(&SearchInput {
                message_id: "m1",
                chat_id: "c1",
                created_at: 1,
                body: Some("машина"),
                filename: None,
            })
            .expect("upsert");
        assert!(index.has_writer());
    }

    #[test]
    fn direct_index_roundtrip_survives_reopen() {
        let dir = tempfile::tempdir().expect("dir");
        {
            let mut index = SearchIndex::open_or_create(dir.path()).expect("open");
            index
                .upsert(&SearchInput {
                    message_id: "m1",
                    chat_id: "c1",
                    created_at: 7,
                    body: Some("купил красную машину"),
                    filename: Some("отчёт.pdf"),
                })
                .expect("upsert");
            index.flush().expect("flush");
            assert_eq!(index.num_docs(), 1);
            assert_eq!(index.search(None, "машина", 10).expect("search").len(), 1);
        }

        // Re-opening the same directory must keep the analysers and documents.
        let mut index = SearchIndex::open_or_create(dir.path()).expect("reopen");
        assert_eq!(index.num_docs(), 1);
        assert_eq!(index.search(None, "машиной", 10).expect("search").len(), 1);
        assert_eq!(index.search(None, "отч", 10).expect("prefix").len(), 1);
    }

    #[test]
    fn unreadable_segment_recreates_index_even_with_valid_metadata() {
        let dir = tempfile::tempdir().expect("dir");
        {
            let mut index = SearchIndex::open_or_create(dir.path()).expect("open");
            index
                .upsert(&SearchInput {
                    message_id: "m1",
                    chat_id: "c1",
                    created_at: 1,
                    body: Some("машина"),
                    filename: None,
                })
                .expect("upsert");
            index.flush().expect("flush");
        }
        let store = std::fs::read_dir(dir.path())
            .expect("index files")
            .map(|entry| entry.expect("entry").path())
            .find(|path| path.extension().is_some_and(|ext| ext == "store"))
            .expect("segment store");
        std::fs::remove_file(store).expect("remove segment store");
        assert!(Index::open_in_dir(dir.path()).is_ok());
        let index = SearchIndex::open_or_create(dir.path()).expect("recover");
        assert_eq!(index.num_docs(), 0);
    }

    #[test]
    fn russian_stemmer_collapses_inflections() {
        let schema = {
            let (schema, _) = build_schema();
            schema
        };
        let dir = tempfile::tempdir().expect("dir");
        // `Index::create_in_memory` avoids touching the filesystem for this
        // unit test; the tokenizer is the only thing being checked.
        let index = Index::create_in_dir(dir.path(), schema).expect("index");
        index.tokenizers().register(BODY_ANALYZER, body_analyzer());
        let mut analyzer = index
            .tokenizers()
            .get(BODY_ANALYZER)
            .expect("registered analyzer");
        let mut words = Vec::new();
        for raw in ["машина", "машиной", "машину"] {
            let mut stream = analyzer.token_stream(raw);
            assert!(stream.advance());
            words.push(stream.token().text.clone());
        }
        assert_eq!(words[0], words[1]);
        assert_eq!(words[1], words[2]);
    }
}
