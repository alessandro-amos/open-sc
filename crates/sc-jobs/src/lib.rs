#![forbid(unsafe_code)]
//! Deterministic task scheduler and worker job queue for `open-sc`.
//!
//! * [`job`]   – job identifiers, priorities, states, counters, fences and the
//!   parent/child completion tracker.
//! * [`queue`] – priority queue and the single-threaded [`DeterministicScheduler`].
//! * [`pool`]  – the [`ThreadPool`] and the [`Executor`] trait unifying
//!   deterministic and parallel execution.
//! * [`graph`] – DAG [`TaskGraph`] with cycle detection and wave execution.

use core::fmt;

pub mod graph;
pub mod job;
pub mod pool;
pub mod queue;

pub use graph::{GraphStats, TaskGraph, TaskId};
pub use job::{
    Counter, DependencyTracker, Fence, JobDescriptor, JobFn, JobId, JobPriority, JobState,
};
pub use pool::{DeterministicExecutor, Executor, ThreadPool, parallel_for_chunks};
pub use queue::{DeterministicScheduler, PriorityQueue, Runnable};

/// Crate name constant.
pub const CRATE_NAME: &str = "sc-jobs";

/// Errors produced by the job system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The task graph contains a cycle.
    CycleDetected,
    /// A job id was not known to the scheduler.
    UnknownJob(JobId),
    /// A task index was not part of the graph.
    UnknownTask(usize),
    /// A bounded queue (or id space) is exhausted.
    CapacityExhausted {
        /// The capacity that was exceeded.
        capacity: usize,
    },
    /// The pool has been shut down.
    PoolShutdown,
    /// Invalid configuration (zero workers, zero chunk size, ...).
    InvalidConfig(&'static str),
    /// A worker thread could not be spawned.
    SpawnFailed,
    /// A job panicked while executing.
    JobPanicked,
    /// A counter was decremented below zero.
    CounterUnderflow,
    /// A parent job was already finished when a child was registered.
    ParentFinished(JobId),
    /// A job id was registered twice.
    DuplicateJob(JobId),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::CycleDetected => write!(f, "task graph contains a cycle"),
            Error::UnknownJob(id) => write!(f, "unknown job {}", id.0),
            Error::UnknownTask(i) => write!(f, "unknown task index {i}"),
            Error::CapacityExhausted { capacity } => {
                write!(f, "capacity exhausted ({capacity})")
            }
            Error::PoolShutdown => write!(f, "thread pool is shut down"),
            Error::InvalidConfig(s) => write!(f, "invalid configuration: {s}"),
            Error::SpawnFailed => write!(f, "failed to spawn worker thread"),
            Error::JobPanicked => write!(f, "a job panicked"),
            Error::CounterUnderflow => write!(f, "counter underflow"),
            Error::ParentFinished(id) => write!(f, "parent job {} already finished", id.0),
            Error::DuplicateJob(id) => write!(f, "duplicate job {}", id.0),
        }
    }
}

impl std::error::Error for Error {}

/// Crate result alias.
pub type Result<T> = core::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_display_nonempty() {
        let errs = [
            Error::CycleDetected,
            Error::UnknownJob(JobId(3)),
            Error::UnknownTask(1),
            Error::CapacityExhausted { capacity: 2 },
            Error::PoolShutdown,
            Error::InvalidConfig("x"),
            Error::SpawnFailed,
            Error::JobPanicked,
            Error::CounterUnderflow,
            Error::ParentFinished(JobId(1)),
            Error::DuplicateJob(JobId(1)),
        ];
        for e in errs {
            assert!(!e.to_string().is_empty());
        }
    }

    #[test]
    fn error_is_std_error() {
        fn assert_err<E: std::error::Error>(_: &E) {}
        assert_err(&Error::CycleDetected);
    }

    #[test]
    fn crate_name() {
        assert_eq!(CRATE_NAME, "sc-jobs");
    }
}
