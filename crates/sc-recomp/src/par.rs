//! Paralelismo determinístico só com `std::thread::scope` (sem crates novas).
//!
//! [`map`] aplica `f` a cada item em `jobs` threads (fila por contador atômico, em blocos) e
//! devolve os resultados **na ordem dos itens**: a saída não depende de `jobs` nem do
//! escalonamento (D1). `f` precisa ser pura em relação à ordem (não pode observar outros itens).

use std::sync::atomic::{AtomicUsize, Ordering};

/// Pilha de cada thread de trabalho: o lifter percorre funções grandes (milhares de blocos) e a
/// pilha padrão de 2 MB das threads do Rust é menor que a da thread principal (8 MB).
const WORKER_STACK: usize = 64 << 20;

/// `--jobs` padrão: núcleos disponíveis (1 se o SO não informar).
pub fn default_jobs() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

/// `items.iter().map(f)` em `jobs` threads, resultado na ordem de `items`.
pub fn map<T, R, F>(items: &[T], jobs: usize, f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    let n = items.len();
    let jobs = jobs.clamp(1, n.max(1));
    // Blocos pequenos o bastante para equilibrar a carga (funções têm custo muito desigual).
    let chunk = (n / (jobs * 64)).clamp(1, 64);
    let next = AtomicUsize::new(0);
    let parts: Vec<Vec<(usize, R)>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..jobs)
            .map(|k| {
                std::thread::Builder::new()
                    .name(format!("sc-recomp-{k}"))
                    .stack_size(WORKER_STACK)
                    .spawn_scoped(s, || {
                        let mut out = Vec::new();
                        loop {
                            let start = next.fetch_add(chunk, Ordering::Relaxed);
                            if start >= n {
                                break;
                            }
                            for (i, it) in items.iter().enumerate().take((start + chunk).min(n)).skip(start) {
                                out.push((i, f(it)));
                            }
                        }
                        out
                    })
                    .expect("criando thread de trabalho")
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    });
    let mut slots: Vec<Option<R>> = std::iter::repeat_with(|| None).take(n).collect();
    for (i, r) in parts.into_iter().flatten() {
        slots[i] = Some(r);
    }
    slots.into_iter().map(|r| r.expect("item sem resultado")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordem_independe_de_jobs() {
        let v: Vec<u64> = (0..10_007).collect();
        let f = |x: &u64| x.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 7;
        let a = map(&v, 1, f);
        for j in [2, 3, 8, 64] {
            assert_eq!(map(&v, j, f), a, "jobs={j}");
        }
        assert!(map(&Vec::<u64>::new(), 8, f).is_empty());
    }
}
