//! Thread pool and the [`Executor`] abstraction.

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use crate::job::{JobFn, JobPriority};
use crate::queue::{DeterministicScheduler, PriorityQueue};
use crate::{Error, Result};

/// Common interface over deterministic and parallel execution.
pub trait Executor {
    /// Queues a job.
    fn execute(&self, priority: JobPriority, job: JobFn) -> Result<()>;

    /// Blocks until all queued work has finished (the deterministic executor
    /// runs the work on the calling thread here).
    fn wait_idle(&self);

    /// Number of concurrent workers (1 for deterministic).
    fn parallelism(&self) -> usize;

    /// Number of jobs that panicked so far.
    fn panicked_jobs(&self) -> usize;

    /// Runs `f` over `0..len` split into chunks of `chunk` items. The default
    /// implementation is sequential and in order.
    fn parallel_for(
        &self,
        len: usize,
        chunk: usize,
        f: &(dyn Fn(Range<usize>) + Sync),
    ) -> Result<()> {
        parallel_for_chunks(1, len, chunk, f)
    }
}

/// Scoped chunked parallel loop using up to `workers` threads.
pub fn parallel_for_chunks(
    workers: usize,
    len: usize,
    chunk: usize,
    f: &(dyn Fn(Range<usize>) + Sync),
) -> Result<()> {
    if chunk == 0 {
        return Err(Error::InvalidConfig("chunk size must be non-zero"));
    }
    if workers == 0 {
        return Err(Error::InvalidConfig("worker count must be non-zero"));
    }
    let chunks = len.div_ceil(chunk);
    if chunks == 0 {
        return Ok(());
    }
    let threads = workers.min(chunks);
    if threads == 1 {
        for i in 0..chunks {
            let start = i * chunk;
            f(start..start.saturating_add(chunk).min(len));
        }
        return Ok(());
    }
    let next = AtomicUsize::new(0);
    thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= chunks {
                        break;
                    }
                    let start = i * chunk;
                    f(start..start.saturating_add(chunk).min(len));
                }
            });
        }
    });
    Ok(())
}

/// Executor that runs everything on the calling thread in deterministic order.
#[derive(Default)]
pub struct DeterministicExecutor {
    sched: Mutex<DeterministicScheduler>,
}

impl DeterministicExecutor {
    /// Creates an empty executor.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, DeterministicScheduler> {
        self.sched.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hash of the executed job order.
    pub fn order_hash(&self) -> u32 {
        self.lock().order_hash()
    }

    /// Number of jobs executed so far.
    pub fn executed_count(&self) -> usize {
        self.lock().executed().len()
    }
}

impl Executor for DeterministicExecutor {
    fn execute(&self, priority: JobPriority, job: JobFn) -> Result<()> {
        self.lock().submit_boxed(priority, "exec", &[], job).map(|_| ())
    }

    fn wait_idle(&self) {
        loop {
            let next = self.lock().pop_runnable();
            let Some(r) = next else { break };
            if let Some(j) = r.job {
                j();
            }
            self.lock().finish(r.id);
        }
    }

    fn parallelism(&self) -> usize {
        1
    }

    fn panicked_jobs(&self) -> usize {
        0
    }
}

struct State {
    queue: PriorityQueue<JobFn>,
    active: usize,
    shutdown: bool,
    panicked: usize,
}

struct Shared {
    state: Mutex<State>,
    work: Condvar,
    idle: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn worker_loop(shared: Arc<Shared>) {
    loop {
        let job = {
            let mut st = shared.lock();
            loop {
                if let Some(j) = st.queue.pop() {
                    st.active += 1;
                    break Some(j);
                }
                if st.shutdown {
                    break None;
                }
                st = shared.work.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(job) = job else { return };
        let ok = catch_unwind(AssertUnwindSafe(job)).is_ok();
        let mut st = shared.lock();
        st.active -= 1;
        if !ok {
            st.panicked += 1;
        }
        if st.active == 0 && st.queue.is_empty() {
            shared.idle.notify_all();
        }
    }
}

/// A fixed-size worker thread pool with a priority queue.
pub struct ThreadPool {
    shared: Arc<Shared>,
    handles: Vec<JoinHandle<()>>,
    workers: usize,
}

impl ThreadPool {
    /// Spawns a pool with `workers` threads.
    pub fn new(workers: usize) -> Result<Self> {
        if workers == 0 {
            return Err(Error::InvalidConfig("worker count must be non-zero"));
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: PriorityQueue::new(),
                active: 0,
                shutdown: false,
                panicked: 0,
            }),
            work: Condvar::new(),
            idle: Condvar::new(),
        });
        let mut pool = ThreadPool {
            shared,
            handles: Vec::new(),
            workers,
        };
        for i in 0..workers {
            let s = Arc::clone(&pool.shared);
            match thread::Builder::new()
                .name(format!("sc-jobs-{i}"))
                .spawn(move || worker_loop(s))
            {
                Ok(h) => pool.handles.push(h),
                Err(_) => {
                    pool.shutdown();
                    return Err(Error::SpawnFailed);
                }
            }
        }
        Ok(pool)
    }

    /// Number of worker threads.
    pub fn workers(&self) -> usize {
        self.workers
    }

    /// Number of jobs waiting in the queue.
    pub fn queued(&self) -> usize {
        self.shared.lock().queue.len()
    }

    /// Finishes all queued work, then stops and joins the workers. Idempotent.
    pub fn shutdown(&mut self) {
        {
            let mut st = self.shared.lock();
            st.shutdown = true;
        }
        self.shared.work.notify_all();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

impl Executor for ThreadPool {
    fn execute(&self, priority: JobPriority, job: JobFn) -> Result<()> {
        {
            let mut st = self.shared.lock();
            if st.shutdown {
                return Err(Error::PoolShutdown);
            }
            st.queue.push(priority, job);
        }
        self.shared.work.notify_one();
        Ok(())
    }

    fn wait_idle(&self) {
        let mut st = self.shared.lock();
        while !(st.queue.is_empty() && st.active == 0) {
            st = self.shared.idle.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn parallelism(&self) -> usize {
        self.workers
    }

    fn panicked_jobs(&self) -> usize {
        self.shared.lock().panicked
    }

    fn parallel_for(
        &self,
        len: usize,
        chunk: usize,
        f: &(dyn Fn(Range<usize>) + Sync),
    ) -> Result<()> {
        parallel_for_chunks(self.workers, len, chunk, f)
    }
}

impl Drop for ThreadPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn pool_zero_workers_rejected() {
        assert!(matches!(
            ThreadPool::new(0),
            Err(Error::InvalidConfig(_))
        ));
    }

    #[test]
    fn pool_runs_all_jobs() {
        let pool = ThreadPool::new(4).unwrap();
        let counter = Arc::new(AtomicUsize::new(0));
        for _ in 0..100 {
            let c = Arc::clone(&counter);
            pool.execute(
                JobPriority::Normal,
                Box::new(move || {
                    c.fetch_add(1, Ordering::SeqCst);
                }),
            )
            .unwrap();
        }
        pool.wait_idle();
        assert_eq!(counter.load(Ordering::SeqCst), 100);
        assert_eq!(pool.workers(), 4);
        assert_eq!(pool.parallelism(), 4);
        assert_eq!(pool.queued(), 0);
    }

    #[test]
    fn pool_wait_idle_empty() {
        let pool = ThreadPool::new(2).unwrap();
        pool.wait_idle();
    }

    #[test]
    fn pool_shutdown_rejects_new_jobs() {
        let mut pool = ThreadPool::new(2).unwrap();
        pool.shutdown();
        let r = pool.execute(JobPriority::Normal, Box::new(|| {}));
        assert_eq!(r, Err(Error::PoolShutdown));
        pool.shutdown();
    }

    #[test]
    fn pool_shutdown_drains_queue() {
        let mut pool = ThreadPool::new(1).unwrap();
        let counter = Arc::new(AtomicUsize::new(0));
        for _ in 0..20 {
            let c = Arc::clone(&counter);
            pool.execute(
                JobPriority::Low,
                Box::new(move || {
                    c.fetch_add(1, Ordering::SeqCst);
                }),
            )
            .unwrap();
        }
        pool.shutdown();
        assert_eq!(counter.load(Ordering::SeqCst), 20);
    }

    #[test]
    fn pool_survives_panics() {
        let pool = ThreadPool::new(2).unwrap();
        pool.execute(JobPriority::Normal, Box::new(|| panic!("boom")))
            .unwrap();
        pool.wait_idle();
        assert_eq!(pool.panicked_jobs(), 1);
        let flag = Arc::new(AtomicUsize::new(0));
        let f2 = Arc::clone(&flag);
        pool.execute(
            JobPriority::Normal,
            Box::new(move || {
                f2.store(7, Ordering::SeqCst);
            }),
        )
        .unwrap();
        pool.wait_idle();
        assert_eq!(flag.load(Ordering::SeqCst), 7);
    }

    #[test]
    fn pool_drop_joins() {
        let counter = Arc::new(AtomicUsize::new(0));
        {
            let pool = ThreadPool::new(2).unwrap();
            for _ in 0..10 {
                let c = Arc::clone(&counter);
                pool.execute(
                    JobPriority::High,
                    Box::new(move || {
                        c.fetch_add(1, Ordering::SeqCst);
                    }),
                )
                .unwrap();
            }
        }
        assert_eq!(counter.load(Ordering::SeqCst), 10);
    }

    #[test]
    fn pool_single_worker_priority_order() {
        let pool = ThreadPool::new(1).unwrap();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let g = Arc::clone(&gate);
        pool.execute(
            JobPriority::Critical,
            Box::new(move || {
                let mut open = g.0.lock().unwrap();
                while !*open {
                    open = g.1.wait(open).unwrap();
                }
            }),
        )
        .unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        for (p, v) in [
            (JobPriority::Low, 3),
            (JobPriority::Critical, 0),
            (JobPriority::Normal, 2),
            (JobPriority::High, 1),
        ] {
            let l = Arc::clone(&log);
            pool.execute(p, Box::new(move || l.lock().unwrap().push(v)))
                .unwrap();
        }
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        pool.wait_idle();
        assert_eq!(*log.lock().unwrap(), vec![0, 1, 2, 3]);
    }

    #[test]
    fn parallel_for_covers_everything() {
        let pool = ThreadPool::new(4).unwrap();
        let total = AtomicUsize::new(0);
        let calls = AtomicUsize::new(0);
        pool.parallel_for(1003, 100, &|r: Range<usize>| {
            total.fetch_add(r.len(), Ordering::SeqCst);
            calls.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        assert_eq!(total.load(Ordering::SeqCst), 1003);
        assert_eq!(calls.load(Ordering::SeqCst), 11);
    }

    #[test]
    fn parallel_for_sum_of_values() {
        let data: Vec<usize> = (0..500).collect();
        let sum = AtomicUsize::new(0);
        parallel_for_chunks(3, data.len(), 7, &|r: Range<usize>| {
            let s: usize = data[r].iter().sum();
            sum.fetch_add(s, Ordering::SeqCst);
        })
        .unwrap();
        assert_eq!(sum.load(Ordering::SeqCst), 499 * 500 / 2);
    }

    #[test]
    fn parallel_for_empty_and_errors() {
        let hit = AtomicUsize::new(0);
        parallel_for_chunks(2, 0, 4, &|_| {
            hit.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        assert_eq!(hit.load(Ordering::SeqCst), 0);
        assert!(parallel_for_chunks(2, 10, 0, &|_| {}).is_err());
        assert!(parallel_for_chunks(0, 10, 1, &|_| {}).is_err());
    }

    #[test]
    fn parallel_for_huge_chunk() {
        let total = AtomicUsize::new(0);
        parallel_for_chunks(2, 10, usize::MAX, &|r: Range<usize>| {
            total.fetch_add(r.len(), Ordering::SeqCst);
        })
        .unwrap();
        assert_eq!(total.load(Ordering::SeqCst), 10);
    }

    #[test]
    fn deterministic_executor_order() {
        let ex = DeterministicExecutor::new();
        let log = Arc::new(Mutex::new(Vec::new()));
        for (p, v) in [
            (JobPriority::Low, 2),
            (JobPriority::Critical, 0),
            (JobPriority::Normal, 1),
        ] {
            let l = Arc::clone(&log);
            ex.execute(p, Box::new(move || l.lock().unwrap().push(v)))
                .unwrap();
        }
        ex.wait_idle();
        assert_eq!(*log.lock().unwrap(), vec![0, 1, 2]);
        assert_eq!(ex.executed_count(), 3);
        assert_eq!(ex.parallelism(), 1);
        assert_eq!(ex.panicked_jobs(), 0);
    }

    #[test]
    fn deterministic_executor_hash_reproducible() {
        let run = || {
            let ex = DeterministicExecutor::new();
            for p in [JobPriority::Low, JobPriority::High, JobPriority::Normal] {
                ex.execute(p, Box::new(|| {})).unwrap();
            }
            ex.wait_idle();
            ex.order_hash()
        };
        assert_eq!(run(), run());
    }

    #[test]
    fn deterministic_executor_parallel_for_in_order() {
        let ex = DeterministicExecutor::new();
        let seen = Mutex::new(Vec::new());
        ex.parallel_for(10, 4, &|r: Range<usize>| seen.lock().unwrap().push(r))
            .unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![0..4, 4..8, 8..10]);
    }

    #[test]
    fn executor_is_object_safe() {
        let ex: Box<dyn Executor> = Box::new(DeterministicExecutor::new());
        ex.execute(JobPriority::Normal, Box::new(|| {})).unwrap();
        ex.wait_idle();
    }
}
