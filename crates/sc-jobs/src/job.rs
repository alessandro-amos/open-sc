//! Job identifiers, priorities, states, counters, fences and dependency tracking.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use crate::{Error, Result};

/// A boxed one-shot unit of work.
pub type JobFn = Box<dyn FnOnce() + Send + 'static>;

/// Opaque job identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JobId(pub u32);

/// Job priority; lower rank runs first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum JobPriority {
    /// Runs before everything else.
    Critical = 0,
    /// High priority.
    High = 1,
    /// Default priority.
    #[default]
    Normal = 2,
    /// Runs last.
    Low = 3,
}

impl JobPriority {
    /// All priorities from most to least urgent.
    pub const ALL: [JobPriority; 4] = [
        JobPriority::Critical,
        JobPriority::High,
        JobPriority::Normal,
        JobPriority::Low,
    ];

    /// Numeric rank (0 = most urgent).
    pub const fn rank(self) -> u8 {
        self as u8
    }

    /// Converts a rank back to a priority.
    pub const fn from_rank(rank: u8) -> Option<Self> {
        match rank {
            0 => Some(JobPriority::Critical),
            1 => Some(JobPriority::High),
            2 => Some(JobPriority::Normal),
            3 => Some(JobPriority::Low),
            _ => None,
        }
    }
}

/// Lifecycle state of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum JobState {
    /// Waiting on dependencies.
    #[default]
    Pending,
    /// Ready to run.
    Ready,
    /// Currently executing.
    Running,
    /// Finished successfully.
    Completed,
    /// Cancelled before running.
    Cancelled,
}

impl JobState {
    /// True for `Completed` and `Cancelled`.
    pub const fn is_terminal(self) -> bool {
        matches!(self, JobState::Completed | JobState::Cancelled)
    }
}

/// Descriptive metadata for a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobDescriptor {
    /// Job id.
    pub id: JobId,
    /// Human-readable name.
    pub name: String,
    /// Scheduling priority.
    pub priority: JobPriority,
    /// Current state.
    pub state: JobState,
}

impl JobDescriptor {
    /// Creates a descriptor in the `Pending` state.
    pub fn new(id: JobId, name: &str, priority: JobPriority) -> Self {
        Self {
            id,
            name: name.to_string(),
            priority,
            state: JobState::Pending,
        }
    }
}

/// A shareable, thread-safe counter that can be waited on until it reaches zero.
#[derive(Debug, Clone, Default)]
pub struct Counter {
    inner: Arc<(Mutex<usize>, Condvar)>,
}

impl Counter {
    /// Creates a counter with an initial value.
    pub fn new(initial: usize) -> Self {
        Self {
            inner: Arc::new((Mutex::new(initial), Condvar::new())),
        }
    }

    fn lock(&self) -> MutexGuard<'_, usize> {
        self.inner.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds `n` to the counter.
    pub fn add(&self, n: usize) {
        let mut g = self.lock();
        *g = g.saturating_add(n);
    }

    /// Decrements by one, returning the new value.
    pub fn decrement(&self) -> Result<usize> {
        let mut g = self.lock();
        if *g == 0 {
            return Err(Error::CounterUnderflow);
        }
        *g -= 1;
        let v = *g;
        if v == 0 {
            self.inner.1.notify_all();
        }
        Ok(v)
    }

    /// Current value.
    pub fn get(&self) -> usize {
        *self.lock()
    }

    /// True if the value is zero.
    pub fn is_zero(&self) -> bool {
        self.get() == 0
    }

    /// Blocks until the counter reaches zero.
    pub fn wait(&self) {
        let mut g = self.lock();
        while *g != 0 {
            g = self.inner.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// A one-shot synchronisation point.
#[derive(Debug, Clone)]
pub struct Fence {
    counter: Counter,
}

impl Fence {
    /// Creates an unsignaled fence.
    pub fn new() -> Self {
        Self {
            counter: Counter::new(1),
        }
    }

    /// Signals the fence (idempotent).
    pub fn signal(&self) {
        let _ = self.counter.decrement();
    }

    /// True once signaled.
    pub fn is_signaled(&self) -> bool {
        self.counter.is_zero()
    }

    /// Blocks until signaled.
    pub fn wait(&self) {
        self.counter.wait();
    }
}

impl Default for Fence {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
struct Node {
    parent: Option<JobId>,
    pending_children: usize,
    work_done: bool,
    finished: bool,
}

/// Tracks parent/child completion: a job is *finished* when its own work is
/// done and all of its children are finished.
#[derive(Debug, Default)]
pub struct DependencyTracker {
    nodes: BTreeMap<JobId, Node>,
}

impl DependencyTracker {
    /// Creates an empty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `id`, optionally as a child of `parent`.
    pub fn register(&mut self, id: JobId, parent: Option<JobId>) -> Result<()> {
        if self.nodes.contains_key(&id) {
            return Err(Error::DuplicateJob(id));
        }
        if let Some(p) = parent {
            let pn = self.nodes.get_mut(&p).ok_or(Error::UnknownJob(p))?;
            if pn.finished {
                return Err(Error::ParentFinished(p));
            }
            pn.pending_children += 1;
        }
        self.nodes.insert(
            id,
            Node {
                parent,
                pending_children: 0,
                work_done: false,
                finished: false,
            },
        );
        Ok(())
    }

    /// Marks the job's own work done; returns every job that became fully
    /// finished as a result (child first, then ancestors).
    pub fn finish_work(&mut self, id: JobId) -> Result<Vec<JobId>> {
        let n = self.nodes.get_mut(&id).ok_or(Error::UnknownJob(id))?;
        n.work_done = true;
        let mut out = Vec::new();
        let mut cur = id;
        while let Some(n) = self.nodes.get_mut(&cur) {
            if n.finished || !n.work_done || n.pending_children != 0 {
                break;
            }
            n.finished = true;
            out.push(cur);
            let Some(p) = n.parent else {
                break;
            };
            if let Some(pn) = self.nodes.get_mut(&p) {
                pn.pending_children = pn.pending_children.saturating_sub(1);
            }
            cur = p;
        }
        Ok(out)
    }

    /// True if the id is registered.
    pub fn contains(&self, id: JobId) -> bool {
        self.nodes.contains_key(&id)
    }

    /// True if the job is fully finished.
    pub fn is_finished(&self, id: JobId) -> bool {
        self.nodes.get(&id).is_some_and(|n| n.finished)
    }

    /// Number of unfinished children, if registered.
    pub fn pending_children(&self, id: JobId) -> Option<usize> {
        self.nodes.get(&id).map(|n| n.pending_children)
    }

    /// Number of registered jobs.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// True if nothing is registered.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_order() {
        assert!(JobPriority::Critical < JobPriority::High);
        assert!(JobPriority::High < JobPriority::Normal);
        assert!(JobPriority::Normal < JobPriority::Low);
        assert_eq!(JobPriority::default(), JobPriority::Normal);
    }

    #[test]
    fn priority_rank_roundtrip() {
        for p in JobPriority::ALL {
            assert_eq!(JobPriority::from_rank(p.rank()), Some(p));
        }
        assert_eq!(JobPriority::from_rank(4), None);
    }

    #[test]
    fn state_terminal() {
        assert!(JobState::Completed.is_terminal());
        assert!(JobState::Cancelled.is_terminal());
        assert!(!JobState::Pending.is_terminal());
        assert!(!JobState::Running.is_terminal());
        assert!(!JobState::Ready.is_terminal());
    }

    #[test]
    fn descriptor_new() {
        let d = JobDescriptor::new(JobId(1), "a", JobPriority::High);
        assert_eq!(d.state, JobState::Pending);
        assert_eq!(d.name, "a");
    }

    #[test]
    fn counter_basic() {
        let c = Counter::new(2);
        assert_eq!(c.get(), 2);
        assert_eq!(c.decrement(), Ok(1));
        assert_eq!(c.decrement(), Ok(0));
        assert!(c.is_zero());
        assert_eq!(c.decrement(), Err(Error::CounterUnderflow));
        c.add(3);
        assert_eq!(c.get(), 3);
    }

    #[test]
    fn counter_wait_zero_returns() {
        Counter::new(0).wait();
    }

    #[test]
    fn counter_wait_threads() {
        let c = Counter::new(4);
        let mut hs = Vec::new();
        for _ in 0..4 {
            let c2 = c.clone();
            hs.push(std::thread::spawn(move || {
                c2.decrement().unwrap();
            }));
        }
        c.wait();
        for h in hs {
            h.join().unwrap();
        }
        assert!(c.is_zero());
    }

    #[test]
    fn fence_signal() {
        let f = Fence::new();
        assert!(!f.is_signaled());
        f.signal();
        assert!(f.is_signaled());
        f.signal();
        assert!(f.is_signaled());
        f.wait();
    }

    #[test]
    fn fence_cross_thread() {
        let f = Fence::default();
        let f2 = f.clone();
        let h = std::thread::spawn(move || f2.signal());
        f.wait();
        h.join().unwrap();
        assert!(f.is_signaled());
    }

    #[test]
    fn tracker_simple() {
        let mut t = DependencyTracker::new();
        assert!(t.is_empty());
        t.register(JobId(1), None).unwrap();
        assert_eq!(t.finish_work(JobId(1)).unwrap(), vec![JobId(1)]);
        assert!(t.is_finished(JobId(1)));
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn tracker_parent_waits_for_children() {
        let mut t = DependencyTracker::new();
        t.register(JobId(1), None).unwrap();
        t.register(JobId(2), Some(JobId(1))).unwrap();
        t.register(JobId(3), Some(JobId(1))).unwrap();
        assert_eq!(t.pending_children(JobId(1)), Some(2));
        assert!(t.finish_work(JobId(1)).unwrap().is_empty());
        assert_eq!(t.finish_work(JobId(2)).unwrap(), vec![JobId(2)]);
        assert!(!t.is_finished(JobId(1)));
        assert_eq!(t.finish_work(JobId(3)).unwrap(), vec![JobId(3), JobId(1)]);
        assert!(t.is_finished(JobId(1)));
    }

    #[test]
    fn tracker_cascade_grandparent() {
        let mut t = DependencyTracker::new();
        t.register(JobId(1), None).unwrap();
        t.register(JobId(2), Some(JobId(1))).unwrap();
        t.register(JobId(3), Some(JobId(2))).unwrap();
        t.finish_work(JobId(1)).unwrap();
        t.finish_work(JobId(2)).unwrap();
        let done = t.finish_work(JobId(3)).unwrap();
        assert_eq!(done, vec![JobId(3), JobId(2), JobId(1)]);
    }

    #[test]
    fn tracker_errors() {
        let mut t = DependencyTracker::new();
        assert_eq!(
            t.register(JobId(2), Some(JobId(9))),
            Err(Error::UnknownJob(JobId(9)))
        );
        t.register(JobId(1), None).unwrap();
        assert_eq!(t.register(JobId(1), None), Err(Error::DuplicateJob(JobId(1))));
        t.finish_work(JobId(1)).unwrap();
        assert_eq!(
            t.register(JobId(5), Some(JobId(1))),
            Err(Error::ParentFinished(JobId(1)))
        );
        assert_eq!(t.finish_work(JobId(77)), Err(Error::UnknownJob(JobId(77))));
    }

    #[test]
    fn tracker_double_finish_is_noop() {
        let mut t = DependencyTracker::new();
        t.register(JobId(1), None).unwrap();
        t.finish_work(JobId(1)).unwrap();
        assert!(t.finish_work(JobId(1)).unwrap().is_empty());
        assert!(t.contains(JobId(1)));
        assert!(!t.contains(JobId(2)));
    }
}
