//! SQLite connections are shared by integer handle. Only owned, non-GC data
//! crosses into a blocking worker. One operation owns a connection through
//! validation, execution, and commit or rollback.
use crate::errors::{gc_string, raise_message};
use crate::http_cancel;
use crate::value::{DlispValue, ValueType};
use rusqlite::{
    Batch, Connection, OpenFlags, TransactionBehavior,
    fallible_iterator::FallibleIterator,
    hooks::{AuthAction, AuthContext, Authorization},
    limits::Limit,
    params_from_iter,
    types::{Value, ValueRef},
};
use std::{
    collections::{HashMap, HashSet},
    ffi::CStr,
    sync::{
        Arc, LazyLock, Mutex, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

type Ptr = *mut DlispValue;
type Result<T> = std::result::Result<T, String>;
const INVALID: &str = "db: invalid arguments";
const CLOSED: &str = "db: closed or unknown handle";
const LIMIT: &str = "db: result limit exceeded";
const BUSY: &str = "db: busy";
const MAX_BYTES: usize = 1_048_576;

static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(64);

struct Database {
    conn: Connection,
    // SQLite calls the authorizer during prepare and on automatic reprepare.
    // Permit transaction control only when issued by our transaction wrapper.
    hooks: Arc<Hooks>,
    _slot: tokio::sync::SemaphorePermit<'static>,
}

#[derive(Default)]
struct Hooks {
    user_sql: AtomicBool,
    ddl: AtomicBool,
}

#[derive(Default)]
struct Registry {
    next: i64,
    slots: HashMap<i64, Arc<Mutex<Database>>>,
}
static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);

fn sql_error(error: rusqlite::Error) -> String {
    use rusqlite::ErrorCode::*;
    if let Err(e) = http_cancel::check() {
        return e;
    }
    // Avoid copying the SQL, bound data or filesystem paths into exceptions.
    match error.sqlite_error_code() {
        Some(DatabaseBusy | DatabaseLocked) => BUSY,
        Some(ConstraintViolation) => "db: constraint violation",
        Some(CannotOpen) => "db: cannot open database",
        Some(ReadOnly) => "db: read only",
        Some(DiskFull | SystemIoFailure) => "db: storage error",
        Some(TooBig) => LIMIT,
        _ => "db: SQL error",
    }
    .into()
}

fn open(path: &str) -> Result<i64> {
    http_cancel::check()?;
    if path.is_empty() {
        return Err(INVALID.into());
    }
    let permit = SLOTS
        .try_acquire()
        .map_err(|_| "db: connection limit reached")?;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(path, flags).map_err(sql_error)?;
    conn.busy_timeout(Duration::from_millis(250))
        .map_err(sql_error)?;
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")
        .map_err(sql_error)?;
    conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_BYTES as i32)
        .map_err(sql_error)?;
    conn.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 65536)
        .map_err(sql_error)?;
    let hooks = Arc::new(Hooks::default());
    let active = hooks.clone();
    conn.authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Transaction { .. } if active.user_sql.load(Ordering::Relaxed) => {
            Authorization::Deny
        }
        AuthAction::Savepoint { .. }
        | AuthAction::Pragma { .. }
        | AuthAction::Attach { .. }
        | AuthAction::Detach { .. } => Authorization::Deny,
        AuthAction::CreateTable { .. }
        | AuthAction::CreateTempTable { .. }
        | AuthAction::CreateIndex { .. }
        | AuthAction::CreateTempIndex { .. }
        | AuthAction::CreateTrigger { .. }
        | AuthAction::CreateTempTrigger { .. }
        | AuthAction::CreateView { .. }
        | AuthAction::CreateTempView { .. }
        | AuthAction::CreateVtable { .. }
        | AuthAction::AlterTable { .. }
        | AuthAction::DropTable { .. }
        | AuthAction::DropTempTable { .. }
        | AuthAction::DropIndex { .. }
        | AuthAction::DropTempIndex { .. }
        | AuthAction::DropTrigger { .. }
        | AuthAction::DropTempTrigger { .. }
        | AuthAction::DropView { .. }
        | AuthAction::DropTempView { .. }
        | AuthAction::DropVtable { .. }
        | AuthAction::Reindex { .. }
        | AuthAction::Analyze { .. } => {
            active.ddl.store(true, Ordering::Relaxed);
            Authorization::Allow
        }
        _ => Authorization::Allow,
    }))
    .map_err(sql_error)?;
    let active = hooks.clone();
    conn.progress_handler(
        1000,
        Some(move || active.user_sql.load(Ordering::Relaxed) && http_cancel::check().is_err()),
    )
    .map_err(sql_error)?;
    http_cancel::check()?;
    let mut registry = REGISTRY.lock().unwrap();
    // Use negative, non-reusable IDs, distinct from socket handles.
    let id = registry
        .next
        .checked_sub(1)
        .ok_or("db: handles exhausted")?;
    registry.next = id;
    registry.slots.insert(
        id,
        Arc::new(Mutex::new(Database {
            conn,
            hooks,
            _slot: permit,
        })),
    );
    Ok(id)
}

struct Statement {
    sql: String,
    params: Vec<Value>,
}
enum Mode {
    Query,
    Execute,
    Transaction,
}
enum Command {
    Open(String),
    Close(i64),
    Run(i64, Mode, Vec<Statement>),
}
pub struct Request(Command);
pub struct Reply(Output);
enum Output {
    Number(i64),
    Closed,
    Rows(Vec<String>, Vec<Vec<Value>>),
    Batch(Vec<Output>),
}

struct Budget {
    rows: usize,
    cells: usize,
    bytes: usize,
}
impl Budget {
    fn charge(&mut self, n: usize) -> Result<()> {
        self.bytes = self.bytes.checked_sub(n).ok_or(LIMIT)?;
        Ok(())
    }
}

fn column_names(stmt: &rusqlite::Statement<'_>) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    stmt.column_names()
        .map(|name| {
            if !seen.insert(name) {
                return Err("db: duplicate column name".into());
            }
            Ok(name.to_owned())
        })
        .collect()
}

fn statement(
    conn: &Connection,
    hooks: &Hooks,
    mode: &Mode,
    input: Statement,
    budget: &mut Budget,
) -> Result<Output> {
    http_cancel::check()?;
    // Batch avoids recursively preparing an arbitrarily long SQL tail.
    hooks.ddl.store(false, Ordering::Relaxed);
    let mut batch = Batch::new(conn, &input.sql);
    let mut stmt = batch.next().map_err(sql_error)?.ok_or(INVALID)?;
    if batch.next().map_err(sql_error)?.is_some() {
        return Err("db: expected one statement".into());
    }
    if stmt.parameter_count() != input.params.len() {
        return Err("db: parameter count mismatch".into());
    }
    let params = params_from_iter(input.params);
    if stmt.column_count() == 0 {
        if matches!(mode, Mode::Query) {
            return Err("db-query: expected a read-only query".into());
        }
        let before = conn.total_changes();
        let n = stmt.execute(params).map_err(sql_error)?;
        // SQLite may retain the last DML count for DDL. A cascading
        // DROP changes total_changes, while a no-op IF EXISTS may never
        // reach the DDL authorizer. Check both signals.
        let changed = !hooks.ddl.load(Ordering::Relaxed) && conn.total_changes() != before;
        return Ok(Output::Number(if changed { n as i64 } else { 0 }));
    }
    if matches!(mode, Mode::Execute) {
        return Err("db-execute: statement returns rows".into());
    }
    if matches!(mode, Mode::Query) && !stmt.readonly() {
        return Err("db-query: expected a read-only query".into());
    }
    let mut names = column_names(&stmt)?;
    let mut rows = stmt.query(params).map_err(sql_error)?;
    let mut result = Vec::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        http_cancel::check()?;
        if result.is_empty() {
            // SQLite can refresh SELECT * metadata on the first step.
            names = column_names(row.as_ref())?;
        }
        budget.rows = budget.rows.checked_sub(1).ok_or(LIMIT)?;
        budget.cells = budget.cells.checked_sub(names.len()).ok_or(LIMIT)?;
        let mut fields = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            budget.charge(name.len())?;
            let value = match row.get_ref(i).map_err(sql_error)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(x) => Value::Integer(x),
                ValueRef::Real(x) => Value::Real(x),
                ValueRef::Text(s) => {
                    budget.charge(s.len())?;
                    Value::Text(
                        crate::services::decode(s.to_vec()).map_err(|_| "db: invalid text")?,
                    )
                }
                ValueRef::Blob(b) => {
                    budget.charge(b.len())?;
                    Value::Blob(b.to_vec())
                }
            };
            fields.push(value);
        }
        result.push(fields);
    }
    Ok(Output::Rows(names, result))
}

impl Database {
    fn run(&mut self, mode: Mode, inputs: Vec<Statement>) -> Result<Output> {
        let behavior = if matches!(mode, Mode::Query) {
            TransactionBehavior::Deferred
        } else {
            TransactionBehavior::Immediate
        };
        let tx = self
            .conn
            .transaction_with_behavior(behavior)
            .map_err(sql_error)?;
        let mut budget = Budget {
            rows: 10_000,
            cells: 65_536,
            bytes: MAX_BYTES,
        };
        self.hooks.user_sql.store(true, Ordering::Relaxed);
        let outputs = inputs
            .into_iter()
            .map(|stmt| statement(&tx, &self.hooks, &mode, stmt, &mut budget))
            .collect::<Result<Vec<_>>>();
        self.hooks.user_sql.store(false, Ordering::Relaxed);
        let mut outputs = outputs?;
        http_cancel::check()?;
        tx.commit().map_err(sql_error)?;
        Ok(if matches!(mode, Mode::Transaction) {
            Output::Batch(outputs)
        } else {
            outputs.pop().unwrap()
        })
    }
}

impl Request {
    pub fn run(self) -> Result<Reply> {
        let (id, mode, inputs) = match self.0 {
            Command::Open(path) => return open(&path).map(|id| Reply(Output::Number(id))),
            Command::Close(id) => {
                // Revoke immediately. An operation already admitted keeps the
                // connection and its capacity permit alive until it finishes.
                let slot = REGISTRY.lock().unwrap().slots.remove(&id).ok_or(CLOSED)?;
                drop(slot);
                return Ok(Reply(Output::Closed));
            }
            Command::Run(id, mode, inputs) => (id, mode, inputs),
        };
        let start = Instant::now();
        loop {
            http_cancel::check()?;
            let registry = REGISTRY.lock().unwrap();
            let slot = registry.slots.get(&id).cloned().ok_or(CLOSED)?;
            // Never wait under the registry lock. Restart lookup on a busy
            // connection so that queued operations observe a concurrent close.
            match slot.try_lock() {
                Ok(mut db) => {
                    drop(registry);
                    return db.run(mode, inputs).map(Reply);
                }
                Err(TryLockError::Poisoned(_)) => return Err("db: connection unavailable".into()),
                Err(TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(2) => (),
                Err(_) => return Err(BUSY.into()),
            }
            drop(registry);
            drop(slot);
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

mod values;
pub(crate) use values::dispatch;
pub use values::parse;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_revokes_a_busy_handle_and_open_reserves_capacity_before_creating_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.db");
        let mut ids: Vec<_> = (0..64).map(|_| open(":memory:").unwrap()).collect();
        let id = ids.pop().unwrap();
        let slot = REGISTRY.lock().unwrap().slots[&id].clone();
        let guard = slot.lock().unwrap();
        let close = Request(Command::Close(id)).run();
        assert!(close.is_ok(), "{:?}", close.err());
        assert!(!REGISTRY.lock().unwrap().slots.contains_key(&id));
        assert!(open(path.to_str().unwrap()).is_err());
        assert!(!path.exists());
        drop(guard);
        drop(slot);
        ids.push(open(path.to_str().unwrap()).unwrap());
        for id in ids {
            Request(Command::Close(id)).run().unwrap();
        }
    }
}
