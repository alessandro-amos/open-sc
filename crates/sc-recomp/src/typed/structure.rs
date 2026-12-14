//! Estruturação do CFG de blocos básicos (modo `--typed`, Fase 5 Passo 5.2).
//!
//! Construção no estilo de Ramsey ("Beyond Relooper", 2022) sobre a árvore de dominadores:
//! - filho de `X` na árvore de dominadores com **uma** aresta de avanço (vinda de `X`) é aninhado
//!   no ramo do `if`/`case` de `X`; filho com 2+ arestas de avanço ("merge") é colocado depois do
//!   código de `X`, em ordem de RPO, e alcançado por queda natural, `break`, `continue` ou `goto`;
//! - cabeçalho de laço natural (alvo de aresta de retorno que o domina) vira `for (;;)` com os
//!   merges internos dentro e os externos depois; pós-passo converte para `while (c)` (cabeçalho só
//!   com o teste) e `do { } while (c)` (latch no fim, sem `continue`);
//! - `if`/`else` com eliminação de `else` depois de ramo que não cai (early return); bloco de saída
//!   pequeno (epílogo + `ret`/tail call) com 2+ entradas é **duplicado** em cada salto
//!   (`if (c) { epílogo; return; }`);
//! - jump table → `switch` com um `case` por alvo; o resto vira `goto` com rótulo só quando usado.
//!
//! [`verify`] reconstrói, só a partir da AST, o destino de cada aresta do CFG (queda, `break`,
//! `continue`, `goto`, cópia de saída) e exige igualdade com o CFG, cada bloco emitido uma vez,
//! rótulos únicos que resolvem para o próprio bloco e nenhuma queda para fora da função. Se falhar,
//! a função cai no emissor clássico.

use anyhow::{Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};

/// Profundidade máxima de aninhamento de chaves (o Clang limita a 256 níveis de `{([`).
pub const MAX_NEST: usize = 40;
/// Bloco de saída duplicável: até este número de instruções (sem `call`).
pub const MAX_DUP_INSNS: usize = 8;
pub const MAX_DUP_LINES: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tgt {
    Block(usize),
    /// Saída da função (tail call, `longjmp`...): linhas emitidas no lugar do salto.
    Exit(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    /// Sem sucessor (as linhas de saída estão em [`BlockInfo::exit`]).
    Exit,
    Goto(Tgt),
    /// `t`: expressão verdadeira quando o desvio é tomado; `f`: sua negação.
    Cond { t: String, f: String, taken: Tgt, fall: Tgt },
    /// `prelude`: linha antes do `switch` (ex.: captura do alvo); `default`: linha do `default:`.
    Switch { prelude: Vec<String>, sel: String, cases: Vec<(u64, Tgt)>, default: String },
}

#[derive(Debug, Clone)]
pub struct BlockInfo {
    pub start: u64,
    pub stmts: Vec<String>,
    pub exit: Vec<String>,
    pub term: Term,
    pub ninsns: usize,
    pub has_call: bool,
    /// Landing pads (D7) alcançados por `call` deste bloco.
    pub eh_succs: Vec<usize>,
}

#[derive(Debug, Clone)]
pub struct Graph {
    pub blocks: Vec<BlockInfo>,
    pub entry: usize,
    pub landing_pads: BTreeSet<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Edge {
    Taken,
    Fall,
    Uncond,
    Case(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopKind {
    For { header: usize },
    /// `while (cond)`: cond verdadeira (aresta `neg ? Fall : Taken` do cabeçalho) entra no corpo.
    While { header: usize, neg: bool },
    /// `do { ... } while (cond)`: cond (do latch) verdadeira volta ao topo.
    DoWhile { header: usize, latch: usize, neg: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stmt {
    Label(usize),
    Block(usize),
    /// Condição do terminador do bloco `b` (que precede o `If`); `neg` → ramo `then` = aresta de queda.
    If { b: usize, neg: bool, then_: Vec<Stmt>, else_: Vec<Stmt> },
    Loop { kind: LoopKind, body: Vec<Stmt> },
    /// Braços: (índices em `cases` do terminador, corpo).
    Switch { b: usize, arms: Vec<(Vec<usize>, Vec<Stmt>)> },
    Goto(usize),
    Break,
    Continue,
    Exit { b: usize, edge: Edge },
    /// Cópia de um bloco de saída pequeno (código + saída).
    Inline(usize),
}

fn edge_tgt<'g>(g: &'g Graph, b: usize, e: Edge) -> &'g Tgt {
    match (&g.blocks[b].term, e) {
        (Term::Goto(t), Edge::Uncond) => t,
        (Term::Cond { taken, .. }, Edge::Taken) => taken,
        (Term::Cond { fall, .. }, Edge::Fall) => fall,
        (Term::Switch { cases, .. }, Edge::Case(i)) => &cases[i].1,
        _ => panic!("aresta {e:?} inexistente no bloco {b}"),
    }
}

/// Arestas do terminador (ordem estável).
pub fn edges(g: &Graph, b: usize) -> Vec<(Edge, &Tgt)> {
    match &g.blocks[b].term {
        Term::Exit => vec![],
        Term::Goto(t) => vec![(Edge::Uncond, t)],
        Term::Cond { taken, fall, .. } => vec![(Edge::Taken, taken), (Edge::Fall, fall)],
        Term::Switch { cases, .. } => cases.iter().enumerate().map(|(i, c)| (Edge::Case(i), &c.1)).collect(),
    }
}

// ---------------------------------------------------------------------------------------------
// Análises

pub struct Analysis {
    pub reach: Vec<bool>,
    pub rpo: Vec<usize>,
    pub rpo_of: Vec<usize>,
    pub idom: Vec<Option<usize>>,
    pub children: Vec<Vec<usize>>,
    pub fwd_in: Vec<usize>,
    pub header: Vec<bool>,
    pub loop_body: Vec<BTreeSet<usize>>,
    pub inline_exit: Vec<bool>,
}

fn succs_all(g: &Graph, b: usize) -> Vec<usize> {
    let mut v: Vec<usize> = edges(g, b).into_iter().filter_map(|(_, t)| if let Tgt::Block(y) = t { Some(*y) } else { None }).collect();
    v.extend(g.blocks[b].eh_succs.iter().copied());
    v
}

pub fn analyze(g: &Graph) -> Analysis {
    let n = g.blocks.len();
    // RPO por DFS iterativa (sucessores em ordem: arestas do terminador, depois landing pads).
    let mut reach = vec![false; n];
    let mut post = Vec::with_capacity(n);
    let mut stack: Vec<(usize, Vec<usize>, usize)> = Vec::new();
    reach[g.entry] = true;
    stack.push((g.entry, succs_all(g, g.entry), 0));
    while let Some(top) = stack.last_mut() {
        if top.2 < top.1.len() {
            let s = top.1[top.2];
            top.2 += 1;
            if !reach[s] {
                reach[s] = true;
                let ss = succs_all(g, s);
                stack.push((s, ss, 0));
            }
        } else {
            post.push(top.0);
            stack.pop();
        }
    }
    let rpo: Vec<usize> = post.iter().rev().copied().collect();
    let mut rpo_of = vec![usize::MAX; n];
    for (i, &b) in rpo.iter().enumerate() {
        rpo_of[b] = i;
    }
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &b in &rpo {
        for s in succs_all(g, b) {
            if !preds[s].contains(&b) {
                preds[s].push(b);
            }
        }
    }
    // Dominadores: Cooper–Harvey–Kennedy.
    let mut idom: Vec<Option<usize>> = vec![None; n];
    idom[g.entry] = Some(g.entry);
    let intersect = |idom: &Vec<Option<usize>>, mut a: usize, mut b: usize| -> usize {
        while a != b {
            while rpo_of[a] > rpo_of[b] {
                a = idom[a].unwrap();
            }
            while rpo_of[b] > rpo_of[a] {
                b = idom[b].unwrap();
            }
        }
        a
    };
    let mut changed = true;
    while changed {
        changed = false;
        for &b in rpo.iter().skip(1) {
            let mut new: Option<usize> = None;
            for &p in &preds[b] {
                if idom[p].is_some() {
                    new = Some(match new {
                        None => p,
                        Some(x) => intersect(&idom, p, x),
                    });
                }
            }
            if new.is_some() && idom[b] != new {
                idom[b] = new;
                changed = true;
            }
        }
    }
    let dominates = |idom: &Vec<Option<usize>>, a: usize, mut b: usize| -> bool {
        loop {
            if a == b {
                return true;
            }
            match idom[b] {
                Some(p) if p != b => b = p,
                _ => return false,
            }
        }
    };
    let mut children = vec![Vec::new(); n];
    for &b in &rpo {
        if b != g.entry
            && let Some(p) = idom[b]
        {
            children[p].push(b);
        }
    }
    // Arestas de avanço (só do terminador; casos para o mesmo alvo contam uma vez) e de retorno.
    let mut fwd_in = vec![0usize; n];
    let mut header = vec![false; n];
    let mut back_srcs: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &b in &rpo {
        let mut seen = BTreeSet::new();
        for (e, t) in edges(g, b) {
            let Tgt::Block(y) = t else { continue };
            let key = (*y, match e { Edge::Case(_) => 0, Edge::Taken => 1, Edge::Fall => 2, Edge::Uncond => 3 });
            if !seen.insert(key) {
                continue;
            }
            if dominates(&idom, *y, b) {
                header[*y] = true;
                if !back_srcs[*y].contains(&b) {
                    back_srcs[*y].push(b);
                }
            } else {
                fwd_in[*y] += 1;
            }
        }
    }
    // Corpo do laço natural de cada cabeçalho (inclui o cabeçalho).
    let mut loop_body = vec![BTreeSet::new(); n];
    for h in 0..n {
        if !header[h] {
            continue;
        }
        let mut body = BTreeSet::from([h]);
        let mut work: Vec<usize> = back_srcs[h].clone();
        while let Some(x) = work.pop() {
            if body.insert(x) {
                for &p in &preds[x] {
                    if reach[p] {
                        work.push(p);
                    }
                }
            }
        }
        loop_body[h] = body;
    }
    let inline_exit: Vec<bool> = (0..n)
        .map(|b| {
            let bi = &g.blocks[b];
            reach[b]
                && matches!(bi.term, Term::Exit)
                && !g.landing_pads.contains(&b)
                && !header[b]
                && fwd_in[b] >= 2
                && bi.ninsns <= MAX_DUP_INSNS
                && !bi.has_call
                && bi.eh_succs.is_empty()
                && bi.stmts.len() + bi.exit.len() <= MAX_DUP_LINES
                && bi.stmts.iter().chain(bi.exit.iter()).all(|l| !l.contains('{') && !l.contains('}'))
        })
        .collect();
    Analysis { reach, rpo, rpo_of, idom, children, fwd_in, header, loop_body, inline_exit }
}

// ---------------------------------------------------------------------------------------------
// Construção

#[derive(Debug, Clone, Copy)]
enum Ctx {
    Loop { header: usize, exit: Option<usize> },
    Switch { exit: Option<usize> },
}

struct Builder<'g> {
    g: &'g Graph,
    a: &'g Analysis,
    stack: Vec<Ctx>,
    emitted: Vec<bool>,
}

impl Builder<'_> {
    fn merge(&self, y: usize) -> bool {
        self.a.fwd_in[y] >= 2 || self.g.landing_pads.contains(&y)
    }

    /// `y` pode ser aninhado no ramo de `x` (filho de dominador com uma única aresta de avanço).
    fn nested(&self, x: usize, y: usize, depth: usize) -> bool {
        self.a.idom[y] == Some(x) && y != x && !self.merge(y) && !self.a.inline_exit[y] && depth < MAX_NEST
    }

    /// Filhos de `x` colocados em sequência depois do seu código, em ordem de RPO.
    fn merge_children(&self, x: usize, depth: usize) -> Vec<usize> {
        let mut v: Vec<usize> = self.a.children[x]
            .iter()
            .copied()
            .filter(|&y| !self.a.inline_exit[y] && (self.merge(y) || depth >= MAX_NEST))
            .collect();
        v.sort_by_key(|&y| self.a.rpo_of[y]);
        v
    }

    fn build(&mut self, x: usize, follow: Option<usize>, depth: usize) -> Vec<Stmt> {
        debug_assert!(!self.emitted[x]);
        self.emitted[x] = true;
        let mut out = vec![Stmt::Label(x)];
        if self.a.header[x] {
            let d = depth + 1;
            let ms = self.merge_children(x, d);
            let (inner, outer): (Vec<usize>, Vec<usize>) = ms.into_iter().partition(|m| self.a.loop_body[x].contains(m));
            let exit = outer.first().copied().or(follow);
            self.stack.push(Ctx::Loop { header: x, exit });
            let body = self.seq(x, &inner, Some(x), d);
            self.stack.pop();
            out.push(Stmt::Loop { kind: LoopKind::For { header: x }, body });
            out.extend(self.chain(&outer, follow, depth));
        } else {
            let ms = self.merge_children(x, depth);
            out.extend(self.seq(x, &ms, follow, depth));
        }
        out
    }

    fn seq(&mut self, x: usize, ms: &[usize], follow: Option<usize>, depth: usize) -> Vec<Stmt> {
        let xf = ms.first().copied().or(follow);
        let mut out = vec![Stmt::Block(x)];
        out.extend(self.term(x, xf, depth));
        out.extend(self.chain(ms, follow, depth));
        out
    }

    fn chain(&mut self, ms: &[usize], follow: Option<usize>, depth: usize) -> Vec<Stmt> {
        let mut out = Vec::new();
        for (i, &m) in ms.iter().enumerate() {
            let f = ms.get(i + 1).copied().or(follow);
            out.extend(self.build(m, f, depth));
        }
        out
    }

    fn tgt_nested(&self, x: usize, t: &Tgt, depth: usize) -> Option<usize> {
        match t {
            Tgt::Block(y) if self.nested(x, *y, depth) => Some(*y),
            _ => None,
        }
    }

    fn term(&mut self, x: usize, follow: Option<usize>, depth: usize) -> Vec<Stmt> {
        let g = self.g;
        match &g.blocks[x].term {
            Term::Exit => vec![],
            Term::Goto(t) => match self.tgt_nested(x, t, depth) {
                Some(y) => self.build(y, follow, depth),
                None => self.branch(x, Edge::Uncond, t, follow, true),
            },
            Term::Cond { taken, fall, .. } => {
                let tn = self.tgt_nested(x, taken, depth);
                let fnest = self.tgt_nested(x, fall, depth);
                let blk = |t: &Tgt| if let Tgt::Block(y) = t { Some(*y) } else { None };
                match (tn, fnest) {
                    (Some(ty), Some(fy)) => {
                        let then_ = self.build(ty, follow, depth + 1);
                        let else_ = self.build(fy, follow, depth + 1);
                        mk_if(g, x, false, then_, else_)
                    }
                    (Some(ty), None) => {
                        if blk(fall).is_some() && blk(fall) == follow {
                            let then_ = self.build(ty, follow, depth + 1);
                            vec![Stmt::If { b: x, neg: false, then_, else_: vec![] }]
                        } else {
                            let j = self.branch(x, Edge::Fall, fall, Some(ty), true);
                            let mut v = vec![Stmt::If { b: x, neg: true, then_: j, else_: vec![] }];
                            v.extend(self.build(ty, follow, depth));
                            v
                        }
                    }
                    (None, Some(fy)) => {
                        if blk(taken).is_some() && blk(taken) == follow {
                            let then_ = self.build(fy, follow, depth + 1);
                            vec![Stmt::If { b: x, neg: true, then_, else_: vec![] }]
                        } else {
                            let j = self.branch(x, Edge::Taken, taken, Some(fy), true);
                            let mut v = vec![Stmt::If { b: x, neg: false, then_: j, else_: vec![] }];
                            v.extend(self.build(fy, follow, depth));
                            v
                        }
                    }
                    (None, None) => {
                        let t_is_follow = blk(taken).is_some() && blk(taken) == follow;
                        let f_is_follow = blk(fall).is_some() && blk(fall) == follow;
                        if f_is_follow && !t_is_follow {
                            let j = self.branch(x, Edge::Taken, taken, follow, true);
                            vec![Stmt::If { b: x, neg: false, then_: j, else_: vec![] }]
                        } else if t_is_follow && !f_is_follow {
                            let j = self.branch(x, Edge::Fall, fall, follow, true);
                            vec![Stmt::If { b: x, neg: true, then_: j, else_: vec![] }]
                        } else {
                            // o `then` é seguido pelo salto da queda: nada pode cair dele
                            let j = self.branch(x, Edge::Taken, taken, None, true);
                            let mut v = vec![Stmt::If { b: x, neg: false, then_: j, else_: vec![] }];
                            v.extend(self.branch(x, Edge::Fall, fall, follow, true));
                            v
                        }
                    }
                }
            }
            Term::Switch { cases, .. } => {
                // agrupa os casos por alvo, na ordem do primeiro índice
                let mut groups: Vec<(Tgt, Vec<usize>)> = Vec::new();
                for (i, (_, t)) in cases.iter().enumerate() {
                    match groups.iter_mut().find(|(gt, _)| gt == t) {
                        Some(gr) => gr.1.push(i),
                        None => groups.push((t.clone(), vec![i])),
                    }
                }
                self.stack.push(Ctx::Switch { exit: follow });
                let mut arms = Vec::new();
                for (t, idx) in groups {
                    let body = match self.tgt_nested(x, &t, depth) {
                        Some(y) => {
                            let mut b = self.build(y, None, depth + 1);
                            if can_fall(g, &b) {
                                // nunca acontece com follow=None, mas a verificação confere
                                b.push(Stmt::Break);
                            }
                            b
                        }
                        None => self.branch(x, Edge::Case(idx[0]), &t, None, true),
                    };
                    arms.push((idx, body));
                }
                self.stack.pop();
                vec![Stmt::Switch { b: x, arms }]
            }
        }
    }

    /// Salto de `x` (aresta `e`) para `t` sem aninhar: queda natural, cópia de saída, `break`,
    /// `continue` ou `goto`.
    fn branch(&mut self, x: usize, e: Edge, t: &Tgt, follow: Option<usize>, tail: bool) -> Vec<Stmt> {
        let y = match t {
            Tgt::Exit(_) => return vec![Stmt::Exit { b: x, edge: e }],
            Tgt::Block(y) => *y,
        };
        if tail && follow == Some(y) {
            return vec![];
        }
        if self.a.inline_exit[y] {
            return vec![Stmt::Inline(y)];
        }
        if let Some(c) = self.stack.last() {
            let exit = match c {
                Ctx::Loop { exit, .. } | Ctx::Switch { exit } => *exit,
            };
            if exit == Some(y) {
                return vec![Stmt::Break];
            }
        }
        if let Some(Ctx::Loop { header, .. }) = self.stack.iter().rev().find(|c| matches!(c, Ctx::Loop { .. }))
            && *header == y
        {
            return vec![Stmt::Continue];
        }
        vec![Stmt::Goto(y)]
    }
}

/// `if`/`else` com eliminação de `else` depois de ramo que não cai.
fn mk_if(g: &Graph, b: usize, neg: bool, then_: Vec<Stmt>, else_: Vec<Stmt>) -> Vec<Stmt> {
    if else_.is_empty() {
        return vec![Stmt::If { b, neg, then_, else_ }];
    }
    let tf = can_fall(g, &then_);
    let ef = can_fall(g, &else_);
    let (first_then, rest, n) = if !tf && (ef || weight(&then_) <= weight(&else_)) {
        (then_, else_, neg)
    } else if !ef {
        (else_, then_, !neg)
    } else {
        return vec![Stmt::If { b, neg, then_, else_ }];
    };
    let mut v = vec![Stmt::If { b, neg: n, then_: first_then, else_: vec![] }];
    v.extend(rest);
    v
}

fn weight(v: &[Stmt]) -> usize {
    v.iter()
        .map(|s| match s {
            Stmt::If { then_, else_, .. } => 1 + weight(then_) + weight(else_),
            Stmt::Loop { body, .. } => 1 + weight(body),
            Stmt::Switch { arms, .. } => 1 + arms.iter().map(|a| weight(&a.1)).sum::<usize>(),
            Stmt::Label(_) => 0,
            _ => 1,
        })
        .sum()
}

/// `break` ligado ao laço/switch desta lista (não aninhado em outro laço/switch).
fn has_break(v: &[Stmt]) -> bool {
    v.iter().any(|s| match s {
        Stmt::Break => true,
        Stmt::If { then_, else_, .. } => has_break(then_) || has_break(else_),
        _ => false,
    })
}

fn has_continue(v: &[Stmt]) -> bool {
    v.iter().any(|s| match s {
        Stmt::Continue => true,
        Stmt::If { then_, else_, .. } => has_continue(then_) || has_continue(else_),
        Stmt::Switch { arms, .. } => arms.iter().any(|a| has_continue(&a.1)),
        _ => false,
    })
}

/// A lista pode terminar normalmente (cair no que vem depois)?
pub fn can_fall(g: &Graph, v: &[Stmt]) -> bool {
    match v.iter().rev().find(|s| !matches!(s, Stmt::Label(_))) {
        None => true,
        Some(Stmt::Goto(_) | Stmt::Break | Stmt::Continue | Stmt::Exit { .. } | Stmt::Inline(_)) => false,
        Some(Stmt::Block(b)) => !matches!(g.blocks[*b].term, Term::Exit),
        Some(Stmt::If { then_, else_, .. }) => else_.is_empty() || can_fall(g, then_) || can_fall(g, else_),
        Some(Stmt::Loop { kind: LoopKind::For { .. }, body }) => has_break(body),
        Some(Stmt::Loop { .. }) => true,
        Some(Stmt::Switch { arms, .. }) => arms.iter().any(|a| has_break(&a.1)),
        Some(Stmt::Label(_)) => true,
    }
}

/// Pós-passo: `for (;;)` → `while (c)` / `do { } while (c)` quando o formato é exato.
///
/// A saída do laço é `If{c, then: T}` com `T == [Break]`, ou `T` que não cai (ex.: early return)
/// e não referencia o laço (sem `break`/`continue` dele) quando o corpo também não tem `break`:
/// nesse caso `T` vai para logo depois do laço (`while (!c) {...} T`), que é o único caminho
/// para fora dele. A verificação independente ([`verify`]) confere o resultado aresta por aresta.
fn refine_loops(g: &Graph, v: &mut Vec<Stmt>) {
    let mut i = 0;
    while i < v.len() {
        let mut after: Vec<Stmt> = Vec::new();
        match &mut v[i] {
            Stmt::If { then_, else_, .. } => {
                refine_loops(g, then_);
                refine_loops(g, else_);
            }
            Stmt::Switch { arms, .. } => arms.iter_mut().for_each(|a| refine_loops(g, &mut a.1)),
            Stmt::Loop { kind, body } => {
                refine_loops(g, body);
                if let LoopKind::For { header } = *kind {
                    // T aceitável como saída do laço: [Break], ou não cai e não referencia o laço
                    let exit_ok = |t: &[Stmt], rest_has_break: bool| {
                        t == [Stmt::Break] || (!t.is_empty() && !can_fall(g, t) && !has_break(t) && !has_continue(t) && !rest_has_break)
                    };
                    // while: [Block(h) sem statements, If{h, then:T}] ++ resto
                    let w = matches!((body.first(), body.get(1)),
                        (Some(Stmt::Block(h)), Some(Stmt::If { b, then_, else_, .. }))
                            if *h == header && *b == header && else_.is_empty() && g.blocks[header].stmts.is_empty()
                                && exit_ok(then_, has_break(&body[2..])));
                    if w {
                        let Stmt::If { neg, then_, .. } = body.remove(1) else { unreachable!() };
                        body.remove(0);
                        *kind = LoopKind::While { header, neg: !neg };
                        if then_ != [Stmt::Break] {
                            after = then_;
                        }
                    } else {
                        // do-while: ... ++ [Block(l), If{l, then:T}], sem `continue`
                        let k = body.len();
                        let d = k >= 2
                            && matches!((&body[k - 2], &body[k - 1]),
                                (Stmt::Block(l), Stmt::If { b, then_, else_, .. })
                                    if b == l && else_.is_empty() && exit_ok(then_, has_break(&body[..k - 1])))
                            && !has_continue(body)
                            && matches!(body.first(), Some(Stmt::Block(h)) if *h == header);
                        if d {
                            let Some(Stmt::If { b: latch, neg, then_, .. }) = body.pop() else { unreachable!() };
                            *kind = LoopKind::DoWhile { header, latch, neg: !neg };
                            if then_ != [Stmt::Break] {
                                after = then_;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        i += 1;
        if !after.is_empty() {
            let n = after.len();
            v.splice(i..i, after);
            i += n;
        }
    }
}

/// Estrutura a função: AST (corpo principal + blocos inalcançáveis) já verificada.
pub fn structure(g: &Graph) -> Result<Vec<Stmt>> {
    let a = analyze(g);
    let mut bld = Builder { g, a: &a, stack: Vec::new(), emitted: vec![false; g.blocks.len()] };
    let mut out = bld.build(g.entry, None, 0);
    // blocos fora do grafo alcançável (código morto / só depois de armadilha): emitidos à parte,
    // todos os saltos explícitos
    for b in 0..g.blocks.len() {
        if !a.reach[b] {
            out.push(Stmt::Label(b));
            out.push(Stmt::Block(b));
            match &g.blocks[b].term {
                Term::Exit => {}
                Term::Goto(t) => out.extend(bld.branch(b, Edge::Uncond, t, None, true)),
                Term::Cond { taken, fall, .. } => {
                    let j = bld.branch(b, Edge::Taken, taken, None, true);
                    out.push(Stmt::If { b, neg: false, then_: j, else_: vec![] });
                    out.extend(bld.branch(b, Edge::Fall, fall, None, true));
                }
                Term::Switch { cases, .. } => {
                    let arms = cases.iter().enumerate().map(|(i, (_, t))| (vec![i], bld.branch(b, Edge::Case(i), t, None, true))).collect();
                    out.push(Stmt::Switch { b, arms });
                }
            }
        }
    }
    for (b, e) in bld.emitted.iter().enumerate() {
        ensure!(*e || !a.reach[b] || a.inline_exit[b], "bloco {b} alcançável não emitido");
    }
    refine_loops(g, &mut out);
    verify(g, &out, &a)?;
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Verificação independente

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Block(usize),
    Exit(usize, Edge),
    /// Cair do fim da função (`void` retornaria sem emular o `ret`): sempre erro.
    FallOff,
    Error(&'static str),
}

#[derive(Debug, Clone)]
struct K {
    follow: Target,
    brk: Option<Target>,
    cont: Option<Target>,
}

fn resolve(v: &[Stmt], i: usize, k: &K) -> Target {
    match v.get(i) {
        None => k.follow.clone(),
        Some(Stmt::Label(_)) => resolve(v, i + 1, k),
        Some(Stmt::Block(b)) | Some(Stmt::Inline(b)) => Target::Block(*b),
        Some(Stmt::If { .. }) | Some(Stmt::Switch { .. }) => Target::Error("if/switch sem o bloco do terminador"),
        Some(Stmt::Loop { kind, .. }) => match kind {
            LoopKind::For { header } | LoopKind::While { header, .. } | LoopKind::DoWhile { header, .. } => Target::Block(*header),
        },
        Some(Stmt::Goto(b)) => Target::Block(*b),
        Some(Stmt::Break) => k.brk.clone().unwrap_or(Target::Error("break fora de laço/switch")),
        Some(Stmt::Continue) => k.cont.clone().unwrap_or(Target::Error("continue fora de laço")),
        Some(Stmt::Exit { b, edge }) => Target::Exit(*b, *edge),
    }
}

#[derive(Default)]
struct Seen {
    edges: BTreeMap<(usize, Edge), Target>,
    dup_edges: usize,
    blocks: BTreeMap<usize, usize>,
    inlined: BTreeSet<usize>,
    labels: BTreeMap<usize, Vec<Target>>,
    gotos: BTreeSet<usize>,
    errors: Vec<String>,
}

impl Seen {
    fn edge(&mut self, b: usize, e: Edge, t: Target) {
        if self.edges.insert((b, e), t).is_some() {
            self.dup_edges += 1;
        }
    }
}

struct Dw {
    latch: usize,
    neg: bool,
    top: Target,
    exit: Target,
}

fn true_false(neg: bool) -> (Edge, Edge) {
    if neg { (Edge::Fall, Edge::Taken) } else { (Edge::Taken, Edge::Fall) }
}

fn walk(g: &Graph, v: &[Stmt], k: &K, dw: Option<&Dw>, s: &mut Seen) {
    for (i, st) in v.iter().enumerate() {
        match st {
            Stmt::Label(b) => {
                let t = resolve(v, i + 1, k);
                s.labels.entry(*b).or_default().push(t);
            }
            Stmt::Block(b) => {
                *s.blocks.entry(*b).or_default() += 1;
                match &g.blocks[*b].term {
                    Term::Exit => {}
                    Term::Goto(_) => s.edge(*b, Edge::Uncond, resolve(v, i + 1, k)),
                    Term::Cond { .. } => {
                        if let Some(d) = dw
                            && d.latch == *b
                            && i + 1 == v.len()
                        {
                            let (te, fe) = true_false(d.neg);
                            s.edge(*b, te, d.top.clone());
                            s.edge(*b, fe, d.exit.clone());
                        } else if let Some(Stmt::If { b: b2, neg, then_, else_ }) = v.get(i + 1)
                            && b2 == b
                        {
                            let after = K { follow: resolve(v, i + 2, k), ..k.clone() };
                            let (te, fe) = true_false(*neg);
                            s.edge(*b, te, resolve(then_, 0, &after));
                            s.edge(*b, fe, resolve(else_, 0, &after));
                        } else {
                            s.errors.push(format!("bloco {b} com desvio condicional sem if"));
                        }
                    }
                    Term::Switch { cases, .. } => {
                        if let Some(Stmt::Switch { b: b2, arms }) = v.get(i + 1)
                            && b2 == b
                        {
                            let ka = K { follow: Target::Error("queda entre cases"), brk: Some(resolve(v, i + 2, k)), cont: k.cont.clone() };
                            let mut covered = BTreeSet::new();
                            for (idx, body) in arms {
                                let t = resolve(body, 0, &ka);
                                for &c in idx {
                                    ensure_case(s, c, cases.len());
                                    covered.insert(c);
                                    s.edge(*b, Edge::Case(c), t.clone());
                                }
                                walk(g, body, &ka, None, s);
                            }
                            if covered.len() != cases.len() {
                                s.errors.push(format!("switch do bloco {b}: {} de {} casos", covered.len(), cases.len()));
                            }
                        } else {
                            s.errors.push(format!("bloco {b} com jump table sem switch"));
                        }
                    }
                }
            }
            Stmt::If { b, then_, else_, .. } => {
                if !matches!(i.checked_sub(1).map(|j| &v[j]), Some(Stmt::Block(x)) if x == b) {
                    s.errors.push(format!("if do bloco {b} não segue o bloco"));
                }
                let after = K { follow: resolve(v, i + 1, k), ..k.clone() };
                walk(g, then_, &after, None, s);
                walk(g, else_, &after, None, s);
            }
            Stmt::Switch { b, .. } => {
                if !matches!(i.checked_sub(1).map(|j| &v[j]), Some(Stmt::Block(x)) if x == b) {
                    s.errors.push(format!("switch do bloco {b} não segue o bloco"));
                }
            }
            Stmt::Loop { kind, body } => {
                let exit = resolve(v, i + 1, k);
                match kind {
                    LoopKind::For { header } => {
                        let top = Target::Block(*header);
                        let kb = K { follow: top.clone(), brk: Some(exit), cont: Some(top.clone()) };
                        if resolve(body, 0, &kb) != top {
                            s.errors.push(format!("for do cabeçalho {header} não começa nele"));
                        }
                        walk(g, body, &kb, None, s);
                    }
                    LoopKind::While { header, neg } => {
                        let top = Target::Block(*header);
                        let kb = K { follow: top.clone(), brk: Some(exit.clone()), cont: Some(top) };
                        *s.blocks.entry(*header).or_default() += 1;
                        if !g.blocks[*header].stmts.is_empty() || !matches!(g.blocks[*header].term, Term::Cond { .. }) {
                            s.errors.push(format!("while com cabeçalho {header} não vazio"));
                        }
                        let (te, fe) = true_false(*neg);
                        s.edge(*header, te, resolve(body, 0, &kb));
                        s.edge(*header, fe, exit);
                        walk(g, body, &kb, None, s);
                    }
                    LoopKind::DoWhile { header, latch, neg } => {
                        let top = Target::Block(*header);
                        let kb = K { follow: Target::Error("do-while sem latch no fim"), brk: Some(exit.clone()), cont: None };
                        if resolve(body, 0, &kb) != top {
                            s.errors.push(format!("do-while do cabeçalho {header} não começa nele"));
                        }
                        if !matches!(body.last(), Some(Stmt::Block(l)) if l == latch) {
                            s.errors.push(format!("do-while sem latch {latch} no fim"));
                        }
                        let d = Dw { latch: *latch, neg: *neg, top, exit };
                        walk(g, body, &kb, Some(&d), s);
                    }
                }
            }
            Stmt::Goto(b) => {
                s.gotos.insert(*b);
            }
            Stmt::Inline(b) => {
                s.inlined.insert(*b);
            }
            Stmt::Break | Stmt::Continue | Stmt::Exit { .. } => {}
        }
    }
}

fn ensure_case(s: &mut Seen, c: usize, n: usize) {
    if c >= n {
        s.errors.push(format!("caso {c} fora da tabela de {n}"));
    }
}

/// Confere a AST contra o CFG (ver o topo do módulo).
pub fn verify(g: &Graph, ast: &[Stmt], a: &Analysis) -> Result<()> {
    let mut s = Seen::default();
    let k = K { follow: Target::FallOff, brk: None, cont: None };
    walk(g, ast, &k, None, &mut s);
    if let Some(e) = s.errors.first() {
        bail!("estrutura: {e}");
    }
    ensure!(s.dup_edges == 0, "estrutura: aresta realizada duas vezes");
    for b in 0..g.blocks.len() {
        let n = s.blocks.get(&b).copied().unwrap_or(0);
        if a.inline_exit[b] {
            ensure!(n == 0, "estrutura: bloco de saída {b} duplicado e também emitido");
        } else {
            ensure!(n == 1, "estrutura: bloco {b} emitido {n} vezes");
        }
    }
    for &b in &s.inlined {
        ensure!(a.inline_exit[b] && matches!(g.blocks[b].term, Term::Exit), "estrutura: cópia de bloco {b} que não é saída");
    }
    // rótulos usados (goto, landing pads): exatamente um, resolvendo para o próprio bloco
    let mut need: BTreeSet<usize> = s.gotos.clone();
    need.extend(g.landing_pads.iter().copied());
    for b in need {
        let l = s.labels.get(&b).map(|v| v.as_slice()).unwrap_or(&[]);
        ensure!(l.len() == 1, "estrutura: rótulo do bloco {b} aparece {} vezes", l.len());
        ensure!(l[0] == Target::Block(b), "estrutura: rótulo do bloco {b} resolve para {:?}", l[0]);
    }
    // cada aresta do CFG realizada exatamente com o mesmo destino
    let mut expected = 0usize;
    for b in 0..g.blocks.len() {
        if a.inline_exit[b] {
            continue; // saída: sem arestas
        }
        for (e, t) in edges(g, b) {
            expected += 1;
            let want = match t {
                Tgt::Block(y) => Target::Block(*y),
                Tgt::Exit(_) => Target::Exit(b, e),
            };
            let got = s.edges.get(&(b, e));
            ensure!(got == Some(&want), "estrutura: aresta {b}/{e:?} → {got:?}, esperado {want:?}");
        }
    }
    ensure!(s.edges.len() == expected, "estrutura: {} arestas realizadas, {expected} no CFG", s.edges.len());
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Texto

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StructStats {
    pub ifs: usize,
    pub elses: usize,
    pub fors: usize,
    pub whiles: usize,
    pub do_whiles: usize,
    pub switches: usize,
    pub gotos: usize,
    pub breaks: usize,
    pub continues: usize,
    pub early_returns: usize,
    pub inlined_exits: usize,
    pub labels: usize,
}

impl StructStats {
    pub fn add(&mut self, o: &StructStats) {
        self.ifs += o.ifs;
        self.elses += o.elses;
        self.fors += o.fors;
        self.whiles += o.whiles;
        self.do_whiles += o.do_whiles;
        self.switches += o.switches;
        self.gotos += o.gotos;
        self.breaks += o.breaks;
        self.continues += o.continues;
        self.early_returns += o.early_returns;
        self.inlined_exits += o.inlined_exits;
        self.labels += o.labels;
    }
}

pub struct Renderer<'g> {
    pub g: &'g Graph,
    /// Nome do rótulo do bloco.
    pub label: &'g dyn Fn(usize) -> String,
    pub stats: StructStats,
    used_labels: BTreeSet<usize>,
    out: Vec<String>,
}

fn collect_gotos(v: &[Stmt], s: &mut BTreeSet<usize>) {
    for st in v {
        match st {
            Stmt::Goto(b) => {
                s.insert(*b);
            }
            Stmt::If { then_, else_, .. } => {
                collect_gotos(then_, s);
                collect_gotos(else_, s);
            }
            Stmt::Loop { body, .. } => collect_gotos(body, s),
            Stmt::Switch { arms, .. } => arms.iter().for_each(|a| collect_gotos(&a.1, s)),
            _ => {}
        }
    }
}

fn indent_of(l: &str) -> usize {
    l.len() - l.trim_start_matches(' ').len()
}

/// `L_x:` seguido de bloco `{ // insn ... }` → `L_x: { // insn` com o bloco no nível do rótulo
/// (forma canônica do clang-format; só espaço em branco muda).
pub fn merge_label_blocks(out: &mut Vec<String>) {
    let mut i = 0;
    while i + 1 < out.len() {
        let t = out[i].trim();
        let is_label = t.starts_with("L_") && t.ends_with(':') && !t.contains(' ');
        let nt = out[i + 1].trim_start();
        if !(is_label && (nt.starts_with("{ //") || nt == "{")) {
            i += 1;
            continue;
        }
        let li = indent_of(&out[i]);
        let bi = indent_of(&out[i + 1]);
        let close = format!("{}}}", " ".repeat(bi));
        let Some(j) = (i + 2..out.len()).find(|&k| out[k] == close) else {
            i += 1;
            continue;
        };
        // `L: { ... }` seguido de `break;`/`continue;` o clang-format junta em `} break;`: aí o
        // rótulo leva o statement nulo (`L:;`) e o bloco fica como está
        let nx = out.get(j + 1).map(|l| l.trim()).unwrap_or("");
        if nx == "break;" || nx == "continue;" {
            out[i].push(';');
            i += 1;
            continue;
        }
        let dd = bi.saturating_sub(li);
        out[i] = format!("{}{} {}", " ".repeat(li), t, nt);
        for k in i + 2..=j {
            let n = indent_of(&out[k]).min(dd);
            out[k] = out[k][n..].to_string();
        }
        out.remove(i + 1);
        i += 1;
    }
}

fn ends_in_exit(g: &Graph, v: &[Stmt]) -> bool {
    match v.last() {
        Some(Stmt::Exit { .. } | Stmt::Inline(_)) => true,
        Some(Stmt::Block(b)) => matches!(g.blocks[*b].term, Term::Exit),
        _ => false,
    }
}

impl<'g> Renderer<'g> {
    pub fn new(g: &'g Graph, label: &'g dyn Fn(usize) -> String) -> Self {
        Renderer { g, label, stats: StructStats::default(), used_labels: BTreeSet::new(), out: Vec::new() }
    }

    /// Linhas do corpo (indentação base 1 nível).
    pub fn render(mut self, ast: &[Stmt]) -> (Vec<String>, StructStats) {
        collect_gotos(ast, &mut self.used_labels);
        self.used_labels.extend(self.g.landing_pads.iter().copied());
        self.list(ast, 1);
        // rótulo seguido de `}`/outro rótulo/fim: precisa de statement (C++20, -Wpedantic)
        let n = self.out.len();
        for i in 0..n {
            if self.out[i].trim_end().ends_with(':') && self.out[i].trim_start().starts_with("L_") {
                let next = self.out.get(i + 1).map(|l| l.trim_start());
                let bad = match next {
                    None => true,
                    Some(l) => l.starts_with('}') || (l.starts_with("L_") && l.ends_with(':')) || l.starts_with("case ") || l.starts_with("default:"),
                };
                if bad {
                    self.out[i].push(';');
                }
            }
        }
        merge_label_blocks(&mut self.out);
        (self.out, self.stats)
    }

    fn ind(d: usize) -> String {
        "    ".repeat(d)
    }

    fn push(&mut self, d: usize, l: &str) {
        let mut s = Self::ind(d);
        s.push_str(l);
        self.out.push(s);
    }

    fn cond(&self, b: usize, neg: bool) -> String {
        match &self.g.blocks[b].term {
            Term::Cond { t, f, .. } => {
                if neg {
                    f.clone()
                } else {
                    t.clone()
                }
            }
            _ => "/* sem condição */ false".into(),
        }
    }

    fn exit_lines(&self, b: usize, e: Edge) -> Vec<String> {
        match edge_tgt(self.g, b, e) {
            Tgt::Exit(l) => l.clone(),
            Tgt::Block(_) => vec![],
        }
    }

    /// Statement de uma linha só (para `if (c) stmt;` / `case k: stmt;`).
    fn one_liner(&self, v: &[Stmt]) -> Option<String> {
        if v.len() != 1 {
            return None;
        }
        match &v[0] {
            Stmt::Goto(b) => Some(format!("goto {};", (self.label)(*b))),
            Stmt::Break => Some("break;".into()),
            Stmt::Continue => Some("continue;".into()),
            Stmt::Exit { b, edge } => {
                let l = self.exit_lines(*b, *edge);
                (l.len() == 1 && !l[0].contains('{')).then(|| l[0].clone())
            }
            _ => None,
        }
    }

    fn count_jump(&mut self, v: &[Stmt]) {
        if let Some(s) = v.first() {
            match s {
                Stmt::Goto(_) => self.stats.gotos += 1,
                Stmt::Break => self.stats.breaks += 1,
                Stmt::Continue => self.stats.continues += 1,
                _ => {}
            }
        }
    }

    fn list(&mut self, v: &[Stmt], d: usize) {
        for st in v {
            match st {
                Stmt::Label(b) => {
                    if self.used_labels.contains(b) {
                        self.stats.labels += 1;
                        let l = format!("{}:", (self.label)(*b));
                        self.push(d.saturating_sub(1), &l);
                    }
                }
                Stmt::Block(b) => {
                    let bi = &self.g.blocks[*b];
                    for l in bi.stmts.clone().iter().chain(bi.exit.clone().iter()) {
                        self.push(d, l);
                    }
                    if let Term::Switch { prelude, .. } = &bi.term {
                        for l in prelude.clone() {
                            self.push(d, &l);
                        }
                    }
                }
                Stmt::Inline(b) => {
                    self.stats.inlined_exits += 1;
                    let bi = &self.g.blocks[*b];
                    for l in bi.stmts.clone().iter().chain(bi.exit.clone().iter()) {
                        self.push(d, l);
                    }
                }
                Stmt::If { b, neg, then_, else_ } => {
                    self.stats.ifs += 1;
                    let c = self.cond(*b, *neg);
                    if else_.is_empty() && ends_in_exit(self.g, then_) {
                        self.stats.early_returns += 1;
                    }
                    if else_.is_empty()
                        && let Some(one) = self.one_liner(then_)
                    {
                        self.count_jump(then_);
                        self.push(d, &format!("if ({c}) {one}"));
                        continue;
                    }
                    self.push(d, &format!("if ({c}) {{"));
                    self.list(then_, d + 1);
                    if !else_.is_empty() {
                        self.stats.elses += 1;
                        self.push(d, "} else {");
                        self.list(else_, d + 1);
                    }
                    self.push(d, "}");
                }
                Stmt::Loop { kind, body } => match kind {
                    LoopKind::For { .. } => {
                        self.stats.fors += 1;
                        self.push(d, "for (;;) {");
                        self.list(body, d + 1);
                        self.push(d, "}");
                    }
                    LoopKind::While { header, neg } => {
                        self.stats.whiles += 1;
                        // condição verdadeira = aresta (`neg ? Fall : Taken`) que entra no corpo
                        let c = self.cond(*header, *neg);
                        self.push(d, &format!("while ({c}) {{"));
                        self.list(body, d + 1);
                        self.push(d, "}");
                    }
                    LoopKind::DoWhile { latch, neg, .. } => {
                        self.stats.do_whiles += 1;
                        let c = self.cond(*latch, *neg);
                        self.push(d, "do {");
                        self.list(body, d + 1);
                        self.push(d, &format!("}} while ({c});"));
                    }
                },
                Stmt::Switch { b, arms } => {
                    self.stats.switches += 1;
                    let Term::Switch { sel, cases, default, .. } = &self.g.blocks[*b].term else { continue };
                    let (sel, default, keys): (String, String, Vec<u64>) = (sel.clone(), default.clone(), cases.iter().map(|c| c.0).collect());
                    self.push(d, &format!("switch ({sel}) {{"));
                    for (idx, body) in arms {
                        let labels: Vec<String> = idx.iter().map(|&i| format!("case 0x{:x}:", keys[i])).collect();
                        // um rótulo por linha (estilo clang-format); o último leva o corpo
                        for l in &labels[..labels.len() - 1] {
                            self.push(d, l);
                        }
                        let head = labels.last().cloned().unwrap_or_default();
                        if let Some(one) = self.one_liner(body) {
                            self.count_jump(body);
                            self.push(d, &format!("{head} {one}"));
                        } else {
                            self.push(d, &format!("{head} {{"));
                            self.list(body, d + 1);
                            self.push(d, "}");
                        }
                    }
                    self.push(d, &format!("default: {default}"));
                    self.push(d, "}");
                }
                Stmt::Goto(b) => {
                    self.stats.gotos += 1;
                    let l = format!("goto {};", (self.label)(*b));
                    self.push(d, &l);
                }
                Stmt::Break => {
                    self.stats.breaks += 1;
                    self.push(d, "break;");
                }
                Stmt::Continue => {
                    self.stats.continues += 1;
                    self.push(d, "continue;");
                }
                Stmt::Exit { b, edge } => {
                    for l in self.exit_lines(*b, *edge) {
                        self.push(d, &l);
                    }
                }
            }
        }
    }
}
