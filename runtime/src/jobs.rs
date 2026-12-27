//! Joinable Lisp tasks. Only pending workers and live interpreter values
//! need external roots. Completed results are ordinary traced GC edges.
use crate::errors::{dlisp_take_thrown, dlisp_throw, dlisp_throw_sentinel, raise_message};
use crate::gc::{Root, dlisp_gc_malloc};
use crate::http_cancel;
use crate::value::{DlispValue, ValueType};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, Semaphore, SemaphorePermit};

type Ptr = *mut DlispValue;
pub mod parallel;
const MAX_TASKS: usize = 256;
static SLOTS: Semaphore = Semaphore::const_new(MAX_TASKS);

#[derive(Clone, Copy)]
enum State {
    Running(u64),
    Cancelling(u64),
    Done(usize),
    Failed(usize),
    Cancelled,
}

impl State {
    fn pending(self) -> bool {
        matches!(self, Self::Running(_) | Self::Cancelling(_))
    }

    fn name(self) -> &'static str {
        match self {
            Self::Running(_) => "running",
            Self::Cancelling(_) => "cancelling",
            Self::Done(_) => "ok",
            Self::Failed(_) => "error",
            Self::Cancelled => "cancelled",
        }
    }
}

// The result edge must remain traced. Waiters live in their own futures
// (which hold a Job root), not in heap allocations owned by this block.
struct JobData {
    state: Mutex<State>,
    completed: Condvar,
    ready: Notify,
}

#[derive(Clone)]
pub struct Job(Root);
impl Job {
    fn new(active: bool) -> Self {
        unsafe {
            let data = dlisp_gc_malloc(std::mem::size_of::<JobData>()).cast::<JobData>();
            data.write(JobData {
                state: Mutex::new(if active {
                    State::Running(http_cancel::scope_id())
                } else {
                    State::Cancelled
                }),
                completed: Condvar::new(),
                ready: Notify::new(),
            });
            let ptr = dlisp_gc_malloc(std::mem::size_of::<DlispValue>()).cast::<DlispValue>();
            ptr.write(DlispValue::new_opaque(ValueType::Task, data.cast()));
            Self(Root::new(ptr))
        }
    }

    /// # Safety
    /// The pointer must denote a live runtime value.
    pub unsafe fn from_ptr(p: Ptr) -> Result<Self, &'static str> {
        if p.is_null() || unsafe { (*p).type_ } != ValueType::Task {
            return Err("expected a task");
        }
        Ok(Self(unsafe { Root::new(p) }))
    }
    pub fn root(&self) -> Root {
        self.0.clone()
    }
    fn data(&self) -> &JobData {
        unsafe { &*(*self.0.ptr()).opaque_ptr().cast::<JobData>() }
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.data().state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn cancel(&self) -> bool {
        let mut state = self.state();
        if let State::Running(parent) = *state {
            *state = State::Cancelling(parent);
            true
        } else {
            false
        }
    }
    pub(crate) fn cancelled(&self) -> bool {
        matches!(*self.state(), State::Cancelling(_) | State::Cancelled)
    }
    // A cancelled parent must still drain its own cancelling children.
    // Do not mask cancellation when waiting on a peer or on oneself.
    pub fn check_wait(&self) -> Result<(), String> {
        if let State::Cancelling(parent) = *self.state()
            && parent != 0
            && parent == http_cancel::scope_id()
        {
            return Ok(());
        }
        http_cancel::check()
    }
    pub fn status(&self) -> &'static str {
        self.state().name()
    }
    pub fn poll(&self) -> Option<(&'static str, Ptr)> {
        let state = *self.state();
        match state {
            State::Running(_) | State::Cancelling(_) => None,
            State::Done(p) | State::Failed(p) => Some((state.name(), p as Ptr)),
            State::Cancelled => Some(("cancelled", crate::dlisp_make_nil())),
        }
    }

    pub async fn wait_async(&self, ms: Option<u64>) -> Result<(&'static str, Ptr), String> {
        let start = Instant::now();
        loop {
            let notified = self.data().ready.notified();
            if let Some(result) = self.poll() {
                return Ok(result);
            }
            let remaining = ms.map(|ms| Duration::from_millis(ms).saturating_sub(start.elapsed()));
            if remaining == Some(Duration::ZERO) {
                return Ok(("timeout", crate::dlisp_make_nil()));
            }
            self.check_wait()?;
            http_cancel::wait_for_change(notified, remaining).await?;
        }
    }

    fn wait_blocking(&self, remaining: Option<Duration>) {
        let pending = |state: &mut State| state.pending();
        let completed = &self.data().completed;
        // Recheck the predicate under the lock. Cancellation checks may
        // themselves lock this job and must run outside this section.
        match http_cancel::wait_interval(remaining) {
            Some(duration) => drop(completed.wait_timeout_while(self.state(), duration, pending)),
            None => drop(completed.wait_while(self.state(), pending)),
        }
    }
}

pub struct Worker {
    job: Job,
    slot: Option<SemaphorePermit<'static>>,
    scope: http_cancel::JobScope,
}

impl Worker {
    pub fn start(timeout: Option<u64>) -> Result<(Job, Option<Self>), &'static str> {
        let permit = if timeout == Some(0) {
            None
        } else {
            Some(SLOTS.try_acquire().map_err(|_| "task limit reached")?)
        };
        let Some(permit) = permit else {
            return Ok((Job::new(false), None));
        };
        let worker = Self::with_permit(permit, timeout, "dlisp.task");
        Ok((worker.job.clone(), Some(worker)))
    }

    fn with_permit(
        permit: SemaphorePermit<'static>,
        timeout: Option<u64>,
        name: &'static str,
    ) -> Self {
        let job = Job::new(true);
        let scope = http_cancel::JobScope::new(job.clone(), timeout, name);
        Self {
            job,
            slot: Some(permit),
            scope,
        }
    }

    fn finish(mut self, result: Result<Ptr, Ptr>) {
        let cancelled = self.scope.cancelled();
        let mut state = self.job.state();
        *state = match result {
            _ if cancelled || matches!(*state, State::Cancelling(_)) => State::Cancelled,
            Ok(v) => State::Done(v as usize),
            Err(e) => State::Failed(e as usize),
        };
        // Publish the span before a joiner can flush the process session.
        self.scope.record(state.name());
        // A successful join must already be able to reuse the worker slot.
        drop(self.slot.take());
    }
    /// # Safety
    /// The future must return live, traced runtime pointers.
    pub async unsafe fn run(self, work: impl Future<Output = Result<Ptr, Ptr>>) {
        if !self.scope.cancelled() {
            let result = self.scope.run(work).await;
            self.finish(result);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // A LocalSet or runtime can drop a queued task before it starts.
        let mut state = self.job.state();
        if state.pending() {
            *state = State::Cancelled;
            self.scope.record(state.name());
            drop(self.slot.take());
        }
        let cancelled = matches!(*state, State::Cancelled);
        drop(state);
        self.scope.finish(cancelled);
        self.job.data().completed.notify_all();
        self.job.data().ready.notify_waiters();
    }
}

pub fn timeout(ms: i64) -> Result<u64, &'static str> {
    u64::try_from(ms).map_err(|_| "expected non-negative timeout in milliseconds")
}

fn keyword(s: &str) -> Ptr {
    unsafe { crate::dlisp_make_keyword(crate::gc::gc_c_string(s).unwrap()) }
}

unsafe fn pair(tag: &str, value: Ptr) -> Ptr {
    let out = crate::dlisp_make_vector(2);
    unsafe {
        crate::dlisp_vector_push(out, keyword(tag));
        crate::dlisp_vector_push(out, value);
    }
    out
}

unsafe fn start(args: &[Ptr], limit: Option<u64>) -> Ptr {
    unsafe {
        let [func, rest @ ..] = args else {
            return raise_message("task requires a function");
        };
        if (**func).type_ != ValueType::Closure {
            return raise_message("task requires a function");
        }
        let (job, worker) = match Worker::start(limit) {
            Ok(x) => x,
            Err(e) => return raise_message(e),
        };
        let Some(worker) = worker else {
            return job.0.ptr();
        };
        let function = Root::new(*func);
        let inputs = Root::new(crate::lists::build_list(rest));
        let n = rest.len() as i64;
        tokio::task::spawn_blocking(move || {
            crate::gc::dlisp_gc_init();
            if !worker.scope.cancelled() {
                let result = worker.scope.sync(|| {
                    let value = crate::dlisp_call_closure(function.ptr(), inputs.ptr(), n);
                    if value == dlisp_throw_sentinel() {
                        Err(dlisp_take_thrown())
                    } else {
                        Ok(value)
                    }
                });
                worker.finish(result);
            }
        });
        job.0.ptr()
    }
}

pub(crate) unsafe fn dispatch(name: &str, args: &[Ptr]) -> Ptr {
    unsafe {
        let mut args = args;
        let mut ms = None;
        if name == "task-timeout" || (name == "join" && args.len() == 2) {
            let i = usize::from(name == "join");
            let Some(&v) = args.get(i) else {
                return raise_message("expected non-negative timeout in milliseconds");
            };
            if (*v).type_ != ValueType::Int {
                return raise_message("expected non-negative timeout in milliseconds");
            }
            ms = Some(match timeout((*v).payload.int_val) {
                Ok(t) => t,
                Err(e) => return raise_message(e),
            });
            args = if i == 0 { &args[1..] } else { &args[..1] };
        }
        if matches!(name, "task" | "task-timeout") {
            return start(args, ms);
        }
        let [ptr] = args else {
            return raise_message("expected one task");
        };
        if name == "task?" {
            return crate::dlisp_make_bool((**ptr).type_ == ValueType::Task);
        }
        let job = match Job::from_ptr(*ptr) {
            Ok(job) => job,
            Err(e) => return raise_message(e),
        };
        match name {
            "cancel" => return crate::dlisp_make_bool(job.cancel()),
            "task-status" => return keyword(job.status()),
            _ => {}
        }
        let start = Instant::now();
        loop {
            if let Some((tag, v)) = job.poll() {
                return if name == "join" {
                    pair(tag, v)
                } else {
                    match tag {
                        "ok" => v,
                        "error" => dlisp_throw(v),
                        _ => raise_message("task cancelled"),
                    }
                };
            }
            if ms.is_some_and(|m| start.elapsed() >= Duration::from_millis(m)) {
                return pair("timeout", crate::dlisp_make_nil());
            }
            if let Err(e) = job.check_wait() {
                return raise_message(&e);
            }
            job.wait_blocking(ms.map(|m| Duration::from_millis(m).saturating_sub(start.elapsed())));
        }
    }
}
