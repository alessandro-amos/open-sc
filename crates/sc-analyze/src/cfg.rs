//! Descida recursiva sobre `__text`, altura de pilha estática, reconhecimento de jump tables
//! e classificação de `jmp` indireto (D2/D4).

use crate::macho::{Image, Section};
use iced_x86::{
    ConditionCode, Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess,
    OpKind, Register,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

/// Contexto global de código.
pub struct Code<'a> {
    pub img: &'a Image<'a>,
    pub text: Section,
    pub bytes: &'a [u8],
    /// Entradas de função conhecidas (ordenadas).
    pub entries: BTreeSet<u64>,
    /// stub → nome do import.
    pub stubs: &'a BTreeMap<u64, String>,
    /// slot (`__got`/`__la_symbol_ptr`) → nome do import.
    pub slots: &'a BTreeMap<u64, String>,
    /// Funções locais que não retornam (fixpoint).
    pub noreturn_local: BTreeSet<u64>,
    /// Faixas de dados conhecidas dentro de `__text` (LC_DATA_IN_CODE).
    pub dic: Vec<(u64, u64)>,
    /// Alvos de `lea [rip+X]` em `__text` vistos na rodada anterior (bases de tabela, endereços de função).
    pub lea_targets: BTreeSet<u64>,
    /// Limites de jump table fixados em `overrides.toml` (site → entradas).
    pub jt_overrides: BTreeMap<u64, u32>,
    /// LSDA por início de função (D7).
    pub eh: &'a BTreeMap<u64, crate::eh::Lsda>,
}

/// Imports que nunca retornam.
pub const NORETURN_IMPORTS: &[&str] = &[
    "___cxa_throw",
    "___cxa_rethrow",
    "__Unwind_Resume",
    "___stack_chk_fail",
    "_abort",
    "_exit",
    "__exit",
    "_longjmp",
    "_siglongjmp",
    "__longjmp",
    "___assert_rtn",
    "_pthread_exit",
    "__ZSt9terminatev",
    "___cxa_call_unexpected",
    "_objc_exception_throw",
    "_err",
    "_errx",
    "___cxa_bad_cast",
    "___cxa_bad_typeid",
    "___cxa_pure_virtual",
    "___cxa_deleted_virtual",
    "___cxa_throw_bad_array_new_length",
    "__ZNKSt3__120__vector_base_commonILb1EE20__throw_length_errorEv",
    "__ZNKSt3__121__basic_string_commonILb1EE20__throw_length_errorEv",
    "__ZNKSt3__121__basic_string_commonILb1EE20__throw_out_of_rangeEv",
];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IjmpKind {
    /// Tabela relativa (`movslq` + `add base`).
    JumpTableRel { table: u64, entries: u32, bound: &'static str },
    /// Tabela absoluta (`jmp [T + idx*8]` ou carga de 64 bits).
    JumpTableAbs { table: u64, entries: u32, bound: &'static str },
    /// `jmp reg` com altura de pilha 0 (origem do registrador, resumida).
    TailCallReg(String),
    /// `jmp [rip+slot]` em `__got`/`__la_symbol_ptr`.
    TailCallImport(String),
    /// `jmp [reg+disp]` (vtable etc.) com altura de pilha 0.
    TailCallMem,
    Unknown(String),
}

#[derive(Clone, Debug)]
pub struct Ijmp {
    pub func: u64,
    pub addr: u64,
    pub kind: IjmpKind,
    pub targets: Vec<u64>,
    pub text: String,
}

#[derive(Default)]
pub struct FuncInfo {
    pub entry: u64,
    pub insns: BTreeMap<u64, Instruction>,
    pub ijmps: Vec<Ijmp>,
    /// (site, alvo local)
    pub calls: Vec<(u64, u64)>,
    /// (site, import)
    pub import_calls: Vec<(u64, String)>,
    /// (site, alvo) de tail call direta para outra função
    pub tail_direct: Vec<(u64, u64)>,
    /// (site, import) tail call direta para stub
    pub tail_stub: Vec<(u64, String)>,
    pub has_ret: bool,
    pub anomalies: Vec<String>,
    /// (site, entrada) fallthrough para outra entrada (rótulo de asm com símbolo): tail call implícita.
    pub fallthrough: Vec<(u64, u64)>,
    /// Faixas de jump table (início, fim) usadas por esta função.
    pub tables: Vec<(u64, u64)>,
    /// lea rip-relativo cujo alvo cai em `__text`.
    pub lea_text: Vec<(u64, u64)>,
    /// Altura de pilha por instrução (None = desconhecida).
    pub heights: HashMap<u64, Option<i64>>,
    /// Faixas de call site com landing pad: (início, fim, landing pad).
    pub eh_sites: Vec<(u64, u64, u64)>,
}

impl<'a> Code<'a> {
    pub fn in_text(&self, a: u64) -> bool {
        self.text.contains(a)
    }

    fn decode_at(&self, a: u64) -> Option<Instruction> {
        if !self.in_text(a) {
            return None;
        }
        let off = (a - self.text.addr) as usize;
        let end = (off + 15).min(self.bytes.len());
        let mut d = Decoder::with_ip(64, &self.bytes[off..end], a, DecoderOptions::NONE);
        let i = d.decode();
        if i.is_invalid() { None } else { Some(i) }
    }

    pub fn next_entry_after(&self, a: u64) -> u64 {
        self.entries.range(a + 1..).next().copied().unwrap_or(self.text.end())
    }

    /// `ud2`, `int3`, nop ou início de outra função em `a` (nada executável depois de uma chamada
    /// que não retorna).
    fn is_trap_at(&self, a: u64) -> bool {
        if self.entries.contains(&a) {
            return true;
        }
        match self.decode_at(a) {
            Some(i) => matches!(i.mnemonic(), Mnemonic::Ud2 | Mnemonic::Int3 | Mnemonic::Nop),
            None => true,
        }
    }

    fn is_noreturn_target(&self, t: u64) -> bool {
        if let Some(n) = self.stubs.get(&t) {
            return NORETURN_IMPORTS.contains(&n.as_str());
        }
        self.noreturn_local.contains(&t)
    }

    /// Explora uma função a partir da entrada.
    pub fn explore(&self, entry: u64) -> FuncInfo {
        let mut f = FuncInfo { entry, ..Default::default() };
        let mut preds: HashMap<u64, Vec<u64>> = HashMap::new();
        let mut work: VecDeque<u64> = VecDeque::from([entry]);
        if let Some(l) = self.eh.get(&entry) {
            for cs in &l.call_sites {
                if cs.landing_pad != 0 {
                    f.eh_sites.push((cs.start, cs.end, cs.landing_pad));
                    work.push_back(cs.landing_pad);
                }
            }
        }
        let mut pending_ijmp: Vec<u64> = vec![];
        let mut resolved: BTreeMap<u64, Ijmp> = BTreeMap::new();
        loop {
            while let Some(start) = work.pop_front() {
                let mut a = start;
                loop {
                    if f.insns.contains_key(&a) {
                        break;
                    }
                    if a != entry && self.entries.contains(&a) && a == start {
                        // alvo de salto interno que é entrada de outra função: tratado no chamador
                    }
                    let Some(ins) = self.decode_at(a) else {
                        f.anomalies.push(format!("opcode inválido/fora de __text em {a:#x}"));
                        break;
                    };
                    f.insns.insert(a, ins);
                    let next = ins.next_ip();
                    let mut fall = false;
                    match ins.flow_control() {
                        FlowControl::Next => fall = true,
                        FlowControl::ConditionalBranch => {
                            let t = ins.near_branch_target();
                            if t != entry && self.entries.contains(&t) {
                                f.anomalies.push(format!("jcc para outra entrada em {a:#x} → {t:#x}"));
                            }
                            preds.entry(t).or_default().push(a);
                            work.push_back(t);
                            fall = true;
                        }
                        FlowControl::UnconditionalBranch => {
                            let t = ins.near_branch_target();
                            if self.stubs.contains_key(&t) {
                                f.tail_stub.push((a, self.stubs[&t].clone()));
                            } else if t != entry && self.entries.contains(&t) {
                                f.tail_direct.push((a, t));
                            } else if !self.in_text(t) {
                                f.anomalies.push(format!("jmp para fora de __text em {a:#x} → {t:#x}"));
                            } else {
                                preds.entry(t).or_default().push(a);
                                work.push_back(t);
                            }
                        }
                        FlowControl::Call => {
                            let t = ins.near_branch_target();
                            if let Some(n) = self.stubs.get(&t) {
                                f.import_calls.push((a, n.clone()));
                            } else if self.in_text(t) {
                                f.calls.push((a, t));
                                if !self.entries.contains(&t) {
                                    f.anomalies.push(format!("call para não-entrada {a:#x} → {t:#x}"));
                                }
                            } else {
                                f.anomalies.push(format!("call para fora de __text em {a:#x} → {t:#x}"));
                            }
                            // noreturn de import: o compilador sabe (segue ud2/padding). Noreturn local
                            // é inferido: se o que vem depois não é armadilha, decodifica (conservador).
                            fall = !self.is_noreturn_target(t) || (!self.stubs.contains_key(&t) && !self.is_trap_at(next));
                        }
                        FlowControl::IndirectCall => fall = true,
                        FlowControl::IndirectBranch => pending_ijmp.push(a),
                        FlowControl::Return => f.has_ret = true,
                        // int3 no meio de código (debug break) continua sob depurador; como padding, não.
                        FlowControl::Interrupt => fall = ins.mnemonic() == Mnemonic::Int3 && !self.is_trap_at(next),
                        FlowControl::Exception => {}
                        FlowControl::XbeginXabortXend => {
                            f.anomalies.push(format!("xbegin/xabort em {a:#x}"));
                        }
                    }
                    if ins.is_ip_rel_memory_operand() && ins.mnemonic() == Mnemonic::Lea {
                        let t = ins.ip_rel_memory_address();
                        if self.in_text(t) {
                            f.lea_text.push((a, t));
                        }
                    }
                    if !fall {
                        break;
                    }
                    if self.entries.contains(&next) {
                        f.fallthrough.push((a, next));
                        break;
                    }
                    preds.entry(next).or_default().push(a);
                    a = next;
                }
            }
            // arestas de exceção: cada call dentro de um call site → landing pad
            for &(s0, e0, lp) in &f.eh_sites {
                for (&a, ins) in f.insns.range(s0..e0) {
                    if matches!(ins.flow_control(), FlowControl::Call | FlowControl::IndirectCall) {
                        let v = preds.entry(lp).or_default();
                        if !v.contains(&a) {
                            v.push(a);
                        }
                    }
                }
            }
            if pending_ijmp.is_empty() {
                break;
            }
            // Resolve jumps indiretos com o CFG atual (sem tail calls ainda).
            let heights = self.stack_heights(&f, &resolved);
            for a in std::mem::take(&mut pending_ijmp) {
                let ins = f.insns[&a];
                let ij = self.classify_ijmp(&f, &preds, &heights, entry, ins);
                for &t in &ij.targets {
                    preds.entry(t).or_default().push(a);
                    work.push_back(t);
                }
                if let IjmpKind::JumpTableRel { table, entries, .. } = ij.kind {
                    f.tables.push((table, table + 4 * entries as u64));
                }
                if let IjmpKind::JumpTableAbs { table, entries, .. } = ij.kind {
                    f.tables.push((table, table + 8 * entries as u64));
                }
                resolved.insert(a, ij);
            }
        }
        f.heights = self.stack_heights(&f, &resolved);
        // Reclassifica `Unknown`/tail calls com as alturas finais (CFG completo).
        for (a, ij) in resolved.iter_mut() {
            if matches!(ij.kind, IjmpKind::Unknown(_) | IjmpKind::TailCallReg(_) | IjmpKind::TailCallMem) {
                let ins = f.insns[a];
                let nk = self.classify_ijmp(&f, &preds, &f.heights, entry, ins);
                if nk.targets.is_empty() {
                    *ij = nk;
                }
            }
        }
        f.ijmps = resolved.into_values().collect();
        f
    }

    fn successors(&self, ins: &Instruction, resolved: &BTreeMap<u64, Ijmp>, f: &FuncInfo) -> Vec<u64> {
        let a = ins.ip();
        let mut v = vec![];
        match ins.flow_control() {
            FlowControl::Next | FlowControl::IndirectCall => v.push(ins.next_ip()),
            FlowControl::Interrupt if ins.mnemonic() == Mnemonic::Int3 && !self.is_trap_at(ins.next_ip()) => v.push(ins.next_ip()),
            FlowControl::ConditionalBranch => {
                v.push(ins.near_branch_target());
                v.push(ins.next_ip());
            }
            FlowControl::UnconditionalBranch => v.push(ins.near_branch_target()),
            FlowControl::Call => {
                let t = ins.near_branch_target();
                if !self.is_noreturn_target(t) || (!self.stubs.contains_key(&t) && !self.is_trap_at(ins.next_ip())) {
                    v.push(ins.next_ip())
                }
            }
            FlowControl::IndirectBranch => {
                if let Some(ij) = resolved.get(&a) {
                    v.extend(ij.targets.iter().copied());
                }
            }
            _ => {}
        }
        if matches!(ins.flow_control(), FlowControl::Call | FlowControl::IndirectCall) {
            for &(s0, e0, lp) in &f.eh_sites {
                if a >= s0 && a < e0 {
                    v.push(lp);
                }
            }
        }
        v.retain(|t| f.insns.contains_key(t));
        v
    }

    /// Altura de pilha (rsp − rsp_entrada) antes de cada instrução, com rastreio de rbp.
    fn stack_heights(&self, f: &FuncInfo, resolved: &BTreeMap<u64, Ijmp>) -> HashMap<u64, Option<i64>> {
        #[derive(Clone, Copy, PartialEq)]
        struct St {
            h: Option<i64>,
            b: Option<i64>,
        }
        let mut st: HashMap<u64, St> = HashMap::new();
        let mut work = VecDeque::from([f.entry]);
        st.insert(f.entry, St { h: Some(0), b: None });
        let mut iters = 0usize;
        while let Some(a) = work.pop_front() {
            iters += 1;
            if iters > 4_000_000 {
                break;
            }
            let Some(ins) = f.insns.get(&a) else { continue };
            let s = st[&a];
            let o = transfer(ins, s.h, s.b);
            let out = St { h: o.0, b: o.1 };
            for t in self.successors(ins, resolved, f) {
                match st.get(&t).copied() {
                    None => {
                        st.insert(t, out);
                        work.push_back(t);
                    }
                    Some(old) => {
                        let m = St {
                            h: if old.h == out.h { old.h } else { None },
                            b: if old.b == out.b { old.b } else { None },
                        };
                        if m != old {
                            st.insert(t, m);
                            work.push_back(t);
                        }
                    }
                }
            }
        }
        st.into_iter().map(|(k, v)| (k, v.h)).collect()
    }

    fn classify_ijmp(
        &self,
        f: &FuncInfo,
        preds: &HashMap<u64, Vec<u64>>,
        heights: &HashMap<u64, Option<i64>>,
        entry: u64,
        ins: Instruction,
    ) -> Ijmp {
        let a = ins.ip();
        let text = format!("{ins}");
        let h = heights.get(&a).copied().flatten();
        let mk = |kind: IjmpKind, targets: Vec<u64>| Ijmp { func: entry, addr: a, kind, targets, text: text.clone() };
        let ev = Eval { code: self, f, preds };
        if ins.op0_kind() == OpKind::Register {
            let r = ins.op0_register().full_register();
            let sym = ev.eval(r, a, 0);
            if let Some((tbl, idx_at, idx_reg, absolute)) = match_table(&sym) {
                return self.build_table(f, preds, entry, a, tbl, idx_at, idx_reg, absolute, &text);
            }
            if h == Some(0) {
                return mk(IjmpKind::TailCallReg(sym_origin(&sym)), vec![]);
            }
            return mk(IjmpKind::Unknown(format!("jmp reg, altura={h:?}, sym={sym:?}")), vec![]);
        }
        if ins.op0_kind() == OpKind::Memory {
            if ins.is_ip_rel_memory_operand() {
                let s = ins.ip_rel_memory_address();
                if let Some(n) = self.slots.get(&s) {
                    return mk(IjmpKind::TailCallImport(n.clone()), vec![]);
                }
                if h == Some(0) {
                    // ponteiro de função em variável global (ex.: arclite)
                    return mk(IjmpKind::TailCallMem, vec![]);
                }
                return mk(IjmpKind::Unknown(format!("jmp [rip+{s:#x}] fora de slots, altura={h:?}")), vec![]);
            }
            // jmp [base + idx*8 + disp]
            if ins.memory_index() != Register::None && ins.memory_index_scale() == 8 && ins.memory_base() != Register::None {
                let b = ev.eval(ins.memory_base().full_register(), a, 0);
                if let Sym::Const(t) = b {
                    let t = t.wrapping_add(ins.memory_displacement64());
                    // tabela de ponteiros para outras funções com pilha desmontada = tail call
                    let first = self.img.u64_at(t);
                    if h == Some(0) && first.is_some_and(|x| x != entry && self.entries.contains(&x)) {
                        return mk(IjmpKind::TailCallMem, vec![]);
                    }
                    return self.build_table(f, preds, entry, a, t, a, ins.memory_index().full_register(), true, &text);
                }
            }
            if h == Some(0) {
                return mk(IjmpKind::TailCallMem, vec![]);
            }
            return mk(IjmpKind::Unknown(format!("jmp mem, altura={h:?}")), vec![]);
        }
        mk(IjmpKind::Unknown("forma de operando".into()), vec![])
    }

    #[allow(clippy::too_many_arguments)]
    fn build_table(
        &self,
        f: &FuncInfo,
        preds: &HashMap<u64, Vec<u64>>,
        entry: u64,
        a: u64,
        tbl: u64,
        idx_at: u64,
        idx_reg: Register,
        absolute: bool,
        text: &str,
    ) -> Ijmp {
        let esz = if absolute { 8 } else { 4 };
        // teto: próxima entrada de função, fim da faixa de LC_DATA_IN_CODE, próximo alvo de lea
        let mut cap = if self.in_text(tbl) { self.next_entry_after(tbl) } else { u64::MAX };
        let mut in_dic = false;
        for &(s, e) in &self.dic {
            if tbl >= s && tbl < e {
                cap = cap.min(e);
                in_dic = true;
            }
        }
        for &(_, t) in &f.lea_text {
            if t > tbl {
                cap = cap.min(t);
            }
        }
        if let Some(&t) = self.lea_targets.range(tbl + 1..).next() {
            cap = cap.min(t);
        }
        let cap_n = if cap == u64::MAX { u32::MAX } else { ((cap - tbl) / esz) as u32 };
        let fend = self.next_entry_after(entry);
        let ev = Eval { code: self, f, preds };
        let found = match self.jt_overrides.get(&a) {
            Some(&n) => Some((n, "override")),
            None => find_bound(&ev, idx_at, idx_reg),
        };
        let (n, bound) = match found {
            Some((n, how)) => {
                if n > cap_n {
                    return Ijmp {
                        func: entry,
                        addr: a,
                        kind: IjmpKind::Unknown(format!("limite {n} ({how}) > extensão {cap_n} da tabela {tbl:#x}")),
                        targets: vec![],
                        text: text.into(),
                    };
                }
                (n, how)
            }
            None if in_dic => (cap_n, "data_in_code"),
            None => {
                // heurística: lê enquanto o alvo cai dentro da função, até o teto
                let mut n = 0u32;
                while n < cap_n.min(4096) {
                    match self.table_entry(tbl, n, absolute) {
                        Some(t) if t >= entry && t < fend => n += 1,
                        _ => break,
                    }
                }
                (n, "heuristica")
            }
        };
        let mut targets = vec![];
        for k in 0..n {
            match self.table_entry(tbl, k, absolute) {
                Some(t) if self.in_text(t) => targets.push(t),
                t => {
                    return Ijmp {
                        func: entry,
                        addr: a,
                        kind: IjmpKind::Unknown(format!("entrada {k} da tabela {tbl:#x} inválida: {t:?}")),
                        targets: vec![],
                        text: text.into(),
                    };
                }
            }
        }
        targets.sort();
        targets.dedup();
        let kind = if absolute {
            IjmpKind::JumpTableAbs { table: tbl, entries: n, bound }
        } else {
            IjmpKind::JumpTableRel { table: tbl, entries: n, bound }
        };
        Ijmp { func: entry, addr: a, kind, targets, text: text.into() }
    }

    /// Alvo da entrada `k` de uma jump table (relativa: `tbl + i32`, absoluta: `u64`).
    pub fn table_entry(&self, tbl: u64, k: u32, absolute: bool) -> Option<u64> {
        if absolute {
            self.img.u64_at(tbl + 8 * k as u64)
        } else {
            let v = self.img.u32_at(tbl + 4 * k as u64)? as i32 as i64;
            Some(tbl.wrapping_add(v as u64))
        }
    }
}

/// Efeito de uma instrução sobre (altura, rbp_off).
fn transfer(ins: &Instruction, h: Option<i64>, b: Option<i64>) -> (Option<i64>, Option<i64>) {
    use Mnemonic as M;
    let op0r = if ins.op_count() > 0 && ins.op0_kind() == OpKind::Register { ins.op0_register() } else { Register::None };
    let op1r = if ins.op_count() > 1 && ins.op1_kind() == OpKind::Register { ins.op1_register() } else { Register::None };
    let imm1 = || -> Option<i64> {
        if ins.op_count() > 1 && matches!(ins.op1_kind(), OpKind::Immediate8to64 | OpKind::Immediate32to64 | OpKind::Immediate8 | OpKind::Immediate32) {
            Some(ins.immediate(1) as i64)
        } else {
            None
        }
    };
    match ins.mnemonic() {
        M::Push => return (h.map(|x| x - if ins.op0_kind() == OpKind::Register && op0r.size() == 2 { 2 } else { 8 }), b),
        M::Pushfq => return (h.map(|x| x - 8), b),
        M::Popfq => return (h.map(|x| x + 8), b),
        M::Pop => {
            let nb = if op0r == Register::RBP { None } else { b };
            return (h.map(|x| x + 8), nb);
        }
        M::Leave => return (b.map(|x| x + 8), None),
        _ => {}
    }
    let mut nh = h;
    let mut nb = b;
    if op0r == Register::RSP {
        nh = match ins.mnemonic() {
            M::Sub => imm1().and_then(|i| h.map(|x| x - i)),
            M::Add => imm1().and_then(|i| h.map(|x| x + i)),
            M::Mov if op1r == Register::RBP => b,
            M::Lea => {
                let d = ins.memory_displacement64() as i64;
                if ins.memory_index() != Register::None {
                    None
                } else if ins.memory_base() == Register::RSP {
                    h.map(|x| x + d)
                } else if ins.memory_base() == Register::RBP {
                    b.map(|x| x + d)
                } else {
                    None
                }
            }
            _ => None,
        };
    } else if op0r == Register::RBP || op0r == Register::EBP || op0r == Register::BP {
        nb = match ins.mnemonic() {
            M::Mov if op1r == Register::RSP => h,
            M::Lea if ins.memory_base() == Register::RSP && ins.memory_index() == Register::None => {
                h.map(|x| x + ins.memory_displacement64() as i64)
            }
            M::Cmp | M::Test | M::Bt => b,
            _ => None,
        };
    }
    (nh, nb)
}

/// Expressão simbólica para reconhecer jump tables.
#[derive(Clone, Debug, PartialEq)]
pub enum Sym {
    Const(u64),
    /// movsxd r, dword [base + idx*4] — (base, local da carga, registrador de índice)
    Load32s(Box<Sym>, u64, Register),
    /// mov r, qword [base + idx*8 + disp]
    Load64(Box<Sym>, u64, Register, u64),
    Add(Box<Sym>, Box<Sym>),
    Unknown(String),
}

fn match_table(s: &Sym) -> Option<(u64, u64, Register, bool)> {
    match s {
        Sym::Add(x, y) => {
            for (l, c) in [(x, y), (y, x)] {
                if let (Sym::Load32s(base, at, idx), Sym::Const(t)) = (l.as_ref(), c.as_ref()) {
                    if let Sym::Const(tb) = base.as_ref() {
                        if tb == t {
                            return Some((*t, *at, *idx, false));
                        }
                    }
                }
            }
            None
        }
        Sym::Load64(base, at, idx, disp) => {
            if let Sym::Const(t) = base.as_ref() {
                return Some((t.wrapping_add(*disp), *at, *idx, true));
            }
            None
        }
        _ => None,
    }
}

struct Eval<'c, 'a> {
    code: &'c Code<'a>,
    f: &'c FuncInfo,
    preds: &'c HashMap<u64, Vec<u64>>,
}

const CALLER_SAVED: &[Register] = &[
    Register::RAX,
    Register::RCX,
    Register::RDX,
    Register::RSI,
    Register::RDI,
    Register::R8,
    Register::R9,
    Register::R10,
    Register::R11,
];

pub fn writes_reg(ins: &Instruction, r: Register) -> bool {
    if matches!(ins.flow_control(), FlowControl::Call | FlowControl::IndirectCall) {
        return CALLER_SAVED.contains(&r);
    }
    let mut fac = InstructionInfoFactory::new();
    let info = fac.info(ins);
    info.used_registers().iter().any(|u| {
        u.register().full_register() == r
            && matches!(u.access(), OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite)
    })
}

impl Eval<'_, '_> {
    /// Definições alcançáveis de `r` antes da instrução `at`.
    fn defs(&self, r: Register, at: u64) -> Result<Vec<u64>, String> {
        self.defs_where(at, |ins| writes_reg(ins, r), &format!("{r:?}"))
    }

    fn defs_where(&self, at: u64, w: impl Fn(&Instruction) -> bool, what: &str) -> Result<Vec<u64>, String> {
        let r = what;
        let mut out = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut q: VecDeque<u64> = self.preds.get(&at).cloned().unwrap_or_default().into();
        if q.is_empty() {
            return Err("sem predecessor".into());
        }
        while let Some(p) = q.pop_front() {
            if !seen.insert(p) {
                continue;
            }
            if seen.len() > 20_000 {
                return Err("busca grande demais".into());
            }
            let ins = &self.f.insns[&p];
            if w(ins) {
                out.insert(p);
                continue;
            }
            match self.preds.get(&p) {
                Some(v) if !v.is_empty() => q.extend(v.iter().copied()),
                _ => {
                    if p == self.f.entry {
                        return Err(format!("{r} chega da entrada (argumento)"));
                    }
                }
            }
        }
        Ok(out.into_iter().collect())
    }

    fn eval(&self, r: Register, at: u64, depth: u32) -> Sym {
        if depth > 12 {
            return Sym::Unknown("profundidade".into());
        }
        let defs = match self.defs(r, at) {
            Ok(d) => d,
            Err(e) => return Sym::Unknown(e),
        };
        if defs.is_empty() {
            return Sym::Unknown("sem definição".into());
        }
        let mut res: Option<Sym> = None;
        for d in defs {
            let s = self.eval_def(r, d, depth);
            match &res {
                None => res = Some(s),
                Some(prev) if *prev == s => {}
                Some(_) => return Sym::Unknown("definições divergentes".into()),
            }
        }
        res.unwrap()
    }

    fn eval_def(&self, r: Register, d: u64, depth: u32) -> Sym {
        let ins = &self.f.insns[&d];
        use Mnemonic as M;
        let op0 = if ins.op_count() > 0 && ins.op0_kind() == OpKind::Register { ins.op0_register() } else { Register::None };
        if op0.full_register() != r {
            return Sym::Unknown(format!("def implícita {ins}"));
        }
        let op1k = if ins.op_count() > 1 { ins.op1_kind() } else { OpKind::Register };
        match ins.mnemonic() {
            M::Lea if ins.is_ip_rel_memory_operand() => Sym::Const(ins.ip_rel_memory_address()),
            M::Mov if op1k == OpKind::Register && ins.op1_register().size() == op0.size() && op0.size() >= 4 => {
                self.eval(ins.op1_register().full_register(), d, depth + 1)
            }
            M::Movsxd | M::Mov if op1k == OpKind::Memory => {
                let base = ins.memory_base();
                let idx = ins.memory_index();
                let scale = ins.memory_index_scale();
                if base == Register::None || base == Register::RIP {
                    return Sym::Unknown(format!("carga sem base {ins}"));
                }
                let bsym = self.eval(base.full_register(), d, depth + 1);
                if ins.mnemonic() == M::Movsxd && scale == 4 && idx != Register::None && ins.memory_displacement64() == 0 {
                    return Sym::Load32s(Box::new(bsym), d, idx.full_register());
                }
                if ins.mnemonic() == M::Mov && op0.size() == 8 && scale == 8 && idx != Register::None {
                    return Sym::Load64(Box::new(bsym), d, idx.full_register(), ins.memory_displacement64());
                }
                Sym::Unknown(format!("carga {ins}"))
            }
            M::Add if op1k == OpKind::Register && op0.size() == 8 => {
                let x = self.eval(r, d, depth + 1);
                let y = self.eval(ins.op1_register().full_register(), d, depth + 1);
                Sym::Add(Box::new(x), Box::new(y))
            }
            _ => {
                let _ = self.code;
                Sym::Unknown(format!("{ins}"))
            }
        }
    }
}

/// Local que contém o valor do índice: registrador ou slot de pilha `[rbp/rsp + disp]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Loc {
    Reg(Register),
    Slot(Register, i64),
}

#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Aliases {
    locs: Vec<Loc>,
    /// Máscaras `and imm` atravessadas (idx = loc & m).
    masks: Vec<u64>,
}

fn slot_of(ins: &Instruction) -> Option<Loc> {
    let b = ins.memory_base();
    if (b == Register::RBP || b == Register::RSP) && ins.memory_index() == Register::None {
        Some(Loc::Slot(b, ins.memory_displacement64() as i64))
    } else {
        None
    }
}

fn mem_operand_index(ins: &Instruction) -> Option<u32> {
    (0..ins.op_count()).find(|&i| ins.op_kind(i) == OpKind::Memory)
}

/// Escreve o slot? (qualquer escrita em memória com a mesma base/deslocamento)
fn writes_slot(ins: &Instruction, s: Loc) -> bool {
    let Some(mi) = mem_operand_index(ins) else { return false };
    if slot_of(ins) != Some(s) {
        return false;
    }
    let mut fac = InstructionInfoFactory::new();
    let info = fac.info(ins);
    let _ = mi;
    info.used_memory().iter().any(|m| {
        matches!(m.access(), OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite)
    })
}

/// Aplica (para trás) o efeito de `ins` sobre os locais do índice. Devolve `false` se nenhum resta.
fn alias_transfer(ins: &Instruction, al: &mut Aliases, fallback: &mut Option<(u32, &'static str)>) -> bool {
    let mut fb = |n: u32, how: &'static str| {
        if fallback.is_none_or(|(m, _)| n < m) {
            *fallback = Some((n, how));
        }
    };
    let m = ins.mnemonic();
    let op1k = if ins.op_count() > 1 { ins.op1_kind() } else { OpKind::Register };
    let op1 = if op1k == OpKind::Register && ins.op_count() > 1 { ins.op1_register() } else { Register::None };
    let mut out: Vec<Loc> = vec![];
    for &loc in &al.locs {
        match loc {
            Loc::Reg(r) => {
                if !writes_reg(ins, r) {
                    out.push(loc);
                    continue;
                }
                if m == Mnemonic::And && is_imm(op1k) {
                    let imm = ins.immediate(1) & reg_mask(ins.op0_register());
                    if imm < 65536 {
                        fb(imm as u32 + 1, "and");
                    }
                    if !al.masks.contains(&imm) {
                        al.masks.push(imm);
                    }
                    out.push(loc); // (r & imm) <= r
                    continue;
                }
                if m == Mnemonic::Movzx && op1k == OpKind::Memory && ins.memory_size().size() == 1 {
                    fb(256, "movzx8");
                    continue;
                }
                if m == Mnemonic::Movzx && op1 != Register::None && op1.size() == 1 {
                    fb(256, "movzx8");
                }
                if matches!(m, Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Movsxd | Mnemonic::Movsx) {
                    if op1 != Register::None {
                        out.push(Loc::Reg(op1.full_register()));
                        continue;
                    }
                    if op1k == OpKind::Memory {
                        if let Some(s) = slot_of(ins) {
                            out.push(s);
                            continue;
                        }
                    }
                }
                // outra definição: o local morre
            }
            Loc::Slot(..) => {
                if !writes_slot(ins, loc) {
                    out.push(loc);
                    continue;
                }
                if m == Mnemonic::Mov && op1 != Register::None && ins.op0_kind() == OpKind::Memory {
                    out.push(Loc::Reg(op1.full_register()));
                }
            }
        }
    }
    // rsp/rbp alterados invalidam slots relativos a eles
    if writes_reg(ins, Register::RSP) {
        out.retain(|l| !matches!(l, Loc::Slot(Register::RSP, _)));
    }
    if writes_reg(ins, Register::RBP) {
        out.retain(|l| !matches!(l, Loc::Slot(Register::RBP, _)));
    }
    out.sort();
    out.dedup();
    al.locs = out;
    !al.locs.is_empty()
}

/// Procura o limite do índice andando para trás a partir da carga:
/// `cmp`/`sub idx, imm` + `ja`/`jae`/`jbe`/`jb` (por igualdade de expressão), com `and idx, imm`
/// e `movzx idx, byte` como limites reserva.
fn find_bound(ev: &Eval, load_at: u64, idx: Register) -> Option<(u32, &'static str)> {
    let f = ev.f;
    let preds = ev.preds;
    let start = Aliases { locs: vec![Loc::Reg(idx)], masks: vec![] };
    let mut q: VecDeque<(u64, Aliases)> = VecDeque::from([(load_at, start)]);
    let mut seen = BTreeSet::new();
    let mut fallback: Option<(u32, &'static str)> = None;
    while let Some((cur, al)) = q.pop_front() {
        if !seen.insert((cur, al.clone())) || seen.len() > 1024 {
            continue;
        }
        let Some(ps) = preds.get(&cur) else { continue };
        for &p in ps {
            let ins = &f.insns[&p];
            if ins.flow_control() == FlowControl::ConditionalBranch {
                let taken = ins.near_branch_target() == cur && ins.next_ip() != cur;
                if let Some(n) = guard_bound(ev, p, ins.condition_code(), taken, &al) {
                    let n = fallback.map_or(n, |(m, _)| n.min(m));
                    return Some((n, "cmp"));
                }
                q.push_back((p, al.clone()));
                continue;
            }
            let mut a2 = al.clone();
            let mut fb2 = fallback;
            let alive = alias_transfer(ins, &mut a2, &mut fb2);
            fallback = fb2;
            if alive {
                q.push_back((p, a2));
            }
        }
    }
    fallback
}

fn is_imm(k: OpKind) -> bool {
    matches!(
        k,
        OpKind::Immediate8
            | OpKind::Immediate8to16
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate32to64
    )
}

fn reg_mask(r: Register) -> u64 {
    match r.size() {
        1 => 0xff,
        2 => 0xffff,
        4 => 0xffff_ffff,
        _ => u64::MAX,
    }
}

/// Expressão de valor para comparar registradores num ponto (cópias e extensões resolvidas).
#[derive(Clone, Debug, PartialEq, Eq)]
enum VExpr {
    Def(u64),
    Entry(Register),
    And(Box<VExpr>, u64),
    Opaque,
}

fn vexpr_loc(ev: &Eval, loc: Loc, at: u64, depth: u32) -> VExpr {
    if depth > 16 {
        return VExpr::Opaque;
    }
    let res = match loc {
        Loc::Reg(r) => ev.defs(r, at),
        Loc::Slot(..) => ev.defs_where(
            at,
            |ins| writes_slot(ins, loc) || (matches!(loc, Loc::Slot(Register::RSP, _)) && writes_reg(ins, Register::RSP)),
            "slot",
        ),
    };
    let d = match res {
        Ok(d) if d.len() == 1 => d,
        Err(e) if e.contains("entrada") => {
            return match loc {
                Loc::Reg(r) => VExpr::Entry(r),
                _ => VExpr::Opaque,
            };
        }
        _ => return VExpr::Opaque,
    };
    let ins = &ev.f.insns[&d[0]];
    let op1k = if ins.op_count() > 1 { ins.op1_kind() } else { OpKind::Register };
    let op1 = if op1k == OpKind::Register && ins.op_count() > 1 { ins.op1_register() } else { Register::None };
    match (loc, ins.mnemonic()) {
        (Loc::Slot(..), Mnemonic::Mov) if ins.op0_kind() == OpKind::Memory && op1 != Register::None => {
            vexpr_loc(ev, Loc::Reg(op1.full_register()), d[0], depth + 1)
        }
        (Loc::Slot(..), _) => VExpr::Opaque,
        (Loc::Reg(_), Mnemonic::Mov | Mnemonic::Movzx) if op1 != Register::None => {
            vexpr_loc(ev, Loc::Reg(op1.full_register()), d[0], depth + 1)
        }
        (Loc::Reg(_), Mnemonic::Mov | Mnemonic::Movzx) if op1k == OpKind::Memory => match slot_of(ins) {
            Some(s) => vexpr_loc(ev, s, d[0], depth + 1),
            None => VExpr::Def(d[0]),
        },
        (Loc::Reg(r), Mnemonic::And) if is_imm(op1k) => {
            let imm = ins.immediate(1) & reg_mask(ins.op0_register());
            VExpr::And(Box::new(vexpr_loc(ev, Loc::Reg(r), d[0], depth + 1)), imm)
        }
        _ => VExpr::Def(d[0]),
    }
}

/// Anda do `jcc` para trás até a instrução que define as flags (aplicando o efeito sobre os
/// locais do índice no caminho) e, se for `cmp`/`sub loc, imm`, devolve o número de entradas.
fn guard_bound(ev: &Eval, jcc: u64, cc: ConditionCode, taken: bool, al: &Aliases) -> Option<u32> {
    let f = ev.f;
    let preds = ev.preds;
    let mut al = al.clone();
    let mut cur = jcc;
    let mut dummy = None;
    for _ in 0..24 {
        let ps = preds.get(&cur)?;
        if ps.len() != 1 {
            return None;
        }
        let p = ps[0];
        let ins = &f.insns[&p];
        if ins.rflags_modified() == 0 {
            if !alias_transfer(ins, &mut al, &mut dummy) {
                return None;
            }
            cur = p;
            continue;
        }
        if !matches!(ins.mnemonic(), Mnemonic::Cmp | Mnemonic::Sub) || !is_imm(ins.op1_kind()) {
            return None;
        }
        let (loc, width_mask) = match ins.op0_kind() {
            OpKind::Register => (Loc::Reg(ins.op0_register().full_register()), reg_mask(ins.op0_register())),
            OpKind::Memory => {
                let s = slot_of(ins)?;
                let sz = ins.memory_size().size();
                (s, if sz >= 8 { u64::MAX } else { (1u64 << (8 * sz)) - 1 })
            }
            _ => return None,
        };
        if !al.locs.contains(&loc) {
            // igualdade de expressão no ponto do cmp
            let ce = vexpr_loc(ev, loc, p, 0);
            let same = |l: &Loc| {
                let e = vexpr_loc(ev, *l, p, 0);
                e == ce || al.masks.iter().any(|&m| VExpr::And(Box::new(e.clone()), m) == ce)
            };
            if ce == VExpr::Opaque || !al.locs.iter().any(same) {
                return None;
            }
        }
        let imm = ins.immediate(1) & width_mask;
        use ConditionCode as C;
        let n = match (cc, taken) {
            (C::a, false) | (C::be, true) => imm + 1,
            (C::ae, false) | (C::b, true) => imm,
            _ => return None,
        };
        if n == 0 || n > 65536 {
            return None;
        }
        return Some(n as u32);
    }
    None
}

/// Resumo da origem de um registrador usado em `jmp reg`.
fn sym_origin(s: &Sym) -> String {
    match s {
        Sym::Const(c) => format!("const {c:#x}"),
        Sym::Unknown(u) => {
            let u = u.trim();
            if u.starts_with("mov ") || u.starts_with("lea ") {
                u.to_string()
            } else {
                u.to_string()
            }
        }
        other => format!("{other:?}"),
    }
}
