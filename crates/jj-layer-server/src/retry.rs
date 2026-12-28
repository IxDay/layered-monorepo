//! Retry of jj-server calls that fail while the server restarts (docs/s3.md §8).
//!
//! The stores of jj-server-lib go straight to the server when its caching
//! daemon is off, and a direct call does not retry. These wrappers retry a
//! call when the cause is a transport failure, with bounded exponential
//! backoff. They retry reads and content-addressed writes only.

use std::error::Error;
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
use jj_lib::index_store::{IndexStore, IndexStoreResult};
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
use tonic::Code;

/// Overrides the retry budget in seconds; `0` turns retries off.
pub const BUDGET_ENV: &str = "JJ_LAYER_SERVER_RETRY_SECS";

/// When to try again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Policy {
    /// No new attempt starts after this time from the first attempt.
    pub budget: Duration,
    /// The delay after the first failure. Each next delay doubles.
    pub initial: Duration,
    /// The longest delay.
    pub max_delay: Duration,
}

impl Default for Policy {
    // A one-replica restart took 2.5 to 4 s, plus up to 0.43 s until the
    // node port routes to the new pod (docs/s3.md §7, §8).
    fn default() -> Self {
        Self {
            budget: Duration::from_secs(10),
            initial: Duration::from_millis(50),
            max_delay: Duration::from_secs(1),
        }
    }
}

impl Policy {
    fn from_env() -> Self {
        let mut policy = Self::default();
        if let Ok(value) = std::env::var(BUDGET_ENV) {
            match value
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(|s| Duration::try_from_secs_f64(s).ok())
            {
                Some(budget) => policy.budget = budget,
                None => {
                    eprintln!("Warning: ignoring {BUDGET_ENV}={value:?}: not a number of seconds")
                }
            }
        }
        policy
    }

    /// The delay before attempt `retry + 1` (`retry` counts from 0), or
    /// `None` when the budget is spent. The last delay ends at the budget.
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

/// Whether `err` comes from a failed connection, not from an answer of the
/// server. A status the server sends has no source; tonic gives a source to
/// the status it makes from a local transport or HTTP/2 failure.
pub fn is_transient(err: &(dyn Error + 'static)) -> bool {
    let mut cur = Some(err);
    while let Some(e) = cur {
        if let Some(status) = e.downcast_ref::<tonic::Status>() {
            return match status.code() {
                Code::Unavailable => true,
                Code::Unknown | Code::Internal | Code::Cancelled => status.source().is_some(),
                _ => false,
            };
        }
        if let Some(transport) = e.downcast_ref::<tonic::transport::Error>() {
            // A connect failure has a source; an invalid URI has none.
            return transport.source().is_some();
        }
        // `#[error(transparent)]` hides the inner error from `source()`.
        cur = match (
            e.downcast_ref::<BackendError>(),
            e.downcast_ref::<OpStoreError>(),
        ) {
            (Some(BackendError::Other(inner)), _) | (_, Some(OpStoreError::Other(inner))) => {
                Some(inner.as_ref())
            }
            _ => e.source(),
        };
    }
    false
}

/// The state of one retried call.
pub struct Retry {
    policy: Policy,
    start: Instant,
    retries: u32,
}

impl Retry {
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            start: Instant::now(),
            retries: 0,
        }
    }

    /// The delay before the next attempt after `err`, or `None` to give up.
    pub fn next(&mut self, what: &str, err: &(dyn Error + 'static)) -> Option<Duration> {
        if !is_transient(err) {
            return None;
        }
        let delay = self.policy.delay(self.retries, self.start.elapsed())?;
        self.retries += 1;
        tracing::debug!(
            retry = self.retries,
            ?delay,
            "jj-server {what} failed ({err}); retrying"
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

/// Runs `$call` again while it fails with a transient error.
macro_rules! retry {
    ($what:literal, $call:expr) => {
        retry!(policy(), $what, $call)
    };
    ($policy:expr, $what:literal, $call:expr) => {{
        let mut retry = Retry::new($policy);
        loop {
            match $call {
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
            Ok(Box::new(RetryBackend(backend)))
        }),
    );
    let f = Rc::clone(&inner);
    stores.add_op_store(
        JjServerOpStore::name(),
        Box::new(move |settings, path, root| {
            let op_store = f.load_op_store(settings, path, root).map_err(load_error)?;
            Ok(Box::new(RetryOpStore(op_store)))
        }),
    );
    let f = Rc::clone(&inner);
    stores.add_op_heads_store(
        JjServerOpHeadsStore::name(),
        Box::new(move |settings, path| {
            let op_heads = f.load_op_heads_store(settings, path).map_err(load_error)?;
            Ok(Box::new(RetryOpHeadsStore(op_heads)))
        }),
    );
    stores.add_index_store(
        JjServerIndexStore::name(),
        Box::new(move |settings, path| {
            let index = inner.load_index_store(settings, path).map_err(load_error)?;
            Ok(Box::new(RetryIndexStore(index)))
        }),
    );
}

fn load_error(err: StoreLoadError) -> BackendLoadError {
    match err {
        StoreLoadError::Backend(err) => err,
        err => BackendLoadError(err.into()),
    }
}

#[derive(Debug)]
struct RetryBackend(Box<dyn Backend>);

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
        retry!("read_file", self.0.read_file(path, id).await)
    }
    async fn write_file(
        &self,
        path: &RepoPath,
        contents: &mut (dyn AsyncRead + Send + Unpin),
    ) -> BackendResult<FileId> {
        self.0.write_file(path, contents).await
    }
    async fn read_symlink(&self, path: &RepoPath, id: &SymlinkId) -> BackendResult<String> {
        retry!("read_symlink", self.0.read_symlink(path, id).await)
    }
    async fn write_symlink(&self, path: &RepoPath, target: &str) -> BackendResult<SymlinkId> {
        retry!("write_symlink", self.0.write_symlink(path, target).await)
    }
    async fn read_copy(&self, id: &CopyId) -> BackendResult<CopyHistory> {
        retry!("read_copy", self.0.read_copy(id).await)
    }
    async fn write_copy(&self, copy: &CopyHistory) -> BackendResult<CopyId> {
        retry!("write_copy", self.0.write_copy(copy).await)
    }
    async fn get_related_copies(&self, copy_id: &CopyId) -> BackendResult<Vec<RelatedCopy>> {
        retry!(
            "get_related_copies",
            self.0.get_related_copies(copy_id).await
        )
    }
    async fn read_tree(&self, path: &RepoPath, id: &TreeId) -> BackendResult<Tree> {
        retry!("read_tree", self.0.read_tree(path, id).await)
    }
    async fn write_tree(&self, path: &RepoPath, contents: &Tree) -> BackendResult<TreeId> {
        retry!("write_tree", self.0.write_tree(path, contents).await)
    }
    async fn read_commit(&self, id: &CommitId) -> BackendResult<Commit> {
        retry!("read_commit", self.0.read_commit(id).await)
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
struct RetryOpStore(Box<dyn OpStore>);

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
        retry!("read_view", self.0.read_view(id).await)
    }
    async fn write_view(&self, contents: &View) -> OpStoreResult<ViewId> {
        retry!("write_view", self.0.write_view(contents).await)
    }
    async fn read_operation(&self, id: &OperationId) -> OpStoreResult<Operation> {
        retry!("read_operation", self.0.read_operation(id).await)
    }
    async fn write_operation(&self, contents: &Operation) -> OpStoreResult<OperationId> {
        retry!("write_operation", self.0.write_operation(contents).await)
    }
    async fn resolve_operation_id_prefix(
        &self,
        prefix: &HexPrefix,
    ) -> OpStoreResult<PrefixResolution<OperationId>> {
        retry!(
            "resolve_operation_id_prefix",
            self.0.resolve_operation_id_prefix(prefix).await
        )
    }
    async fn gc(&self, head_ids: &[OperationId], keep_newer: SystemTime) -> OpStoreResult<()> {
        self.0.gc(head_ids, keep_newer).await
    }
}

#[derive(Debug)]
struct RetryOpHeadsStore(Box<dyn OpHeadsStore>);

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
        retry!("get_op_heads", self.0.get_op_heads().await)
    }
    async fn lock(&self) -> Result<Box<dyn OpHeadsStoreLock + '_>, OpHeadsStoreError> {
        self.0.lock().await
    }
}

#[derive(Debug)]
struct RetryIndexStore(Box<dyn IndexStore>);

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
        retry!("get_index_at_op", self.0.get_index_at_op(op, store).await)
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
    use jj_lib::index_store::IndexStoreError;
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
            ("plain", Box::new(OpStoreError::Other("bad view".into()))),
            ("io", Box::new(std::io::Error::other("token file"))),
        ];
        for (name, err) in cases {
            assert!(!is_transient(err.as_ref()), "{name}: {err:?}");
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
            retry!(policy, "test", {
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
        }
    }

    #[test]
    fn retries_until_success() {
        let (result, calls) = run(short(), 3, || backend_other(transport_status()));
        assert_eq!(result.unwrap(), 4);
        assert_eq!(calls, 4);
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
