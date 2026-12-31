//! Retry of jj-server calls that fail while the server restarts (docs/s3.md §8).
//!
//! The stores of jj-server-lib go straight to the server when its caching
//! daemon is off, and a direct call does not retry. These wrappers retry a
//! call when the cause is a transport failure or a storage overload of the
//! server, with bounded exponential backoff. They retry reads and content-addressed writes only. A read
//! attempt after a failure has a time limit, so a hung connection does not
//! hold the call.

use std::error::Error;
use std::fmt;
use std::path::Path;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use futures::AsyncRead;
use futures::stream::BoxStream;
use jj_lib::backend::{
    Backend, BackendError, BackendLoadError, BackendResult, ChangeId, Commit, CommitId,
    CopyHistory, CopyId, CopyRecord, FileId, RelatedCopy, SigningFn, SymlinkId, Tree, TreeId,
};
use jj_lib::index::{MutableIndex, ReadonlyIndex};
use jj_lib::index_store::{IndexStore, IndexStoreError, IndexStoreResult};
use jj_lib::object_id::{HexPrefix, PrefixResolution};
use jj_lib::op_heads_store::{OpHeadsStore, OpHeadsStoreError, OpHeadsStoreLock};
use jj_lib::op_store::{
    OpStore, OpStoreError, OpStoreResult, Operation, OperationId, View, ViewId,
};
use jj_lib::repo_path::{RepoPath, RepoPathBuf};
use jj_lib::store::Store;
use jj_lib::store_factories::{StoreFactories, StoreLoadError};
use jj_server_lib::StoreFactoriesExt as _;
use jj_server_lib::backend::JjServerBackend;
use jj_server_lib::index_store::JjServerIndexStore;
use jj_server_lib::op_heads_store::JjServerOpHeadsStore;
use jj_server_lib::op_store::JjServerOpStore;
use jj_server_lib::util::JjServerConfig;
use jj_server_lib::write_batcher::{WriteBatcher, is_batch_writes_enabled, shared_write_batcher};
use tonic::Code;

/// Overrides the retry budget in seconds; `0` turns retries off.
pub const BUDGET_ENV: &str = "JJ_LAYER_SERVER_RETRY_SECS";
/// Overrides the time limit of a retried read attempt; `0` turns it off.
pub const ATTEMPT_ENV: &str = "JJ_LAYER_SERVER_ATTEMPT_SECS";

/// When to try again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Policy {
    /// No new attempt starts after this time from the first failure.
    pub budget: Duration,
    /// The delay after the first failure. Each next delay doubles.
    pub initial: Duration,
    /// The longest delay.
    pub max_delay: Duration,
    /// The time limit of a read attempt after a failure. Zero: no limit.
    pub attempt: Duration,
}

impl Default for Policy {
    // A one-replica restart took 2.5 to 5 s, plus up to 0.43 s until the
    // node port routes to the new pod (docs/s3.md §7, §8). A read took at
    // most 0.12 s in the tests.
    fn default() -> Self {
        Self {
            budget: Duration::from_secs(10),
            initial: Duration::from_millis(50),
            max_delay: Duration::from_secs(1),
            attempt: Duration::from_secs(3),
        }
    }
}

fn secs_from_env(name: &str) -> Option<Duration> {
    let value = std::env::var(name).ok()?;
    let secs = value
        .trim()
        .parse::<f64>()
        .ok()
        .and_then(|s| Duration::try_from_secs_f64(s).ok());
    if secs.is_none() {
        eprintln!("Warning: ignoring {name}={value:?}: not a number of seconds");
    }
    secs
}

impl Policy {
    fn from_env() -> Self {
        let mut policy = Self::default();
        if let Some(budget) = secs_from_env(BUDGET_ENV) {
            policy.budget = budget;
        }
        if let Some(attempt) = secs_from_env(ATTEMPT_ENV) {
            policy.attempt = attempt;
        }
        policy
    }

    /// The delay before attempt `retry + 1` (`retry` counts from 0), or
    /// `None` when the budget is spent. `elapsed` counts from the first
    /// failure. The last delay ends at the budget.
    pub fn delay(&self, retry: u32, elapsed: Duration) -> Option<Duration> {
        let left = self.budget.checked_sub(elapsed).filter(|d| !d.is_zero())?;
        let backoff = self.initial.saturating_mul(1 << retry.min(16));
        Some(backoff.min(self.max_delay).min(left))
    }
}

fn policy() -> Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    *POLICY.get_or_init(Policy::from_env)
}

/// A read attempt that hit its time limit. Retried like a transport error.
#[derive(Debug)]
pub struct AttemptTimeout(pub Duration);

impl fmt::Display for AttemptTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "no answer from jj-server within {:?}", self.0)
    }
}

impl Error for AttemptTimeout {}

/// The store error for an attempt that hit its time limit.
pub trait FromTimeout {
    fn from_timeout(t: AttemptTimeout) -> Self;
}

impl FromTimeout for BackendError {
    fn from_timeout(t: AttemptTimeout) -> Self {
        BackendError::Other(Box::new(t))
    }
}

impl FromTimeout for OpStoreError {
    fn from_timeout(t: AttemptTimeout) -> Self {
        OpStoreError::Other(Box::new(t))
    }
}

impl FromTimeout for OpHeadsStoreError {
    fn from_timeout(t: AttemptTimeout) -> Self {
        OpHeadsStoreError::Read(Box::new(t))
    }
}

impl FromTimeout for IndexStoreError {
    fn from_timeout(t: AttemptTimeout) -> Self {
        IndexStoreError::Read(Box::new(t))
    }
}

/// The message of each `ResourceExhausted` that jj-server makes from a
/// storage error (`From<StoreError> for tonic::Status`): a PostgreSQL pool
/// wait timeout, too many connections, a cloud store quota. A request limit
/// (a size, a budget of the request) has its own message.
pub const STORE_EXHAUSTED: &str = "storage backend resource exhausted";

/// Whether `err` comes from a failed connection or a short outage, not from
/// an answer that a new attempt gets again. A status the server sends has
/// no source; tonic gives a source to the status it makes from a local
/// transport or HTTP/2 failure.
pub fn is_transient(err: &(dyn Error + 'static)) -> bool {
    let mut cur = Some(err);
    while let Some(e) = cur {
        if e.is::<AttemptTimeout>() {
            return true;
        }
        if let Some(status) = e.downcast_ref::<tonic::Status>() {
            return match status.code() {
                Code::Unavailable => true,
                Code::Unknown | Code::Internal | Code::Cancelled => status.source().is_some(),
                Code::ResourceExhausted => {
                    status.source().is_none() && status.message() == STORE_EXHAUSTED
                }
                _ => false,
            };
        }
        if let Some(transport) = e.downcast_ref::<tonic::transport::Error>() {
            // A connect failure has a source; an invalid URI has none.
            return transport.source().is_some();
        }
        cur = next_cause(e);
    }
    false
}

/// The next error in the chain of `e`.
fn next_cause<'a>(e: &'a (dyn Error + 'static)) -> Option<&'a (dyn Error + 'static)> {
    // `#[error(transparent)]` hides the inner error from `source()`.
    match (
        e.downcast_ref::<BackendError>(),
        e.downcast_ref::<OpStoreError>(),
    ) {
        (Some(BackendError::Other(inner)), _) | (_, Some(OpStoreError::Other(inner))) => {
            Some(inner.as_ref())
        }
        _ => e.source(),
    }
}

/// The gRPC code and message, or the transport error, in the chain of
/// `err`, for the debug log. The top error of jj-lib often hides it (for
/// example "Failed to read operation heads").
pub fn cause(err: &(dyn Error + 'static)) -> Option<String> {
    let mut cur = Some(err);
    while let Some(e) = cur {
        if let Some(status) = e.downcast_ref::<tonic::Status>() {
            return Some(format!("{:?}: {}", status.code(), status.message()));
        }
        if let Some(transport) = e.downcast_ref::<tonic::transport::Error>() {
            return Some(format!("transport: {transport}"));
        }
        cur = next_cause(e);
    }
    None
}

/// The state of one retried call.
pub struct Retry {
    policy: Policy,
    first_failure: Option<Instant>,
    retries: u32,
}

impl Retry {
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            first_failure: None,
            retries: 0,
        }
    }

    /// The time limit of the next attempt of a read. The first attempt has
    /// none: a slow read with no failure must not be cut.
    pub fn attempt_limit(&self) -> Option<Duration> {
        Some(self.policy.attempt).filter(|d| self.retries > 0 && !d.is_zero())
    }

    /// The delay before the next attempt after `err`, or `None` to give up.
    pub fn next(&mut self, what: &str, err: &(dyn Error + 'static)) -> Option<Duration> {
        if !is_transient(err) {
            return None;
        }
        let first = *self.first_failure.get_or_insert_with(Instant::now);
        let delay = self.policy.delay(self.retries, first.elapsed())?;
        self.retries += 1;
        let cause = cause(err).map(|c| format!("; {c}")).unwrap_or_default();
        tracing::debug!(
            retry = self.retries,
            ?delay,
            "jj-server {what} failed ({err}{cause}); retrying"
        );
        Some(delay)
    }
}

// jj-lib polls store futures on its own executor; the timer runs on
// jj-server-lib's runtime.
async fn sleep(delay: Duration) {
    let _ = jj_server_lib::util::run_on_tokio(async move {
        tokio::time::sleep(delay).await;
        Ok(())
    })
    .await;
}

/// Runs `attempt`, or fails with `AttemptTimeout` after `limit`. The
/// dropped attempt is a read: dropping it changes nothing on the server.
///
/// On a timeout, drops the pooled channel to `url`: its connection can hang
/// for longer than the server stop (a connection to a pod that is gone),
/// and the next attempt would wait on the same connection.
async fn within<T, E: FromTimeout>(
    limit: Duration,
    url: &str,
    attempt: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let attempt = std::pin::pin!(attempt);
    let timer = std::pin::pin!(sleep(limit));
    match futures::future::select(attempt, timer).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(_) => {
            jj_server_lib::util::evict_cached_channel(url);
            Err(E::from_timeout(AttemptTimeout(limit)))
        }
    }
}

/// Runs `$call` again while it fails with a transient error.
///
/// - `retry!(what, call)`: a write; no attempt is cut.
/// - `retry!(read url, what, call)`: a read; an attempt after a failure
///   is cut at the time limit, and the channel to `url` is dropped.
/// - `retry!(read_if url, cond, what, call)`: a read that is cut only
///   while `cond` is true (checked before each attempt).
macro_rules! retry {
    ($what:literal, $call:expr) => {
        retry!(@ policy(), false, "", $what, $call)
    };
    (read $url:expr, $what:literal, $call:expr) => {
        retry!(@ policy(), true, $url, $what, $call)
    };
    (read_if $url:expr, $cut:expr, $what:literal, $call:expr) => {
        retry!(@ policy(), $cut, $url, $what, $call)
    };
    (@ $policy:expr, $cut:expr, $url:expr, $what:literal, $call:expr) => {{
        let mut retry = Retry::new($policy);
        loop {
            let result = match retry.attempt_limit().filter(|_| $cut) {
                Some(limit) => within(limit, $url, async { $call }).await,
                None => $call,
            };
            match result {
                Err(err) => match retry.next($what, &err) {
                    Some(delay) => sleep(delay).await,
                    None => break Err(err),
                },
                ok => break ok,
            }
        }
    }};
}

/// Registers the jj-server stores of jj-server-lib, each in a retry wrapper.
pub fn add_jj_server(stores: &mut StoreFactories) {
    let inner = Rc::new({
        let mut inner = StoreFactories::empty();
        inner.add_jj_server();
        inner
    });
    let f = Rc::clone(&inner);
    stores.add_backend(
        JjServerBackend::name(),
        Box::new(move |settings, path| {
            let backend = f.load_backend(settings, path).map_err(load_error)?;
            Ok(Box::new(RetryBackend(backend, url(path)?)))
        }),
    );
    let f = Rc::clone(&inner);
    stores.add_op_store(
        JjServerOpStore::name(),
        Box::new(move |settings, path, root| {
            let op_store = f.load_op_store(settings, path, root).map_err(load_error)?;
            Ok(Box::new(RetryOpStore(op_store, url(path)?, batcher(path)?)))
        }),
    );
    let f = Rc::clone(&inner);
    stores.add_op_heads_store(
        JjServerOpHeadsStore::name(),
        Box::new(move |settings, path| {
            let op_heads = f.load_op_heads_store(settings, path).map_err(load_error)?;
            Ok(Box::new(RetryOpHeadsStore(
                op_heads,
                url(path)?,
                batcher(path)?,
            )))
        }),
    );
    stores.add_index_store(
        JjServerIndexStore::name(),
        Box::new(move |settings, path| {
            let index = inner.load_index_store(settings, path).map_err(load_error)?;
            Ok(Box::new(RetryIndexStore(index, url(path)?)))
        }),
    );
}

fn load_error(err: StoreLoadError) -> BackendLoadError {
    match err {
        StoreLoadError::Backend(err) => err,
        err => BackendLoadError(err.into()),
    }
}

/// The server URL of the store at `path`.
fn url(path: &Path) -> Result<String, BackendLoadError> {
    Ok(JjServerConfig::load_from_store(path)
        .map_err(BackendLoadError)?
        .server_url)
}

/// The write batcher that jj-server-lib shares with the store at `path`.
fn batcher(path: &Path) -> Result<Option<Arc<WriteBatcher>>, BackendLoadError> {
    if !is_batch_writes_enabled() {
        return Ok(None);
    }
    let config = JjServerConfig::load_from_store(path).map_err(BackendLoadError)?;
    Ok(Some(shared_write_batcher(
        &config.server_url,
        config.effective_project_id(),
        &config.repo_id,
    )))
}

/// Whether a read through a store with `batcher` may be cut: not while it
/// sends staged writes first (`get_op_heads` and the prefix lookup do).
fn no_staged_writes(batcher: &Option<Arc<WriteBatcher>>) -> bool {
    batcher.as_ref().is_none_or(|b| !b.has_pending_writes())
}

#[derive(Debug)]
struct RetryBackend(Box<dyn Backend>, String);

// Not retried: `write_file` (its reader is spent after one attempt) and `gc`.
// The other writes are content-addressed: a second write of the same object
// gives the same ID.
#[async_trait]
impl Backend for RetryBackend {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn commit_id_length(&self) -> usize {
        self.0.commit_id_length()
    }
    fn change_id_length(&self) -> usize {
        self.0.change_id_length()
    }
    fn root_commit_id(&self) -> &CommitId {
        self.0.root_commit_id()
    }
    fn root_change_id(&self) -> &ChangeId {
        self.0.root_change_id()
    }
    fn empty_tree_id(&self) -> &TreeId {
        self.0.empty_tree_id()
    }
    fn concurrency(&self) -> usize {
        self.0.concurrency()
    }
    async fn read_file(
        &self,
        path: &RepoPath,
        id: &FileId,
    ) -> BackendResult<Pin<Box<dyn AsyncRead + Send>>> {
        retry!(read & self.1, "read_file", self.0.read_file(path, id).await)
    }
    async fn write_file(
        &self,
        path: &RepoPath,
        contents: &mut (dyn AsyncRead + Send + Unpin),
    ) -> BackendResult<FileId> {
        self.0.write_file(path, contents).await
    }
    async fn read_symlink(&self, path: &RepoPath, id: &SymlinkId) -> BackendResult<String> {
        retry!(
            read & self.1,
            "read_symlink",
            self.0.read_symlink(path, id).await
        )
    }
    async fn write_symlink(&self, path: &RepoPath, target: &str) -> BackendResult<SymlinkId> {
        retry!("write_symlink", self.0.write_symlink(path, target).await)
    }
    async fn read_copy(&self, id: &CopyId) -> BackendResult<CopyHistory> {
        retry!(read & self.1, "read_copy", self.0.read_copy(id).await)
    }
    async fn write_copy(&self, copy: &CopyHistory) -> BackendResult<CopyId> {
        retry!("write_copy", self.0.write_copy(copy).await)
    }
    async fn get_related_copies(&self, copy_id: &CopyId) -> BackendResult<Vec<RelatedCopy>> {
        retry!(
            read & self.1,
            "get_related_copies",
            self.0.get_related_copies(copy_id).await
        )
    }
    async fn read_tree(&self, path: &RepoPath, id: &TreeId) -> BackendResult<Tree> {
        retry!(read & self.1, "read_tree", self.0.read_tree(path, id).await)
    }
    async fn write_tree(&self, path: &RepoPath, contents: &Tree) -> BackendResult<TreeId> {
        retry!("write_tree", self.0.write_tree(path, contents).await)
    }
    async fn read_commit(&self, id: &CommitId) -> BackendResult<Commit> {
        retry!(read & self.1, "read_commit", self.0.read_commit(id).await)
    }
    async fn write_commit(
        &self,
        contents: Commit,
        mut sign_with: Option<&mut SigningFn>,
    ) -> BackendResult<(CommitId, Commit)> {
        retry!(
            "write_commit",
            self.0
                .write_commit(contents.clone(), sign_with.as_deref_mut())
                .await
        )
    }
    fn get_copy_records(
        &self,
        paths: Option<&[RepoPathBuf]>,
        root: &CommitId,
        head: &CommitId,
    ) -> BackendResult<BoxStream<'_, BackendResult<CopyRecord>>> {
        self.0.get_copy_records(paths, root, head)
    }
    async fn gc(&self, heads: &[CommitId], keep_newer: SystemTime) -> BackendResult<()> {
        self.0.gc(heads, keep_newer).await
    }
}

#[derive(Debug)]
struct RetryOpStore(Box<dyn OpStore>, String, Option<Arc<WriteBatcher>>);

// Views and operations are content-addressed, so their writes are retried.
#[async_trait]
impl OpStore for RetryOpStore {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn root_operation_id(&self) -> &OperationId {
        self.0.root_operation_id()
    }
    async fn read_view(&self, id: &ViewId) -> OpStoreResult<View> {
        retry!(read & self.1, "read_view", self.0.read_view(id).await)
    }
    async fn write_view(&self, contents: &View) -> OpStoreResult<ViewId> {
        retry!("write_view", self.0.write_view(contents).await)
    }
    async fn read_operation(&self, id: &OperationId) -> OpStoreResult<Operation> {
        retry!(
            read & self.1,
            "read_operation",
            self.0.read_operation(id).await
        )
    }
    async fn write_operation(&self, contents: &Operation) -> OpStoreResult<OperationId> {
        retry!("write_operation", self.0.write_operation(contents).await)
    }
    async fn resolve_operation_id_prefix(
        &self,
        prefix: &HexPrefix,
    ) -> OpStoreResult<PrefixResolution<OperationId>> {
        retry!(
            read_if & self.1,
            no_staged_writes(&self.2),
            "resolve_operation_id_prefix",
            self.0.resolve_operation_id_prefix(prefix).await
        )
    }
    async fn gc(&self, head_ids: &[OperationId], keep_newer: SystemTime) -> OpStoreResult<()> {
        self.0.gc(head_ids, keep_newer).await
    }
}

#[derive(Debug)]
struct RetryOpHeadsStore(Box<dyn OpHeadsStore>, String, Option<Arc<WriteBatcher>>);

// `update_op_heads` is not retried. It is not a compare-and-swap: the server
// keeps sibling heads, and after a lost answer its outcome is unknown.
#[async_trait]
impl OpHeadsStore for RetryOpHeadsStore {
    fn name(&self) -> &str {
        self.0.name()
    }
    async fn update_op_heads(
        &self,
        old_ids: &[OperationId],
        new_id: &OperationId,
    ) -> Result<(), OpHeadsStoreError> {
        self.0.update_op_heads(old_ids, new_id).await
    }
    async fn get_op_heads(&self) -> Result<Vec<OperationId>, OpHeadsStoreError> {
        retry!(
            read_if & self.1,
            no_staged_writes(&self.2),
            "get_op_heads",
            self.0.get_op_heads().await
        )
    }
    async fn lock(&self) -> Result<Box<dyn OpHeadsStoreLock + '_>, OpHeadsStoreError> {
        self.0.lock().await
    }
}

#[derive(Debug)]
struct RetryIndexStore(Box<dyn IndexStore>, String);

#[async_trait(?Send)]
impl IndexStore for RetryIndexStore {
    fn name(&self) -> &str {
        self.0.name()
    }
    async fn get_index_at_op(
        &self,
        op: &jj_lib::operation::Operation,
        store: &Arc<Store>,
    ) -> IndexStoreResult<Box<dyn ReadonlyIndex>> {
        retry!(
            read & self.1,
            "get_index_at_op",
            self.0.get_index_at_op(op, store).await
        )
    }
    fn write_index(
        &self,
        index: Box<dyn MutableIndex>,
        op: &jj_lib::operation::Operation,
    ) -> IndexStoreResult<Box<dyn ReadonlyIndex>> {
        self.0.write_index(index, op)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicU32, Ordering};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn transport_status() -> tonic::Status {
        // What tonic makes of a broken connection (docs/s3.md §8).
        tonic::Status::from_error(Box::new(std::io::Error::other("connection reset")))
    }

    fn backend_other(status: tonic::Status) -> BackendError {
        BackendError::Other(Box::new(status))
    }

    fn store_exhausted() -> tonic::Status {
        // What jj-server sends for a PostgreSQL pool wait timeout.
        tonic::Status::resource_exhausted(STORE_EXHAUSTED)
    }

    #[test]
    fn transient_errors() {
        assert_eq!(transport_status().code(), Code::Unknown);
        let cases: Vec<(&str, Box<dyn Error>)> = vec![
            (
                "unavailable",
                Box::new(tonic::Status::unavailable("connection error")),
            ),
            ("local transport", Box::new(transport_status())),
            (
                "in BackendError::Other",
                Box::new(backend_other(transport_status())),
            ),
            (
                "in OpStoreError::Other",
                Box::new(OpStoreError::Other(Box::new(transport_status()))),
            ),
            (
                "op heads read",
                Box::new(OpHeadsStoreError::Read(Box::new(transport_status()))),
            ),
            (
                "index read",
                Box::new(IndexStoreError::Read(Box::new(tonic::Status::unavailable(
                    "",
                )))),
            ),
            (
                "read object",
                Box::new(BackendError::ReadObject {
                    object_type: "tree".into(),
                    hash: "00".into(),
                    source: Box::new(tonic::Status::unavailable("")),
                }),
            ),
            ("storage exhausted", Box::new(store_exhausted())),
            (
                "storage exhausted in BackendError::Other",
                Box::new(backend_other(store_exhausted())),
            ),
            (
                "storage exhausted in op heads read",
                Box::new(OpHeadsStoreError::Read(Box::new(store_exhausted()))),
            ),
        ];
        for (name, err) in cases {
            assert!(is_transient(err.as_ref()), "{name}: {err:?}");
        }
    }

    #[test]
    fn permanent_errors() {
        let cases: Vec<(&str, Box<dyn Error>)> = vec![
            (
                "no token",
                Box::new(tonic::Status::unauthenticated("missing authorization")),
            ),
            (
                "wrong token in op heads read",
                Box::new(OpHeadsStoreError::Read(Box::new(
                    tonic::Status::unauthenticated("invalid bearer token"),
                ))),
            ),
            (
                "denied",
                Box::new(backend_other(tonic::Status::permission_denied(""))),
            ),
            (
                "not found",
                Box::new(backend_other(tonic::Status::not_found(""))),
            ),
            (
                "invalid argument",
                Box::new(tonic::Status::invalid_argument("")),
            ),
            ("deadline", Box::new(tonic::Status::deadline_exceeded(""))),
            // Sent by the server: no source.
            (
                "server unknown",
                Box::new(tonic::Status::unknown("transport error")),
            ),
            (
                "server internal",
                Box::new(tonic::Status::internal("db error")),
            ),
            (
                "object not found",
                Box::new(BackendError::ObjectNotFound {
                    object_type: "commit".into(),
                    hash: "00".into(),
                    source: Some(Box::new(tonic::Status::not_found(""))),
                }),
            ),
            (
                "unsupported",
                Box::new(BackendError::Unsupported("merge".into())),
            ),
            // Request limits of jj-server: a new attempt gets the same answer.
            (
                "batch size limit",
                Box::new(backend_other(tonic::Status::resource_exhausted(
                    "batch inline file payload exceeds maximum of 33554432 bytes",
                ))),
            ),
            (
                "op walk cap",
                Box::new(tonic::Status::resource_exhausted(
                    "operation walk exceeded the limit of 10000 operations",
                )),
            ),
            (
                "storage exhausted with a suffix",
                Box::new(tonic::Status::resource_exhausted(format!(
                    "{STORE_EXHAUSTED}: quota"
                ))),
            ),
            ("local resource exhausted", {
                let mut status = store_exhausted();
                status.set_source(Arc::new(std::io::Error::other("h2")));
                Box::new(status)
            }),
            ("plain", Box::new(OpStoreError::Other("bad view".into()))),
            ("io", Box::new(std::io::Error::other("token file"))),
        ];
        for (name, err) in cases {
            assert!(!is_transient(err.as_ref()), "{name}: {err:?}");
        }
    }

    #[test]
    fn cause_names_the_grpc_status() {
        let cases: Vec<(Box<dyn Error>, Option<&str>)> = vec![
            (
                Box::new(OpHeadsStoreError::Read(Box::new(store_exhausted()))),
                Some("ResourceExhausted: storage backend resource exhausted"),
            ),
            (
                Box::new(backend_other(tonic::Status::unavailable("db down"))),
                Some("Unavailable: db down"),
            ),
            (
                Box::new(OpStoreError::Other(Box::new(transport_status()))),
                Some("Unknown: connection reset"),
            ),
            (Box::new(std::io::Error::other("token file")), None),
        ];
        for (err, want) in cases {
            assert_eq!(cause(err.as_ref()).as_deref(), want, "{err:?}");
        }
    }

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let p = Policy::default();
        let delays: Vec<_> = (0..8)
            .map(|n| p.delay(n, Duration::ZERO).unwrap())
            .collect();
        assert_eq!(
            delays,
            [50, 100, 200, 400, 800, 1000, 1000, 1000].map(ms).to_vec()
        );
        assert_eq!(p.delay(u32::MAX, Duration::ZERO), Some(p.max_delay));
    }

    #[test]
    fn budget_bounds_the_total() {
        let p = Policy::default();
        assert_eq!(p.delay(9, ms(9_700)), Some(ms(300)));
        assert_eq!(p.delay(9, p.budget), None);
        assert_eq!(p.delay(0, ms(20_000)), None);
        let off = Policy {
            budget: Duration::ZERO,
            ..p
        };
        assert_eq!(off.delay(0, Duration::ZERO), None);

        // Sum of the delays if each attempt fails at once.
        let (mut elapsed, mut retries) = (Duration::ZERO, 0);
        while let Some(d) = p.delay(retries, elapsed) {
            elapsed += d;
            retries += 1;
        }
        assert_eq!(elapsed, p.budget);
        assert_eq!(retries, 14);
    }

    fn run(policy: Policy, fail: u32, err: fn() -> BackendError) -> (BackendResult<u32>, u32) {
        let calls = AtomicU32::new(0);
        let result = futures::executor::block_on(async {
            retry!(@ policy, false, "", "test", {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                if n <= fail { Err(err()) } else { Ok(n) }
            })
        });
        (result, calls.load(Ordering::SeqCst))
    }

    fn short() -> Policy {
        Policy {
            budget: ms(200),
            initial: ms(1),
            max_delay: ms(20),
            attempt: ms(30),
        }
    }

    /// Attempt 1 fails at once, attempt 2 takes `slow` (forever if `None`),
    /// attempt 3 passes. Returns the result, the calls and the time.
    fn run_slow(cut: bool, slow: Option<Duration>) -> (BackendResult<u32>, u32, Duration) {
        let calls = AtomicU32::new(0);
        let start = Instant::now();
        let result = futures::executor::block_on(async {
            retry!(@ short(), cut, "", "test", {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                match (n, slow) {
                    (1, _) => Err(backend_other(transport_status())),
                    (2, None) => futures::future::pending().await,
                    (2, Some(d)) => {
                        sleep(d).await;
                        Ok(n)
                    }
                    _ => Ok(n),
                }
            })
        });
        (result, calls.load(Ordering::SeqCst), start.elapsed())
    }

    #[test]
    fn hung_read_attempt_is_cut_and_retried() {
        let (result, calls, took) = run_slow(true, None);
        assert_eq!(result.unwrap(), 3);
        assert_eq!(calls, 3);
        assert!(took >= ms(30) && took < ms(1_000), "{took:?}");
    }

    #[test]
    fn slow_read_attempt_is_cut_at_the_limit() {
        let (result, calls, _) = run_slow(true, Some(ms(300)));
        assert_eq!(result.unwrap(), 3);
        assert_eq!(calls, 3);
    }

    #[test]
    fn writes_are_never_cut() {
        let (result, calls, took) = run_slow(false, Some(ms(100)));
        assert_eq!(result.unwrap(), 2);
        assert_eq!(calls, 2);
        assert!(took >= ms(100), "{took:?}");
    }

    #[test]
    fn first_attempt_is_never_cut() {
        let calls = AtomicU32::new(0);
        let result: BackendResult<u32> = futures::executor::block_on(async {
            retry!(@ short(), true, "", "test", {
                calls.fetch_add(1, Ordering::SeqCst);
                sleep(ms(100)).await;
                Ok(1)
            })
        });
        assert_eq!(result.unwrap(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cut_attempts_stay_within_the_budget() {
        let calls = AtomicU32::new(0);
        let start = Instant::now();
        let result: BackendResult<u32> = futures::executor::block_on(async {
            retry!(@ short(), true, "", "test", {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(backend_other(transport_status()))
                } else {
                    futures::future::pending().await
                }
            })
        });
        let took = start.elapsed();
        let err = result.unwrap_err();
        assert!(is_transient(&err), "{err:?}");
        assert!(err.to_string().contains("no answer"), "{err}");
        // The last attempt starts before the budget ends and runs its limit.
        assert!(took >= ms(200) && took < ms(200 + 30 + 500), "{took:?}");
        assert!(calls.load(Ordering::SeqCst) > 2);
    }

    #[test]
    fn timeout_errors_fit_each_store() {
        let t = || AttemptTimeout(ms(3));
        assert!(is_transient(&BackendError::from_timeout(t())));
        assert!(is_transient(&OpStoreError::from_timeout(t())));
        assert!(is_transient(&OpHeadsStoreError::from_timeout(t())));
        assert!(is_transient(&IndexStoreError::from_timeout(t())));
    }

    #[test]
    fn retries_until_success() {
        let (result, calls) = run(short(), 3, || backend_other(transport_status()));
        assert_eq!(result.unwrap(), 4);
        assert_eq!(calls, 4);
    }

    #[test]
    fn retries_storage_exhausted_writes() {
        let (result, calls) = run(short(), 3, || backend_other(store_exhausted()));
        assert_eq!(result.unwrap(), 4);
        assert_eq!(calls, 4);
    }

    #[test]
    fn retries_storage_exhausted_reads() {
        let calls = AtomicU32::new(0);
        let result: BackendResult<u32> = futures::executor::block_on(async {
            retry!(@ short(), true, "", "test", {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                if n <= 2 { Err(backend_other(store_exhausted())) } else { Ok(n) }
            })
        });
        assert_eq!(result.unwrap(), 3);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn never_retries_request_limits() {
        let (result, calls) = run(short(), 3, || {
            backend_other(tonic::Status::resource_exhausted(
                "batch inline file payload exceeds maximum of 33554432 bytes",
            ))
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }

    /// Op heads that fail with a storage `ResourceExhausted` `fail` times.
    #[derive(Debug)]
    struct ExhaustedOpHeads {
        fail: u32,
        gets: Arc<AtomicU32>,
        updates: Arc<AtomicU32>,
    }

    #[async_trait]
    impl OpHeadsStore for ExhaustedOpHeads {
        fn name(&self) -> &str {
            "exhausted"
        }
        async fn update_op_heads(
            &self,
            _old_ids: &[OperationId],
            new_id: &OperationId,
        ) -> Result<(), OpHeadsStoreError> {
            self.updates.fetch_add(1, Ordering::SeqCst);
            Err(OpHeadsStoreError::Write {
                new_op_id: new_id.clone(),
                source: Box::new(store_exhausted()),
            })
        }
        async fn get_op_heads(&self) -> Result<Vec<OperationId>, OpHeadsStoreError> {
            if self.gets.fetch_add(1, Ordering::SeqCst) < self.fail {
                Err(OpHeadsStoreError::Read(Box::new(store_exhausted())))
            } else {
                Ok(vec![])
            }
        }
        async fn lock(&self) -> Result<Box<dyn OpHeadsStoreLock + '_>, OpHeadsStoreError> {
            Err(OpHeadsStoreError::Lock(Box::new(store_exhausted())))
        }
    }

    #[test]
    fn storage_exhausted_retries_op_heads_reads_not_updates() {
        let (gets, updates) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let inner = ExhaustedOpHeads {
            fail: 2,
            gets: Arc::clone(&gets),
            updates: Arc::clone(&updates),
        };
        let store = RetryOpHeadsStore(Box::new(inner), String::new(), None);
        futures::executor::block_on(async {
            assert!(store.get_op_heads().await.is_ok());
            let id = OperationId::new(vec![0; 64]);
            assert!(store.update_op_heads(&[], &id).await.is_err());
        });
        assert_eq!(gets.load(Ordering::SeqCst), 3);
        assert_eq!(updates.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn never_retries_auth_errors() {
        let (result, calls) = run(short(), 3, || {
            backend_other(tonic::Status::unauthenticated("invalid bearer token"))
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn gives_up_after_the_budget() {
        let start = Instant::now();
        let (result, calls) = run(short(), u32::MAX, || {
            backend_other(tonic::Status::unavailable(""))
        });
        let took = start.elapsed();
        assert!(result.is_err());
        assert!(calls > 3, "{calls} calls");
        assert!(took >= ms(200) && took < ms(2_000), "{took:?}");
    }

    #[test]
    fn zero_budget_turns_retries_off() {
        let off = Policy {
            budget: Duration::ZERO,
            ..short()
        };
        let (result, calls) = run(off, 1, || backend_other(tonic::Status::unavailable("")));
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }
}
