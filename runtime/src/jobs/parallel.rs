//! A bounded, dynamically scheduled map. Both execution paths reserve all
//! lanes before invoking user code and use ordinary task cancellation scopes.
use super::{
    Job, MAX_TASKS, Ptr, Root, ValueType, Worker, dlisp_take_thrown, dlisp_throw,
    dlisp_throw_sentinel, http_cancel, raise_message,
};
use crate::http_cancel::native_try;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

pub const USAGE: &str = "pmap requires a parallelism, a function and a list, vector or nil";
pub const LIMIT: &str = "pmap parallelism must be an integer from 1 to 256";

pub struct Group {
    jobs: Vec<Job>,
    next: AtomicUsize,
    len: usize,
}

impl Group {
    pub fn reserve(limit: i64, len: usize) -> Result<(Self, Vec<Worker>), &'static str> {
        if !(1..=MAX_TASKS as i64).contains(&limit) {
            return Err(LIMIT);
        }
        // Competing batches must not each grab a partial reservation
        // and then both fail despite there being room for one of them.
        let count = len.min(limit as usize);
        let mut permits = super::SLOTS
            .try_acquire_many(count as u32)
            .map_err(|_| "task limit reached")?;
        let mut jobs = Vec::with_capacity(count);
        let mut workers = Vec::with_capacity(count);
        for _ in 0..count {
            let worker = Worker::with_permit(permits.split(1).unwrap(), None, "dlisp.pmap.worker");
            jobs.push(worker.job.clone());
            workers.push(worker);
        }
        Ok((
            Self {
                jobs,
                next: AtomicUsize::new(0),
                len,
            },
            workers,
        ))
    }

    pub fn claim(&self) -> Option<usize> {
        if http_cancel::check().is_err() {
            return None;
        }
        let i = self.next.fetch_add(1, Ordering::Relaxed);
        (i < self.len).then_some(i)
    }

    // Publish the first failure before calling this so secondary errors
    // from interrupted peers cannot overwrite the original exception.
    pub fn cancel(&self) {
        // The first failing lane also receives group cancellation. Preserve
        // its error in telemetry without changing cancellation or job state.
        http_cancel::mark_worker_failure();
        self.next.store(self.len, Ordering::Relaxed);
        for job in &self.jobs {
            job.cancel();
        }
    }
}

struct Batch {
    group: Group,
    function: Root,
    // Rust's item addresses aren't traced. Pin the entire source for as
    // long as a worker can use them, including while queued in Tokio.
    _source: Root,
    items: Vec<usize>,
    output: Vec<OnceLock<Root>>,
    failure: OnceLock<Root>,
}

impl Batch {
    fn run(&self, worker: Worker) {
        crate::gc::dlisp_gc_init();
        worker.scope.sync(|| unsafe {
            while let Some(i) = self.group.claim() {
                let item = self.items[i] as Ptr;
                let value = crate::higher_order::call_callback(self.function.ptr(), &[item]);
                if value == dlisp_throw_sentinel() {
                    if self.failure.set(Root::new(dlisp_take_thrown())).is_ok() {
                        self.group.cancel();
                    }
                    break;
                }
                let _ = self.output[i].set(Root::new(value));
            }
        });
        worker.finish(Ok(crate::dlisp_make_nil()));
    }
}

pub(crate) unsafe fn map(args: &[Ptr]) -> Ptr {
    unsafe {
        let &[limit, f, coll] = args else {
            return raise_message(USAGE);
        };
        if (*limit).type_ != ValueType::Int {
            return raise_message(LIMIT);
        }
        if (*f).type_ != ValueType::Closure {
            return raise_message(USAGE);
        }
        let Some(items) = native_try!(crate::lists::collect_sequence(coll)) else {
            return raise_message(USAGE);
        };
        let (group, workers) = native_try!(Group::reserve((*limit).payload.int_val, items.len()));
        if items.is_empty() {
            return coll;
        }
        let batch = Arc::new(Batch {
            group,
            function: Root::new(f),
            _source: Root::new(coll),
            output: (0..items.len()).map(|_| OnceLock::new()).collect(),
            items: items.into_iter().map(|p| p as usize).collect(),
            failure: OnceLock::new(),
        });
        // Wait for all workers to release their task slots, even on error.
        let (done, drained) = mpsc::channel::<()>();
        for worker in workers {
            let batch = batch.clone();
            let done = done.clone();
            tokio::task::spawn_blocking(move || {
                batch.run(worker);
                drop(done);
            });
        }
        drop(done);
        let _ = drained.recv();
        native_try!(http_cancel::check());
        if let Some(error) = batch.failure.get() {
            return dlisp_throw(error.ptr());
        }
        let Some(values) = batch
            .output
            .iter()
            .map(|slot| slot.get().map(Root::ptr))
            .collect::<Option<Vec<_>>>()
        else {
            return raise_message("pmap worker stopped");
        };
        crate::higher_order::build_collection((*coll).type_ == ValueType::Vector, &values)
    }
}
