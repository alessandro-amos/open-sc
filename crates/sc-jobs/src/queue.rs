//! Priority queue and the deterministic single-threaded scheduler.

use std::collections::{BTreeMap, BTreeSet};

use sc_kernel::hash::{FNV1_32_INIT, fnv1};

use crate::job::{JobDescriptor, JobFn, JobId, JobPriority, JobState};
use crate::{Error, Result};

/// A stable priority queue: ordered by priority, then FIFO.
#[derive(Debug)]
pub struct PriorityQueue<T> {
    map: BTreeMap<(JobPriority, u64), T>,
    seq: u64,
}

impl<T> Default for PriorityQueue<T> {
    fn default() -> Self {
        Self {
            map: BTreeMap::new(),
            seq: 0,
        }
    }
}

impl<T> PriorityQueue<T> {
    /// Creates an empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Pushes an item.
    pub fn push(&mut self, priority: JobPriority, item: T) {
        let s = self.seq;
        self.seq = self.seq.wrapping_add(1);
        self.map.insert((priority, s), item);
    }

    /// Pops the most urgent, oldest item.
    pub fn pop(&mut self) -> Option<T> {
        self.map.pop_first().map(|(_, v)| v)
    }

    /// Priority of the next item.
    pub fn peek_priority(&self) -> Option<JobPriority> {
        self.map.keys().next().map(|k| k.0)
    }

    /// Number of queued items.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// True if empty.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Removes all items.
    pub fn clear(&mut self) {
        self.map.clear();
    }
}

struct Entry {
    priority: JobPriority,
    name: String,
    job: Option<JobFn>,
    unmet: usize,
    state: JobState,
    released: bool,
}

/// A job handed out by [`DeterministicScheduler::pop_runnable`].
pub struct Runnable {
    /// The job id; pass to [`DeterministicScheduler::finish`] afterwards.
    pub id: JobId,
    /// The work (absent only if already taken).
    pub job: Option<JobFn>,
}

/// Single-threaded scheduler with exactly reproducible execution order:
/// priority first, then submission order, honoring dependencies.
#[derive(Default)]
pub struct DeterministicScheduler {
    next_id: u32,
    entries: BTreeMap<JobId, Entry>,
    dependents: BTreeMap<JobId, Vec<JobId>>,
    ready: PriorityQueue<JobId>,
    executed: Vec<JobId>,
    capacity: Option<usize>,
    live: usize,
}

impl DeterministicScheduler {
    /// Creates an unbounded scheduler.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a scheduler allowing at most `capacity` unfinished jobs.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: Some(capacity),
            ..Self::default()
        }
    }

    /// Submits an independent job.
    pub fn submit(
        &mut self,
        priority: JobPriority,
        name: &str,
        job: impl FnOnce() + Send + 'static,
    ) -> Result<JobId> {
        self.submit_boxed(priority, name, &[], Box::new(job))
    }

    /// Submits a job that runs after all `deps` have been processed.
    pub fn submit_after(
        &mut self,
        priority: JobPriority,
        name: &str,
        deps: &[JobId],
        job: impl FnOnce() + Send + 'static,
    ) -> Result<JobId> {
        self.submit_boxed(priority, name, deps, Box::new(job))
    }

    /// Boxed variant of [`Self::submit_after`].
    pub fn submit_boxed(
        &mut self,
        priority: JobPriority,
        name: &str,
        deps: &[JobId],
        job: JobFn,
    ) -> Result<JobId> {
        if let Some(cap) = self.capacity
            && self.live >= cap
        {
            return Err(Error::CapacityExhausted { capacity: cap });
        }
        let mut unique = BTreeSet::new();
        for d in deps {
            if !self.entries.contains_key(d) {
                return Err(Error::UnknownJob(*d));
            }
            unique.insert(*d);
        }
        let id = JobId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(Error::CapacityExhausted {
                capacity: u32::MAX as usize,
            })?;
        let mut unmet = 0;
        for d in &unique {
            let released = self.entries.get(d).is_some_and(|e| e.released);
            if !released {
                unmet += 1;
                self.dependents.entry(*d).or_default().push(id);
            }
        }
        let state = if unmet == 0 {
            JobState::Ready
        } else {
            JobState::Pending
        };
        self.entries.insert(
            id,
            Entry {
                priority,
                name: name.to_string(),
                job: Some(job),
                unmet,
                state,
                released: false,
            },
        );
        self.live += 1;
        if unmet == 0 {
            self.ready.push(priority, id);
        }
        Ok(id)
    }

    fn release(&mut self, id: JobId) {
        if let Some(e) = self.entries.get_mut(&id) {
            if e.released {
                return;
            }
            e.released = true;
            self.live = self.live.saturating_sub(1);
        }
        let deps = self.dependents.remove(&id).unwrap_or_default();
        for d in deps {
            if let Some(e) = self.entries.get_mut(&d) {
                e.unmet = e.unmet.saturating_sub(1);
                if e.unmet == 0 && !e.released {
                    if e.state == JobState::Pending {
                        e.state = JobState::Ready;
                    }
                    let p = e.priority;
                    self.ready.push(p, d);
                }
            }
        }
    }

    /// Takes the next runnable job and marks it `Running`. Cancelled jobs are
    /// skipped (releasing their dependents).
    pub fn pop_runnable(&mut self) -> Option<Runnable> {
        loop {
            let id = self.ready.pop()?;
            let e = self.entries.get_mut(&id)?;
            if e.state == JobState::Cancelled {
                self.release(id);
                continue;
            }
            e.state = JobState::Running;
            let job = e.job.take();
            return Some(Runnable { id, job });
        }
    }

    /// Marks a running job completed and releases its dependents.
    pub fn finish(&mut self, id: JobId) {
        if let Some(e) = self.entries.get_mut(&id) {
            if e.state != JobState::Running {
                return;
            }
            e.state = JobState::Completed;
        } else {
            return;
        }
        self.executed.push(id);
        self.release(id);
    }

    /// Runs the next job; returns its id.
    pub fn run_next(&mut self) -> Option<JobId> {
        let r = self.pop_runnable()?;
        if let Some(j) = r.job {
            j();
        }
        self.finish(r.id);
        Some(r.id)
    }

    /// Runs until no job is runnable; returns the number executed.
    pub fn run_all(&mut self) -> usize {
        let mut n = 0;
        while self.run_next().is_some() {
            n += 1;
        }
        n
    }

    /// Cancels a job that has not started. Returns whether it was cancelled.
    pub fn cancel(&mut self, id: JobId) -> Result<bool> {
        let e = self.entries.get_mut(&id).ok_or(Error::UnknownJob(id))?;
        if matches!(e.state, JobState::Pending | JobState::Ready) {
            e.state = JobState::Cancelled;
            e.job = None;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// State of a job.
    pub fn state(&self, id: JobId) -> Option<JobState> {
        self.entries.get(&id).map(|e| e.state)
    }

    /// Descriptor of a job.
    pub fn descriptor(&self, id: JobId) -> Option<JobDescriptor> {
        self.entries.get(&id).map(|e| JobDescriptor {
            id,
            name: e.name.clone(),
            priority: e.priority,
            state: e.state,
        })
    }

    /// Ids in the order they were executed.
    pub fn executed(&self) -> &[JobId] {
        &self.executed
    }

    /// FNV-1 hash of the execution order, for parity checks.
    pub fn order_hash(&self) -> u32 {
        let mut bytes = Vec::with_capacity(self.executed.len() * 4);
        for id in &self.executed {
            bytes.extend_from_slice(&id.0.to_le_bytes());
        }
        fnv1(&bytes, FNV1_32_INIT)
    }

    /// Number of jobs not yet finished or released.
    pub fn pending_count(&self) -> usize {
        self.live
    }

    /// True when no unfinished jobs remain.
    pub fn is_idle(&self) -> bool {
        self.live == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type Log = Arc<Mutex<Vec<u32>>>;

    fn log() -> Log {
        Arc::new(Mutex::new(Vec::new()))
    }

    fn pusher(l: &Log, v: u32) -> impl FnOnce() + Send + 'static + use<> {
        let l = Arc::clone(l);
        move || l.lock().unwrap().push(v)
    }

    #[test]
    fn pq_orders_by_priority_then_fifo() {
        let mut q = PriorityQueue::new();
        q.push(JobPriority::Low, 1);
        q.push(JobPriority::Critical, 2);
        q.push(JobPriority::Low, 3);
        q.push(JobPriority::Critical, 4);
        assert_eq!(q.len(), 4);
        assert_eq!(q.peek_priority(), Some(JobPriority::Critical));
        let mut out = Vec::new();
        while let Some(x) = q.pop() {
            out.push(x);
        }
        assert_eq!(out, vec![2, 4, 1, 3]);
        assert!(q.is_empty());
        assert_eq!(q.peek_priority(), None);
    }

    #[test]
    fn pq_clear() {
        let mut q = PriorityQueue::new();
        q.push(JobPriority::Normal, 1);
        q.clear();
        assert!(q.pop().is_none());
    }

    #[test]
    fn scheduler_priority_order() {
        let mut s = DeterministicScheduler::new();
        let l = log();
        s.submit(JobPriority::Low, "a", pusher(&l, 0)).unwrap();
        s.submit(JobPriority::Normal, "b", pusher(&l, 1)).unwrap();
        s.submit(JobPriority::Critical, "c", pusher(&l, 2)).unwrap();
        assert_eq!(s.run_all(), 3);
        assert_eq!(*l.lock().unwrap(), vec![2, 1, 0]);
        assert_eq!(s.executed(), &[JobId(2), JobId(1), JobId(0)]);
        assert!(s.is_idle());
    }

    #[test]
    fn scheduler_fifo_same_priority() {
        let mut s = DeterministicScheduler::new();
        let l = log();
        for i in 0..5 {
            s.submit(JobPriority::Normal, "j", pusher(&l, i)).unwrap();
        }
        s.run_all();
        assert_eq!(*l.lock().unwrap(), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn scheduler_dependencies() {
        let mut s = DeterministicScheduler::new();
        let l = log();
        let a = s.submit(JobPriority::Low, "a", pusher(&l, 0)).unwrap();
        let b = s
            .submit_after(JobPriority::Critical, "b", &[a], pusher(&l, 1))
            .unwrap();
        assert_eq!(s.state(b), Some(JobState::Pending));
        s.submit(JobPriority::Normal, "c", pusher(&l, 2)).unwrap();
        s.run_all();
        assert_eq!(*l.lock().unwrap(), vec![2, 0, 1]);
        assert_eq!(s.state(b), Some(JobState::Completed));
    }

    #[test]
    fn scheduler_dependency_on_completed() {
        let mut s = DeterministicScheduler::new();
        let l = log();
        let a = s.submit(JobPriority::Normal, "a", pusher(&l, 0)).unwrap();
        s.run_all();
        let b = s
            .submit_after(JobPriority::Normal, "b", &[a, a], pusher(&l, 1))
            .unwrap();
        assert_eq!(s.state(b), Some(JobState::Ready));
        s.run_all();
        assert_eq!(*l.lock().unwrap(), vec![0, 1]);
    }

    #[test]
    fn scheduler_unknown_dep() {
        let mut s = DeterministicScheduler::new();
        let r = s.submit_after(JobPriority::Normal, "x", &[JobId(9)], || {});
        assert_eq!(r.err(), Some(Error::UnknownJob(JobId(9))));
    }

    #[test]
    fn scheduler_capacity() {
        let mut s = DeterministicScheduler::with_capacity(2);
        s.submit(JobPriority::Normal, "a", || {}).unwrap();
        s.submit(JobPriority::Normal, "b", || {}).unwrap();
        let r = s.submit(JobPriority::Normal, "c", || {});
        assert_eq!(r.err(), Some(Error::CapacityExhausted { capacity: 2 }));
        s.run_next();
        assert!(s.submit(JobPriority::Normal, "d", || {}).is_ok());
    }

    #[test]
    fn scheduler_cancel() {
        let mut s = DeterministicScheduler::new();
        let l = log();
        let a = s.submit(JobPriority::Normal, "a", pusher(&l, 0)).unwrap();
        let b = s
            .submit_after(JobPriority::Normal, "b", &[a], pusher(&l, 1))
            .unwrap();
        assert_eq!(s.cancel(a), Ok(true));
        assert_eq!(s.state(a), Some(JobState::Cancelled));
        s.run_all();
        assert_eq!(*l.lock().unwrap(), vec![1]);
        assert_eq!(s.state(b), Some(JobState::Completed));
        assert!(s.is_idle());
        assert_eq!(s.cancel(b), Ok(false));
        assert_eq!(s.cancel(JobId(99)), Err(Error::UnknownJob(JobId(99))));
    }

    #[test]
    fn scheduler_cancel_pending_dependent() {
        let mut s = DeterministicScheduler::new();
        let l = log();
        let a = s.submit(JobPriority::Normal, "a", pusher(&l, 0)).unwrap();
        let b = s
            .submit_after(JobPriority::Normal, "b", &[a], pusher(&l, 1))
            .unwrap();
        let c = s
            .submit_after(JobPriority::Normal, "c", &[b], pusher(&l, 2))
            .unwrap();
        s.cancel(b).unwrap();
        s.run_all();
        assert_eq!(*l.lock().unwrap(), vec![0, 2]);
        assert_eq!(s.state(c), Some(JobState::Completed));
        assert!(s.is_idle());
    }

    #[test]
    fn scheduler_descriptor() {
        let mut s = DeterministicScheduler::new();
        let a = s.submit(JobPriority::High, "named", || {}).unwrap();
        let d = s.descriptor(a).unwrap();
        assert_eq!(d.name, "named");
        assert_eq!(d.priority, JobPriority::High);
        assert_eq!(s.pending_count(), 1);
        assert!(s.descriptor(JobId(5)).is_none());
    }

    #[test]
    fn scheduler_order_hash_reproducible() {
        let build = || {
            let mut s = DeterministicScheduler::new();
            s.submit(JobPriority::Low, "a", || {}).unwrap();
            s.submit(JobPriority::High, "b", || {}).unwrap();
            s.submit(JobPriority::Normal, "c", || {}).unwrap();
            s.run_all();
            s.order_hash()
        };
        assert_eq!(build(), build());
        let empty = DeterministicScheduler::new();
        assert_eq!(empty.order_hash(), FNV1_32_INIT);
    }

    #[test]
    fn scheduler_run_next_empty() {
        let mut s = DeterministicScheduler::new();
        assert!(s.run_next().is_none());
        assert_eq!(s.run_all(), 0);
    }

    #[test]
    fn scheduler_pop_runnable_finish() {
        let mut s = DeterministicScheduler::new();
        let a = s.submit(JobPriority::Normal, "a", || {}).unwrap();
        let r = s.pop_runnable().unwrap();
        assert_eq!(r.id, a);
        assert_eq!(s.state(a), Some(JobState::Running));
        s.finish(r.id);
        assert_eq!(s.state(a), Some(JobState::Completed));
        s.finish(r.id);
        assert_eq!(s.executed().len(), 1);
    }

    #[test]
    fn scheduler_diamond() {
        let mut s = DeterministicScheduler::new();
        let l = log();
        let a = s.submit(JobPriority::Normal, "a", pusher(&l, 0)).unwrap();
        let b = s
            .submit_after(JobPriority::Normal, "b", &[a], pusher(&l, 1))
            .unwrap();
        let c = s
            .submit_after(JobPriority::High, "c", &[a], pusher(&l, 2))
            .unwrap();
        s.submit_after(JobPriority::Critical, "d", &[b, c], pusher(&l, 3))
            .unwrap();
        s.run_all();
        assert_eq!(*l.lock().unwrap(), vec![0, 2, 1, 3]);
    }
}
