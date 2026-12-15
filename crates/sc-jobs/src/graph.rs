//! DAG task graph with cycle detection and wave-based execution.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use crate::job::{JobFn, JobPriority};
use crate::pool::Executor;
use crate::{Error, Result};

/// Index of a task within a [`TaskGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(pub usize);

struct Node {
    name: String,
    priority: JobPriority,
    job: Option<JobFn>,
}

/// Timing statistics from a graph run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphStats {
    /// Number of tasks executed.
    pub tasks: usize,
    /// Number of waves.
    pub waves: usize,
    /// Tasks per wave.
    pub wave_sizes: Vec<usize>,
    /// Wall time per wave.
    pub wave_durations: Vec<Duration>,
    /// Total wall time.
    pub total: Duration,
}

impl GraphStats {
    /// Index and duration of the slowest wave.
    pub fn longest_wave(&self) -> Option<(usize, Duration)> {
        let mut best: Option<(usize, Duration)> = None;
        for (i, d) in self.wave_durations.iter().enumerate() {
            if best.is_none_or(|(_, b)| *d > b) {
                best = Some((i, *d));
            }
        }
        best
    }
}

/// Builder and runner for a DAG of tasks.
#[derive(Default)]
pub struct TaskGraph {
    nodes: Vec<Node>,
    edges: BTreeSet<(usize, usize)>,
}

impl TaskGraph {
    /// Creates an empty graph.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a task.
    pub fn add_task(
        &mut self,
        name: &str,
        priority: JobPriority,
        job: impl FnOnce() + Send + 'static,
    ) -> TaskId {
        self.nodes.push(Node {
            name: name.to_string(),
            priority,
            job: Some(Box::new(job)),
        });
        TaskId(self.nodes.len() - 1)
    }

    /// Declares that `before` must finish before `after` starts.
    pub fn add_dependency(&mut self, before: TaskId, after: TaskId) -> Result<()> {
        for t in [before, after] {
            if t.0 >= self.nodes.len() {
                return Err(Error::UnknownTask(t.0));
            }
        }
        if before == after {
            return Err(Error::CycleDetected);
        }
        self.edges.insert((before.0, after.0));
        Ok(())
    }

    /// Number of tasks.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// True if there are no tasks.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Number of distinct dependency edges.
    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    /// Name of a task.
    pub fn name(&self, id: TaskId) -> Option<&str> {
        self.nodes.get(id.0).map(|n| n.name.as_str())
    }

    /// Computes execution waves (Kahn levels). Within a wave tasks are ordered
    /// by priority, then id. Fails with [`Error::CycleDetected`] on cycles.
    pub fn waves(&self) -> Result<Vec<Vec<TaskId>>> {
        let n = self.nodes.len();
        let mut indeg = vec![0usize; n];
        let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n];
        for &(a, b) in &self.edges {
            indeg[b] += 1;
            succ[a].push(b);
        }
        let order_key = |i: &usize| (self.nodes[*i].priority, *i);
        let mut current: Vec<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
        current.sort_by_key(order_key);
        let mut waves = Vec::new();
        let mut processed = 0;
        while !current.is_empty() {
            processed += current.len();
            let mut next = Vec::new();
            for &i in &current {
                for &s in &succ[i] {
                    indeg[s] -= 1;
                    if indeg[s] == 0 {
                        next.push(s);
                    }
                }
            }
            waves.push(current.iter().map(|&i| TaskId(i)).collect());
            next.sort_by_key(order_key);
            current = next;
        }
        if processed != n {
            return Err(Error::CycleDetected);
        }
        Ok(waves)
    }

    /// A flattened topological order (wave by wave).
    pub fn topological_order(&self) -> Result<Vec<TaskId>> {
        Ok(self.waves()?.into_iter().flatten().collect())
    }

    /// True if the graph has no cycle.
    pub fn is_acyclic(&self) -> bool {
        self.waves().is_ok()
    }

    /// Executes the graph wave by wave on `exec`, returning timing stats.
    pub fn run(mut self, exec: &dyn Executor) -> Result<GraphStats> {
        let waves = self.waves()?;
        let panics_before = exec.panicked_jobs();
        let mut stats = GraphStats::default();
        let total_start = Instant::now();
        for wave in &waves {
            let start = Instant::now();
            for id in wave {
                let node = &mut self.nodes[id.0];
                if let Some(job) = node.job.take() {
                    exec.execute(node.priority, job)?;
                    stats.tasks += 1;
                }
            }
            exec.wait_idle();
            stats.wave_sizes.push(wave.len());
            stats.wave_durations.push(start.elapsed());
        }
        stats.waves = waves.len();
        stats.total = total_start.elapsed();
        if exec.panicked_jobs() > panics_before {
            return Err(Error::JobPanicked);
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::{DeterministicExecutor, ThreadPool};
    use std::sync::{Arc, Mutex};

    fn push_task(g: &mut TaskGraph, name: &str, p: JobPriority, log: &Arc<Mutex<Vec<usize>>>, v: usize) -> TaskId {
        let l = Arc::clone(log);
        g.add_task(name, p, move || l.lock().unwrap().push(v))
    }

    #[test]
    fn empty_graph() {
        let g = TaskGraph::new();
        assert!(g.is_empty());
        assert_eq!(g.waves().unwrap().len(), 0);
        let stats = g.run(&DeterministicExecutor::new()).unwrap();
        assert_eq!(stats.tasks, 0);
        assert_eq!(stats.waves, 0);
        assert_eq!(stats.longest_wave(), None);
    }

    #[test]
    fn waves_linear_chain() {
        let mut g = TaskGraph::new();
        let a = g.add_task("a", JobPriority::Normal, || {});
        let b = g.add_task("b", JobPriority::Normal, || {});
        let c = g.add_task("c", JobPriority::Normal, || {});
        g.add_dependency(a, b).unwrap();
        g.add_dependency(b, c).unwrap();
        let w = g.waves().unwrap();
        assert_eq!(w, vec![vec![a], vec![b], vec![c]]);
        assert_eq!(g.topological_order().unwrap(), vec![a, b, c]);
    }

    #[test]
    fn waves_diamond() {
        let mut g = TaskGraph::new();
        let a = g.add_task("a", JobPriority::Normal, || {});
        let b = g.add_task("b", JobPriority::Normal, || {});
        let c = g.add_task("c", JobPriority::Normal, || {});
        let d = g.add_task("d", JobPriority::Normal, || {});
        g.add_dependency(a, b).unwrap();
        g.add_dependency(a, c).unwrap();
        g.add_dependency(b, d).unwrap();
        g.add_dependency(c, d).unwrap();
        assert_eq!(g.waves().unwrap(), vec![vec![a], vec![b, c], vec![d]]);
        assert_eq!(g.edge_count(), 4);
    }

    #[test]
    fn duplicate_edges_deduped() {
        let mut g = TaskGraph::new();
        let a = g.add_task("a", JobPriority::Normal, || {});
        let b = g.add_task("b", JobPriority::Normal, || {});
        g.add_dependency(a, b).unwrap();
        g.add_dependency(a, b).unwrap();
        assert_eq!(g.edge_count(), 1);
        assert_eq!(g.waves().unwrap().len(), 2);
    }

    #[test]
    fn cycle_detected() {
        let mut g = TaskGraph::new();
        let a = g.add_task("a", JobPriority::Normal, || {});
        let b = g.add_task("b", JobPriority::Normal, || {});
        let c = g.add_task("c", JobPriority::Normal, || {});
        g.add_dependency(a, b).unwrap();
        g.add_dependency(b, c).unwrap();
        g.add_dependency(c, a).unwrap();
        assert_eq!(g.waves(), Err(Error::CycleDetected));
        assert!(!g.is_acyclic());
        assert_eq!(
            g.run(&DeterministicExecutor::new()).err(),
            Some(Error::CycleDetected)
        );
    }

    #[test]
    fn cycle_not_run() {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let mut g = TaskGraph::new();
        let a = push_task(&mut g, "a", JobPriority::Normal, &ran, 0);
        let b = push_task(&mut g, "b", JobPriority::Normal, &ran, 1);
        let free = push_task(&mut g, "free", JobPriority::Normal, &ran, 2);
        g.add_dependency(a, b).unwrap();
        g.add_dependency(b, a).unwrap();
        let _ = free;
        assert!(g.run(&DeterministicExecutor::new()).is_err());
        assert!(ran.lock().unwrap().is_empty());
    }

    #[test]
    fn self_dependency_is_cycle() {
        let mut g = TaskGraph::new();
        let a = g.add_task("a", JobPriority::Normal, || {});
        assert_eq!(g.add_dependency(a, a), Err(Error::CycleDetected));
    }

    #[test]
    fn unknown_task_rejected() {
        let mut g = TaskGraph::new();
        let a = g.add_task("a", JobPriority::Normal, || {});
        assert_eq!(g.add_dependency(a, TaskId(5)), Err(Error::UnknownTask(5)));
        assert_eq!(g.add_dependency(TaskId(9), a), Err(Error::UnknownTask(9)));
    }

    #[test]
    fn wave_priority_order() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut g = TaskGraph::new();
        push_task(&mut g, "low", JobPriority::Low, &log, 0);
        push_task(&mut g, "crit", JobPriority::Critical, &log, 1);
        push_task(&mut g, "norm", JobPriority::Normal, &log, 2);
        let stats = g.run(&DeterministicExecutor::new()).unwrap();
        assert_eq!(*log.lock().unwrap(), vec![1, 2, 0]);
        assert_eq!(stats.tasks, 3);
        assert_eq!(stats.wave_sizes, vec![3]);
    }

    #[test]
    fn run_respects_dependencies_deterministic() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut g = TaskGraph::new();
        let a = push_task(&mut g, "a", JobPriority::Low, &log, 0);
        let b = push_task(&mut g, "b", JobPriority::Critical, &log, 1);
        let c = push_task(&mut g, "c", JobPriority::Normal, &log, 2);
        g.add_dependency(a, b).unwrap();
        g.add_dependency(b, c).unwrap();
        assert_eq!(g.name(a), Some("a"));
        assert_eq!(g.name(TaskId(10)), None);
        assert_eq!(g.len(), 3);
        let stats = g.run(&DeterministicExecutor::new()).unwrap();
        assert_eq!(*log.lock().unwrap(), vec![0, 1, 2]);
        assert_eq!(stats.waves, 3);
        assert_eq!(stats.wave_durations.len(), 3);
        assert!(stats.longest_wave().is_some());
    }

    #[test]
    fn run_parallel_respects_dependencies() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut g = TaskGraph::new();
        let first = push_task(&mut g, "first", JobPriority::Normal, &log, 0);
        let last = push_task(&mut g, "last", JobPriority::Normal, &log, 99);
        for v in 1..=8 {
            let m = push_task(&mut g, "mid", JobPriority::Normal, &log, v);
            g.add_dependency(first, m).unwrap();
            g.add_dependency(m, last).unwrap();
        }
        let pool = ThreadPool::new(4).unwrap();
        let stats = g.run(&pool).unwrap();
        let l = log.lock().unwrap();
        assert_eq!(l.len(), 10);
        assert_eq!(l[0], 0);
        assert_eq!(l[9], 99);
        assert_eq!(stats.waves, 3);
    }

    #[test]
    fn run_reports_panic() {
        let mut g = TaskGraph::new();
        g.add_task("bad", JobPriority::Normal, || panic!("boom"));
        let pool = ThreadPool::new(2).unwrap();
        assert_eq!(g.run(&pool).err(), Some(Error::JobPanicked));
    }

    #[test]
    fn stats_longest_wave() {
        let s = GraphStats {
            tasks: 2,
            waves: 2,
            wave_sizes: vec![1, 1],
            wave_durations: vec![Duration::from_millis(1), Duration::from_millis(5)],
            total: Duration::from_millis(6),
        };
        assert_eq!(s.longest_wave(), Some((1, Duration::from_millis(5))));
    }
}
