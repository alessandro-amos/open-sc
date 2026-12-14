//! Fase 5, Passo 5.2b — `emit --typed --native-sig`: corpo C++ com registradores guest como
//! **variáveis locais**, assinatura nativa (`static uint64_t Classe_Metodo(CpuCtx *ctx, uint64_t
//! self, ...)`), sem prólogo/epílogo (`push`/`pop` de callee-saved, `rbp = rsp`, `rsp -= K`) e
//! chamadas com argumentos (`rax = sc::call(ctx, sc_fn_X, ret, rdi, rsi)`), mais um adaptador de
//! borda `extern "C" void sc_fn_<hex>(CpuCtx *ctx)` (o mesmo símbolo do clássico: dispatch D4,
//! `dispatch_table.cpp` e chamadores não mudam).
//!
//! Elegibilidade por função (senão a função sai no `--typed` normal, byte a byte):
//! - estruturada pelo `--typed`; sem `setjmp`/`longjmp` (D6), sem LSDA/landing pad (D7), sem tail
//!   call (`jmp` para outra função / indireto), sem `ret imm16`;
//! - **frame provado** por interpretação simbólica do prólogo/epílogo ([`frame`]): `push` de
//!   callee-saved com o valor da entrada, `push rbp; mov rbp, rsp`, `sub/add rsp, imm`,
//!   `lea rsp, [rbp-N]`, `leave`, `pop` que restaura o mesmo registrador; em todo `ret` a
//!   altura volta a 0 e `rbx/rbp/r12-r15` têm o valor da entrada; nas junções altura, frame
//!   pointer e slots iguais (callee-saved intactos = interseção, até o ponto fixo);
//! - `rsp`/`rbp` (com frame pointer) só como **base de memória**: o acesso vira `sp + K` (`sp` =
//!   rsp da entrada, parâmetro passado pelo adaptador; mesmos endereços do original), sem red
//!   zone (abaixo do rsp corrente) e sem tocar os slots dos `push` eliminados;
//! - todos os `call` na mesma altura de pilha `D` (o adaptador faz `ctx->rsp -= D`: os chamados
//!   recebem exatamente o mesmo `rsp` do original, com o mesmo alinhamento).
//!
//! Semântica (D2/D5/D6 inalterados):
//! - GPRs viram locais `uint64_t`; os lidos antes de escritos (liveness **por partes** `[0:8)
//!   [8:16) [16:32) [32:64)` sobre o CFG, modelo do `iced-x86`) são **parâmetros**;
//!   `xmm`/`mxcsr`/x87/flags continuam no `CpuCtx` (exato por construção);
//! - callee-saved nunca tocam o `CpuCtx` (o original os restaurava: o `ctx` termina igual);
//! - antes de cada `call`, todo registrador caller-saved escrito desde o último `call` vai para o
//!   `ctx` (argumentos posicionais `rdi, rsi, rdx, rcx, r8, r9` + `ctx->rax/r10/r11 = ...`); depois,
//!   todo caller-saved lido antes de escrito é relido do `ctx` (`rax = sc::call(...)`);
//! - no `ret`: `rax` (se a função escreve `rax`; partes nunca escritas em caminho algum ficam com
//!   o valor da entrada pelo adaptador → `uint8_t`/`uint16_t`) e os registradores que algum
//!   chamador lê depois do retorno ([`NativeGlobal`]), só os escritos desde o último `call`.
//!   Prova global: chamadas diretas **exatas** (por partes, ponto fixo nas tail calls e nos
//!   `call; ...; ret`); chamadas indiretas pela **ABI SysV** (só `rax`/`rdx` carregam retorno; o
//!   que se lê além disso é lixo, ex.: `mov cl, 1; mov eax, ecx` depois de uma vcall), exigidas
//!   só das funções de endereço tomado (rebase em dados, `__mod_init_func`, `lea [rip+f]`).

use super::GPR64;
use crate::annotate::Annotations;
use crate::lift::cfg::{self, Dest, Flow, FuncCfg};
use crate::lift::liveness::Flags;
use crate::lift::program::Program;
use crate::split;
use anyhow::{Result, bail};
use iced_x86::{Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};
use std::collections::{BTreeMap, BTreeSet};

pub type Regs = u16;

pub const NAMES: [&str; 16] = ["rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"];
pub const RAX: usize = 0;
pub const RCX: usize = 1;
pub const RDX: usize = 2;
pub const RBX: usize = 3;
pub const RSP: usize = 4;
pub const RBP: usize = 5;
pub const RSI: usize = 6;
pub const RDI: usize = 7;
pub const R8: usize = 8;
pub const R9: usize = 9;
pub const R10: usize = 10;
pub const R11: usize = 11;
pub const R12: usize = 12;
pub const R13: usize = 13;
pub const R14: usize = 14;
pub const R15: usize = 15;

pub const fn bit(i: usize) -> Regs {
    1 << i
}
pub const CALLEE: Regs = bit(RBX) | bit(RBP) | bit(R12) | bit(R13) | bit(R14) | bit(R15);
pub const CALLER: Regs = bit(RAX) | bit(RCX) | bit(RDX) | bit(RSI) | bit(RDI) | bit(R8) | bit(R9) | bit(R10) | bit(R11);
/// Registradores de retorno SysV: o que um call indireto pode exigir do chamado.
pub const IND_ABI: Regs = bit(RAX) | bit(RDX);
/// Ordem SysV dos argumentos inteiros.
pub const ARGS: [usize; 6] = [RDI, RSI, RDX, RCX, R8, R9];
/// Ordem dos parâmetros nativos: argumentos SysV, depois os demais na ordem do `CpuCtx`.
pub const PARAM_ORDER: [usize; 15] = [RDI, RSI, RDX, RCX, R8, R9, RAX, RBX, RBP, R10, R11, R12, R13, R14, R15];

/// Partes de GPR: 4 bits por registrador (`[0:8) [8:16) [16:32) [32:64)`).
pub type Parts = u64;

pub const fn pbit(r: usize) -> Parts {
    0xF << (4 * r)
}

pub fn parts_of(m: Regs) -> Parts {
    regs_iter(m).fold(0, |a, r| a | pbit(r))
}

pub fn regs_of(p: Parts) -> Regs {
    (0..16).filter(|r| p & pbit(*r) != 0).fold(0, |a, r| a | bit(r))
}

/// Máscara (4 bits) das partes de um registrador lido/escrito com a largura de `reg`.
pub fn sub_parts(reg: Register, write: bool) -> u8 {
    match reg.size() {
        1 => {
            if matches!(reg, Register::AH | Register::CH | Register::DH | Register::BH) {
                0b0010
            } else {
                0b0001
            }
        }
        2 => 0b0011,
        4 => {
            if write {
                0b1111
            } else {
                0b0111
            }
        }
        _ => 0b1111,
    }
}

pub fn idx(r: Register) -> Option<usize> {
    if !r.is_gpr() {
        return None;
    }
    let f = r.full_register();
    GPR64.iter().position(|x| *x == f)
}

pub fn regs_iter(m: Regs) -> impl Iterator<Item = usize> {
    (0..16).filter(move |i| m & bit(*i) != 0)
}

pub fn names_of(m: Regs) -> String {
    let v: Vec<&str> = regs_iter(m).map(|i| NAMES[i]).collect();
    if v.is_empty() { "-".into() } else { v.join(",") }
}

/// Leitura/escrita de GPRs por instrução (`iced-x86`, arquitetural).
pub struct Rw {
    fac: InstructionInfoFactory,
}

impl Default for Rw {
    fn default() -> Self {
        Rw { fac: InstructionInfoFactory::new() }
    }
}

impl Rw {
    /// (lidos, escritos). Escrita de 8/16 bits também lê (os bits altos são preservados);
    /// `xor/sub r, r` (32/64) só escreve (resultado 0, independe do valor).
    pub fn rw(&mut self, ins: &Instruction) -> (Regs, Regs) {
        if matches!(ins.mnemonic(), Mnemonic::Xor | Mnemonic::Sub)
            && ins.op_count() == 2
            && ins.op_kind(0) == OpKind::Register
            && ins.op_kind(1) == OpKind::Register
            && ins.op0_register() == ins.op1_register()
            && matches!(ins.op0_register().size(), 4 | 8)
            && let Some(i) = idx(ins.op0_register())
        {
            return (0, bit(i));
        }
        let info = self.fac.info(ins);
        let (mut r, mut w) = (0, 0);
        for u in info.used_registers() {
            let Some(i) = idx(u.register()) else { continue };
            let partial = u.register().size() < 4;
            match u.access() {
                OpAccess::Read | OpAccess::CondRead => r |= bit(i),
                OpAccess::Write => {
                    w |= bit(i);
                    if partial {
                        r |= bit(i);
                    }
                }
                OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite => {
                    r |= bit(i);
                    w |= bit(i);
                }
                _ => {}
            }
        }
        (r, w)
    }

    /// Por partes (`[0:8) [8:16) [16:32) [32:64)` de cada GPR): (lidos, escritos com certeza,
    /// talvez escritos). Escrita de 32/64 bits cobre as 4 partes (extensão com zero); escrita
    /// condicional não mata (lê as partes que talvez escreva). `skip_base`: o registrador base do
    /// operando de memória não conta como leitura (acesso ao frame reescrito como `sp + K`).
    pub fn rwp(&mut self, ins: &Instruction, skip_base: bool) -> (Parts, Parts, Parts) {
        if matches!(ins.mnemonic(), Mnemonic::Xor | Mnemonic::Sub)
            && ins.op_count() == 2
            && ins.op_kind(0) == OpKind::Register
            && ins.op_kind(1) == OpKind::Register
            && ins.op0_register() == ins.op1_register()
            && matches!(ins.op0_register().size(), 4 | 8)
            && let Some(i) = idx(ins.op0_register())
        {
            return (0, pbit(i), pbit(i));
        }
        let base = ins.memory_base();
        let info = self.fac.info(ins);
        let (mut r, mut w, mut mw) = (0, 0, 0);
        for u in info.used_registers() {
            let Some(i) = idx(u.register()) else { continue };
            let sh = 4 * i;
            let rp = (sub_parts(u.register(), false) as Parts) << sh;
            let wp = (sub_parts(u.register(), true) as Parts) << sh;
            match u.access() {
                OpAccess::Read | OpAccess::CondRead => {
                    if !(skip_base && u.access() == OpAccess::Read && u.register() == base) {
                        r |= rp;
                    }
                }
                OpAccess::Write => {
                    w |= wp;
                    mw |= wp;
                }
                OpAccess::ReadWrite => {
                    r |= rp;
                    w |= wp;
                    mw |= wp;
                }
                OpAccess::CondWrite | OpAccess::ReadCondWrite => {
                    r |= rp | wp;
                    mw |= wp;
                }
                _ => {}
            }
        }
        (r, w, mw)
    }

    /// Versão por registrador de [`Rw::rw`] ignorando o registrador base da memória.
    pub fn rw_nobase(&mut self, ins: &Instruction) -> (Regs, Regs) {
        let (r, w) = self.rw(ins);
        let base = ins.memory_base();
        let Some(b) = idx(base) else { return (r, w) };
        let info = self.fac.info(ins);
        let other = info.used_registers().iter().any(|u| idx(u.register()) == Some(b) && !(u.access() == OpAccess::Read && u.register() == base));
        if other { (r, w) } else { (r & !bit(b), w) }
    }

    /// A instrução acessa memória (operando explícito ou implícito: push/pop/string/call)?
    pub fn touches_memory(&mut self, ins: &Instruction) -> bool {
        (0..ins.op_count()).any(|k| ins.op_kind(k) == OpKind::Memory) || !self.fac.info(ins).used_memory().is_empty()
    }
}

// ---------------------------------------------------------------------------------------------
// Prova global: registradores caller-saved lidos pelos chamadores depois do retorno.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallTgt {
    Func(u64),
    Ind,
    Import,
}

#[derive(Debug, Clone, Default)]
struct Summary {
    /// (alvo, lidos depois do call antes de escritos, que chegam ao `ret` sem escrita/call).
    calls: Vec<(CallTgt, Regs, Regs)>,
    tails: Vec<CallTgt>,
    /// Inícios de função referenciados pelo código sem ser alvo de call/jmp direto
    /// (`lea r, [rip+f]`, imediato): candidatos a chamada indireta.
    refs: Vec<u64>,
    /// Frame provado e nenhum acesso (nem `lea`) a `sp + K` com K ≥ 0: não lê argumentos de pilha.
    no_stack_args: bool,
}

#[derive(Debug, Clone, Default)]
pub struct NativeGlobal {
    /// Função → caller-saved que algum chamador lê depois do retorno (sempre inclui `rax`).
    pub ret: BTreeMap<u64, Regs>,
    /// Lidos depois de algum `call` indireto (valem para toda função de endereço tomado).
    pub ind: Regs,
    /// Funções de endereço tomado (ponteiro em dados, `__mod_init_func`, `lea [rip+f]`); `None` =
    /// todas.
    pub taken: Option<BTreeSet<u64>>,
    /// N3 (auditoria pré-Rust): funções de fronteira — chamadas/referenciadas por código fora do
    /// conjunto provado (`src/manual`, override, crate Rust futura). Quem as chama pode ler qualquer
    /// caller-saved do `ctx` depois do retorno: devolvem todos ([`CALLER`]).
    pub boundary: BTreeSet<u64>,
    /// Funções que provadamente não leem argumentos de pilha (`push` de alinhamento antes de
    /// chamá-las não precisa ir para a memória).
    pub no_stack_args: BTreeSet<u64>,
    /// Nome C++ (único) da função nativa.
    pub names: BTreeMap<u64, String>,
    /// Diagnóstico: call sites, sites que leem algo além de `rax`, contagem por registrador.
    pub sites: usize,
    pub sites_beyond_rax: usize,
    pub per_reg: [usize; 16],
    pub cfg_errors: usize,
}

impl NativeGlobal {
    /// Registradores (além de `rax`) que a função precisa devolver no `ctx`.
    ///
    /// N3: sem prova (função fora do conjunto calculado, ou `NativeGlobal` vazio) ou função de
    /// fronteira ([`Self::boundary`]) → padrão conservador: **todos** os caller-saved. Nunca
    /// "só `rax`" sem prova.
    pub fn ret_of(&self, f: u64) -> Regs {
        if self.boundary.contains(&f) {
            return CALLER;
        }
        match self.ret.get(&f) {
            Some(&r) => (r | if self.is_taken(f) { self.ind } else { 0 } | bit(RAX)) & CALLER,
            None => CALLER,
        }
    }

    /// N3: fronteira a partir do código original das funções `manual` (overrides): todo chamado
    /// direto, alvo de tail e endereço referenciado por elas, mais `extra` (p.ex. os `sc_fn_<hex>`
    /// citados em `src/manual`).
    pub fn with_boundary(mut self, prog: &Program, manual: &[u64], extra: &BTreeSet<u64>, jobs: usize) -> NativeGlobal {
        let sums = crate::par::map(manual, jobs.max(1), |&a| summarize(prog, a));
        let mut b: BTreeSet<u64> = extra.iter().copied().filter(|a| prog.funcs.contains_key(a)).collect();
        for s in sums.iter().flatten() {
            for t in s.calls.iter().map(|x| &x.0).chain(s.tails.iter()) {
                if let CallTgt::Func(f) = t {
                    b.insert(*f);
                }
            }
            b.extend(s.refs.iter().copied());
        }
        self.cfg_errors += sums.iter().filter(|s| s.is_none()).count();
        self.boundary = b;
        self
    }

    pub fn is_taken(&self, f: u64) -> bool {
        self.taken.as_ref().is_none_or(|t| t.contains(&f))
    }
}

fn call_target(prog: &Program, cfg: &FuncCfg, a: u64) -> CallTgt {
    match &cfg.flow[&a] {
        Flow::Call { target: Dest::Func(f), .. } | Flow::Jmp { target: Dest::Func(f) } | Flow::Jcc { target: Dest::Func(f), .. } => CallTgt::Func(*f),
        Flow::Call { target: Dest::Stub(s), .. } | Flow::Jmp { target: Dest::Stub(s) } | Flow::Jcc { target: Dest::Stub(s), .. } => match prog.stubs.get(s).and_then(|x| x.target) {
            Some(crate::lift::program::SlotTarget::Local(f)) => CallTgt::Func(f),
            Some(crate::lift::program::SlotTarget::Import(_)) => CallTgt::Import,
            None => CallTgt::Ind,
        },
        Flow::CallIndirect | Flow::JmpIndirect => {
            let ins = &cfg.insns[&a];
            if crate::lift::emit::slot_import(prog, ins).is_some() { CallTgt::Import } else { CallTgt::Ind }
        }
        _ => CallTgt::Import,
    }
}

fn is_tail(f: &Flow) -> bool {
    matches!(f, Flow::Jmp { target: Dest::Func(_) | Dest::Stub(_) } | Flow::Jcc { target: Dest::Func(_) | Dest::Stub(_), .. } | Flow::JmpIndirect)
}

/// N1 (auditoria pré-Rust): destinos fora da função alcançados **sem** `jmp`/`jcc` explícito —
/// queda (`fall`) de qualquer instrução no início de outra função/stub, e casos de `switch` que
/// apontam para outra função. Semanticamente são tail calls: o corpo nativo não pode tê-los.
pub fn other_exits(cfg: &FuncCfg, a: u64) -> Vec<Dest> {
    let other = |d: &Dest| matches!(d, Dest::Func(_) | Dest::Stub(_));
    let mut v: Vec<Dest> = cfg.fall.get(&a).filter(|d| other(d)).copied().into_iter().collect();
    if matches!(cfg.flow.get(&a), Some(Flow::Switch))
        && let Some(ds) = cfg.switches.get(&a)
    {
        for d in ds.iter().filter(|d| other(d)) {
            if !v.contains(d) {
                v.push(*d);
            }
        }
    }
    v
}

fn dest_target(prog: &Program, d: &Dest) -> CallTgt {
    match d {
        Dest::Func(f) => CallTgt::Func(*f),
        Dest::Stub(s) => match prog.stubs.get(s).and_then(|x| x.target) {
            Some(crate::lift::program::SlotTarget::Local(f)) => CallTgt::Func(f),
            Some(crate::lift::program::SlotTarget::Import(_)) => CallTgt::Import,
            None => CallTgt::Ind,
        },
        Dest::Local(_) => CallTgt::Import,
    }
}

fn summarize(prog: &Program, addr: u64) -> Option<Summary> {
    let cfg = cfg::build(prog, addr).ok()?;
    let mut rw = Rw::default();
    // por partes: `mov cl, x` depois do call não lê o resto de rcx (liveness exata por byte/word)
    let info: BTreeMap<u64, (Parts, Parts, Parts)> = cfg.insns.iter().map(|(&a, i)| (a, rw.rwp(i, false))).collect();
    let succs: BTreeMap<u64, Vec<u64>> = cfg.insns.keys().map(|&a| (a, cfg.local_succs(a))).collect();
    let is_call = |a: u64| matches!(cfg.flow[&a], Flow::Call { .. } | Flow::CallIndirect);
    let caller = parts_of(CALLER);
    let lp_kill = parts_of(bit(RAX) | bit(RDX));
    // A: liveness (call mata caller-saved e não lê nada; ret/tail não leem nada).
    // B: "chega ao ret/tail" (escrita certa e call matam).
    let mut a_in: BTreeMap<u64, Parts> = cfg.insns.keys().map(|&a| (a, 0)).collect();
    let mut b_in = a_in.clone();
    let mut a_out = a_in.clone();
    let mut b_out = a_in.clone();
    loop {
        let mut ch = false;
        for &a in cfg.insns.keys().rev() {
            let mut ao = 0;
            let mut bo = 0;
            for s in &succs[&a] {
                let (sa, sb) = (a_in.get(s).copied().unwrap_or(0), b_in.get(s).copied().unwrap_or(0));
                // landing pad (D7): o catch grava rax/rdx antes do código do landing pad
                if cfg.eh_calls.get(&a).is_some_and(|e| e.landing_pad == *s) && cfg.fall.get(&a) != Some(&Dest::Local(*s)) {
                    ao |= sa & !lp_kill;
                    bo |= sb & !lp_kill;
                } else {
                    ao |= sa;
                    bo |= sb;
                }
            }
            // N1: queda/caso de switch para outra função = tail: o destino pode ler qualquer
            // caller-saved (A conservador) e tudo o que chega lá chega a um "retorno" (B)
            if !other_exits(&cfg, a).is_empty() {
                ao |= caller;
                bo |= caller;
            }
            let f = &cfg.flow[&a];
            let (r, w, _) = info[&a];
            let (ai, bi) = if is_call(a) {
                ((ao & !caller) | (r & !pbit(RSP)), 0)
            } else if matches!(f, Flow::Ret) || is_tail(f) {
                (r & !pbit(RSP), caller)
            } else {
                (r | (ao & !w), bo & !w)
            };
            if a_out[&a] != ao || b_out[&a] != bo || a_in[&a] != ai || b_in[&a] != bi {
                a_out.insert(a, ao);
                b_out.insert(a, bo);
                a_in.insert(a, ai);
                b_in.insert(a, bi);
                ch = true;
            }
        }
        if !ch {
            break;
        }
    }
    let mut s = Summary::default();
    {
        let mut pp = Plan::default();
        s.no_stack_args = frame(&cfg, &mut rw, &|_| 0, &mut pp, None).is_ok()
            && pp.frame_mem.iter().all(|(a, &k)| {
                let ins = &cfg.insns[a];
                let sz = (ins.memory_size().size() as i64).max(1);
                ins.mnemonic() != Mnemonic::Lea && ins.memory_index() == Register::None && k + sz <= 0
            });
    }
    for (&a, ins) in &cfg.insns {
        let direct = matches!(cfg.flow[&a], Flow::Call { .. } | Flow::Jmp { .. } | Flow::Jcc { .. });
        if direct {
            continue;
        }
        if ins.is_ip_rel_memory_operand() && ins.mnemonic() == Mnemonic::Lea && prog.funcs.contains_key(&ins.ip_rel_memory_address()) {
            s.refs.push(ins.ip_rel_memory_address());
        }
        for k in 0..ins.op_count() {
            let v = match ins.op_kind(k) {
                OpKind::Immediate32to64 | OpKind::Immediate64 | OpKind::Immediate32 => ins.immediate(k),
                _ => continue,
            };
            if prog.funcs.contains_key(&v) {
                s.refs.push(v);
            }
        }
        if ins.memory_base() == Register::None && !ins.is_ip_rel_memory_operand() && prog.funcs.contains_key(&ins.memory_displacement64()) {
            s.refs.push(ins.memory_displacement64());
        }
    }
    for (&a, f) in &cfg.flow {
        if is_call(a) {
            s.calls.push((call_target(prog, &cfg, a), regs_of(a_out[&a]) & CALLER, regs_of(b_out[&a]) & CALLER));
        } else if is_tail(f) {
            s.tails.push(call_target(prog, &cfg, a));
        }
        for d in other_exits(&cfg, a) {
            s.tails.push(dest_target(prog, &d));
        }
    }
    Some(s)
}

/// Nome C++ de uma função (antes da deduplicação global).
fn base_name(prog: &Program, ann: Option<&Annotations>, a: u64) -> String {
    let raw = prog.func_name(a);
    let cut = |s: String| {
        let s = super::sanitize_ident(&s);
        if s.len() > 64 { format!("{}_{:08x}", &s[..56], super::fnv1a(&s)) } else { s }
    };
    if let Some(m) = split::parse_method(raw) {
        let mut v = m.class.clone();
        v.push(match m.kind {
            split::Kind::Ctor => "ctor".to_string(),
            split::Kind::Dtor => "dtor".to_string(),
            split::Kind::Other => m.name.clone(),
        });
        return cut(v.join("_"));
    }
    if let Some(sig) = ann.and_then(|x| x.sigs.get(&a))
        && let Some(open) = param_open(sig)
    {
        let q = &sig[..open];
        if q.contains("::") {
            return cut(q.replace("::", "_"));
        }
    }
    if !raw.is_empty() && !raw.starts_with("__Z") && !raw.starts_with("_Z") {
        let n = raw.trim_start_matches('_');
        if !n.is_empty() {
            return format!("fn_{}", cut(n.to_string()));
        }
    }
    format!("fn_{a:x}")
}

impl NativeGlobal {
    pub fn compute(prog: &Program, funcs: &[u64], ann: Option<&Annotations>, jobs: usize) -> NativeGlobal {
        let sums = crate::par::map(funcs, jobs.max(1), |&a| summarize(prog, a));
        let mut g = NativeGlobal::default();
        let mut ret: BTreeMap<u64, Regs> = funcs.iter().map(|&a| (a, bit(RAX))).collect();
        let mut ind: Regs = 0;
        let taken: Option<BTreeSet<u64>> = prog.data_fn_ptrs.as_ref().map(|d| {
            let mut t = d.clone();
            for s in sums.iter().flatten() {
                t.extend(s.refs.iter().copied());
            }
            t
        });
        let is_taken = |f: u64| taken.as_ref().is_none_or(|t| t.contains(&f));
        for s in &sums {
            match s {
                None => g.cfg_errors += 1,
                Some(s) => {
                    for (_, a, _) in &s.calls {
                        g.sites += 1;
                        if a & !bit(RAX) != 0 {
                            g.sites_beyond_rax += 1;
                        }
                        for r in regs_iter(*a) {
                            g.per_reg[r] += 1;
                        }
                    }
                }
            }
        }
        loop {
            let mut ch = false;
            for (k, s) in sums.iter().enumerate() {
                let Some(s) = s else { continue };
                let me = funcs[k];
                let mine = ret[&me] | if is_taken(me) { ind } else { 0 };
                for (t, a, b) in &s.calls {
                    let req = (a | (b & mine)) & CALLER;
                    match t {
                        CallTgt::Func(f) => {
                            if let Some(x) = ret.get_mut(f)
                                && *x | req != *x
                            {
                                *x |= req;
                                ch = true;
                            }
                        }
                        CallTgt::Ind => {
                            // ABI SysV: depois de um call indireto só rax/rdx carregam retorno
                            // (as demais leituras são de lixo, ex.: `mov cl, 1; mov eax, ecx`)
                            let req = req & IND_ABI;
                            if ind | req != ind {
                                ind |= req;
                                ch = true;
                            }
                        }
                        CallTgt::Import => {}
                    }
                }
                for t in &s.tails {
                    match t {
                        CallTgt::Func(f) => {
                            if let Some(x) = ret.get_mut(f)
                                && *x | mine != *x
                            {
                                *x |= mine;
                                ch = true;
                            }
                        }
                        CallTgt::Ind => {
                            let mine = mine & IND_ABI;
                            if ind | mine != ind {
                                ind |= mine;
                                ch = true;
                            }
                        }
                        CallTgt::Import => {}
                    }
                }
            }
            if !ch {
                break;
            }
        }
        g.ret = ret;
        g.ind = ind;
        g.no_stack_args = funcs.iter().zip(&sums).filter(|(_, s)| s.as_ref().is_some_and(|s| s.no_stack_args)).map(|(a, _)| *a).collect();
        g.taken = taken;
        // nomes únicos
        let base: Vec<String> = funcs.iter().map(|&a| base_name(prog, ann, a)).collect();
        let mut count: BTreeMap<&str, usize> = BTreeMap::new();
        for b in &base {
            *count.entry(b.as_str()).or_default() += 1;
        }
        for (k, &a) in funcs.iter().enumerate() {
            let b = &base[k];
            let n = if count[b.as_str()] > 1 || RESERVED.contains(&b.as_str()) { format!("{b}_{a:x}") } else { b.clone() };
            g.names.insert(a, n);
        }
        g
    }
}

// ---------------------------------------------------------------------------------------------
// Nomes de parâmetros a partir da assinatura demangled.

const RESERVED: &[&str] = &[
    "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15", "self", "ctx", "off", "cf", "pf", "af",
    "zf", "sf", "of", "sc", "std", "sc_off", "main", "sp", "q", "r", "d", "v", "a", "b", "c", "t", "ea", "fl", "target", "sel",
];

/// Índice do `(` que abre a lista de parâmetros de uma assinatura demangled.
pub fn param_open(sig: &str) -> Option<usize> {
    let mut s = sig.trim_end();
    loop {
        let t = s.trim_end();
        let n = [" const", " volatile", " &&", " &"].iter().find_map(|q| t.strip_suffix(q));
        match n {
            Some(r) => s = r,
            None => break,
        }
    }
    let s = s.trim_end();
    if !s.ends_with(')') {
        return None;
    }
    let b = s.as_bytes();
    let mut d = 0i32;
    for i in (0..b.len()).rev() {
        match b[i] {
            b')' => d += 1,
            b'(' => {
                d -= 1;
                if d == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn sig_params(sig: &str) -> Option<Vec<String>> {
    let open = param_open(sig)?;
    let close = crate::typed::simplify::matching_paren(sig, open)?;
    let inner = sig[open + 1..close].trim();
    if inner.is_empty() || inner == "void" {
        return Some(vec![]);
    }
    let mut v = Vec::new();
    let mut d = 0i32;
    let mut st = 0;
    for (i, c) in inner.char_indices() {
        match c {
            '(' | '<' | '[' => d += 1,
            ')' | '>' | ']' => d -= 1,
            ',' if d == 0 => {
                v.push(inner[st..i].trim().to_string());
                st = i + 1;
            }
            _ => {}
        }
    }
    v.push(inner[st..].trim().to_string());
    Some(v)
}

const INT_BUILTINS: &[&str] = &[
    "bool", "char", "signed char", "unsigned char", "short", "unsigned short", "int", "unsigned int", "unsigned", "long", "unsigned long", "long long",
    "unsigned long long", "wchar_t", "char16_t", "char32_t",
];

fn strip_hungarian(n: &str) -> String {
    let c: Vec<char> = n.chars().collect();
    if c.len() >= 3 && "ctesI".contains(c[0]) && c[1].is_ascii_uppercase() && (c[2].is_ascii_lowercase() || c[2].is_ascii_uppercase()) {
        c[1..].iter().collect()
    } else {
        n.to_string()
    }
}

fn lower_camel(n: &str) -> String {
    let c: Vec<char> = n.chars().collect();
    let mut k = 0;
    while k < c.len() && c[k].is_ascii_uppercase() {
        k += 1;
    }
    // "SPTransform" → "spTransform"; "Value" → "value"; "ID" → "id"
    let low = if k <= 1 || k == c.len() { k } else { k - 1 };
    c.iter().enumerate().map(|(i, ch)| if i < low.max(1) { ch.to_ascii_lowercase() } else { *ch }).collect()
}

fn cap(n: &str) -> String {
    let mut c = n.chars();
    match c.next() {
        Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
        None => String::new(),
    }
}

/// Classe SysV de um parâmetro: `Some(true)` = INTEGER (registrador), `Some(false)` = SSE,
/// `None` = desconhecida (struct por valor, `long double`, `...`): para o mapeamento.
fn param_class(t: &str) -> Option<bool> {
    let t = t.trim();
    if t == "..." || t.contains("long double") {
        return None;
    }
    if t.ends_with('*') || t.ends_with('&') {
        return Some(true);
    }
    let base = t.trim_start_matches("const ").trim_end_matches(" const").trim();
    if base == "float" || base == "double" {
        return Some(false);
    }
    if INT_BUILTINS.contains(&base) {
        return Some(true);
    }
    let last = base.rsplit("::").next().unwrap_or(base);
    if last.contains('<') || last.contains('(') {
        return None;
    }
    let c: Vec<char> = last.chars().collect();
    let enum_like = (c.len() >= 2 && (c[0] == 't' || c[0] == 'e') && c[1].is_ascii_uppercase())
        || ["Type", "Kind", "Mode", "Id", "ID", "Flags", "Enum", "Index"].iter().any(|s| last.ends_with(s));
    if enum_like { Some(true) } else { None }
}

fn param_name(t: &str, pos: usize) -> String {
    let t = t.trim();
    let ptr = t.ends_with('*');
    let rf = t.ends_with('&');
    let base = t.trim_end_matches(['*', '&', ' ']).trim_end_matches(" const").trim_start_matches("const ").trim_end_matches(['*', ' ']).trim_end_matches(" const").trim();
    let last = base.rsplit("::").next().unwrap_or(base);
    let last = last.split('<').next().unwrap_or(last);
    let ident = super::sanitize_ident(last);
    if INT_BUILTINS.contains(&base) || base == "void" || base == "float" || base == "double" {
        let w = base.rsplit(' ').next().unwrap_or(base);
        if ptr || rf {
            return format!("p{}", cap(w));
        }
        let h = match w {
            "bool" => "b",
            "char" => "c",
            _ => "n",
        };
        return format!("{h}{pos}");
    }
    let s = strip_hungarian(&ident);
    if ptr { format!("p{}", cap(&s)) } else { lower_camel(&s) }
}

/// Nomes por registrador de argumento (só INTEGER mapeados com segurança).
pub fn param_names(ann: Option<&Annotations>, entry: u64, self_reg: Option<usize>) -> BTreeMap<usize, String> {
    let mut m = BTreeMap::new();
    let mut used: BTreeSet<String> = RESERVED.iter().map(|s| s.to_string()).collect();
    for k in super::CPP_KEYWORDS {
        used.insert(k.to_string());
    }
    let mut slot = 0usize;
    if let Some(r) = self_reg {
        if r == RSI {
            m.insert(RDI, "pRet".to_string());
            used.insert("pRet".into());
            slot = 2;
        } else {
            slot = 1;
        }
        m.insert(r, "self".to_string());
    }
    let Some(sig) = ann.and_then(|a| a.sigs.get(&entry)) else { return m };
    if self_reg.is_none() && ann.is_some_and(|a| a.methods.contains_key(&entry)) {
        return m; // método sem `this` provado: mapeamento incerto
    }
    let Some(ps) = sig_params(sig) else { return m };
    for (k, t) in ps.iter().enumerate() {
        match param_class(t) {
            None => break,
            Some(false) => continue,
            Some(true) => {
                if slot >= 6 {
                    break;
                }
                let mut n = param_name(t, k + 1);
                if n.is_empty() || !(n.as_bytes()[0].is_ascii_alphabetic()) {
                    n = format!("a{}", k + 1);
                }
                if used.contains(&n) {
                    n = format!("{n}{}", k + 1);
                }
                if used.contains(&n) {
                    n = format!("{n}_");
                }
                used.insert(n.clone());
                m.insert(ARGS[slot], n);
                slot += 1;
            }
        }
    }
    m
}

// ---------------------------------------------------------------------------------------------
// Plano por função: frame, liveness, sujos, valores da entrada.

#[derive(Debug, Clone, Default)]
pub struct Plan {
    /// Prólogo/epílogo eliminados (push/pop/sub/add/lea rsp, mov rbp,rsp, leave, ret).
    pub frame_ops: BTreeSet<u64>,
    /// `pop` de slot sem valor salvo (alinhamento) em registrador morto: eliminado.
    pub pop_junk: BTreeMap<u64, usize>,
    /// `push r` sem valor salvo (alinhamento, argumento de pilha): `sc_store64(sp + K, r)`.
    pub push_store: BTreeMap<u64, (i64, usize)>,
    /// `pop` que restaura o callee-saved.
    pub pop_restore: BTreeMap<u64, usize>,
    /// Altura de pilha (bytes abaixo do `rsp` de entrada) em todos os `call`.
    pub depth: u64,
    pub has_calls: bool,
    pub fp: bool,
    pub rw: BTreeMap<u64, (Regs, Regs)>,
    /// Não escritos desde a entrada (must), na entrada da instrução.
    pub e_in: BTreeMap<u64, Regs>,
    /// Caller-saved escritos desde o último `call` (may), na entrada da instrução.
    pub dirty_in: BTreeMap<u64, Regs>,
    pub live_out: BTreeMap<u64, Regs>,
    pub live_entry: Regs,
    /// Registradores com nome de parâmetro cujo valor da entrada ainda é lido em ponto com outra
    /// definição possível (local inicializado com o parâmetro).
    pub mixed: Regs,
    pub ret_reads: Regs,
    pub ret_extra: Regs,
    pub returns_rax: bool,
    /// `call [rax+slot]` → (`mov rax, [O+disp]`, O, disp) dobrado em `sc::vcall(ctx, O, ...)`.
    pub vfold: BTreeMap<u64, (u64, usize, u64)>,
    pub vfold_loads: BTreeSet<u64>,
    pub pnames: BTreeMap<usize, String>,
    pub pushes: usize,
    /// Liveness por partes na saída de cada instrução (escrita parcial com o resto morto vira
    /// atribuição inteira).
    pub lout_parts: BTreeMap<u64, Parts>,
    /// Acesso ao frame (`[rsp+x]`, `[rbp-x]` com frame pointer): endereço = `sp + K` (`sp` = rsp
    /// da entrada, que aponta para o endereço de retorno).
    pub frame_mem: BTreeMap<u64, i64>,
    /// `ret` → registradores de `ret_extra` escritos desde o último call (os demais já estão no
    /// `ctx` com o valor do original).
    pub ret_sync: BTreeMap<u64, Regs>,
    /// Partes de `rax` que chegam a todo `ret` com o valor da entrada (o adaptador as preserva:
    /// `mov al, x; ret` devolve `uint8_t`).
    pub ret_keep: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FState {
    d: i64,
    fp: Option<i64>,
    /// callee-saved que ainda têm o valor da entrada
    ok: Regs,
    /// altura → `Some(r)` (valor da entrada de r) | `None` (lixo)
    slots: BTreeMap<i64, Option<usize>>,
}

fn drop_below(s: &mut FState) {
    let d = s.d;
    s.slots.retain(|k, _| *k <= d);
}

/// Interpretação simbólica do frame (ver doc do módulo). Junções: altura, frame pointer e slots
/// iguais; `ok` (callee-saved com o valor da entrada) = interseção, revisitando até estabilizar.
#[cfg(test)]
pub(crate) fn frame_for_test(cfg: &FuncCfg, rwm: &mut Rw, p: &mut Plan) -> Result<()> {
    frame(cfg, rwm, &|_| 0, p, None)
}

fn frame(cfg: &FuncCfg, rwm: &mut Rw, emit_flags: &dyn Fn(u64) -> Flags, p: &mut Plan, glob: Option<&NativeGlobal>) -> Result<()> {
    // alturas de slots de push sem valor salvo que algum chamado (ou a própria função) pode ler
    let mut exposed: BTreeSet<i64> = BTreeSet::new();
    let mut st_at: BTreeMap<u64, FState> = BTreeMap::new();
    // `ok` também acompanha rax: `push rax` com o rax da entrada é alinhamento (ABI SysV: rax não é
    // argumento; o `al` de varargs nunca é repassado na pilha)
    st_at.insert(cfg.entry, FState { d: 0, fp: None, ok: CALLEE | bit(RAX), slots: BTreeMap::new() });
    let mut work = vec![cfg.entry];
    let mut depth: Option<i64> = None;
    while let Some(b) = work.pop() {
        let Some(blk) = cfg.block_of(b) else { bail!("frame: bloco {b:#x}") };
        if blk.start != b {
            bail!("frame: {b:#x} não é início de bloco");
        }
        let mut s = st_at[&b].clone();
        for &a in &blk.insns {
            let ins = &cfg.insns[&a];
            let flow = &cfg.flow[&a];
            let m = ins.mnemonic();
            if !other_exits(cfg, a).is_empty() {
                bail!("fallthrough/switch para outra função em {a:#x} (tail call implícito, N1)");
            }
            let r0 = if ins.op_count() >= 1 && ins.op_kind(0) == OpKind::Register { idx(ins.op0_register()).filter(|_| ins.op0_register().size() == 8) } else { None };
            let r1 = if ins.op_count() >= 2 && ins.op_kind(1) == OpKind::Register { idx(ins.op1_register()).filter(|_| ins.op1_register().size() == 8) } else { None };
            let imm1 = || -> Option<i64> {
                (ins.op_count() == 2 && !matches!(ins.op_kind(1), OpKind::Register | OpKind::Memory)).then(|| ins.immediate(1) as i64)
            };
            match flow {
                Flow::Ret => {
                    if ins.op_count() != 0 {
                        bail!("ret imm16");
                    }
                    if s.d != 0 {
                        bail!("ret com altura de pilha {} (frame não fecha)", s.d);
                    }
                    if s.ok & CALLEE != CALLEE {
                        bail!("ret sem restaurar callee-saved ({})", names_of(CALLEE & !s.ok));
                    }
                    p.frame_ops.insert(a);
                    continue;
                }
                Flow::Call { .. } | Flow::CallIndirect => {
                    if ins.op_count() >= 1 && ins.op_kind(0) == OpKind::Memory {
                        let base = idx(ins.memory_base());
                        if base == Some(RSP) || (s.fp.is_some() && base == Some(RBP)) || idx(ins.memory_index()) == Some(RSP) {
                            bail!("call com operando na pilha");
                        }
                    }
                    let (r, _) = rwm.rw(ins);
                    if s.fp.is_some() && r & bit(RBP) != 0 {
                        bail!("call lê o frame pointer");
                    }
                    let safe = match flow {
                        Flow::Call { target: Dest::Func(f), .. } => glob.is_some_and(|g| g.no_stack_args.contains(f)),
                        _ => false,
                    };
                    if !safe {
                        exposed.extend(s.slots.iter().filter(|(_, v)| v.is_none()).map(|(h, _)| *h));
                    }
                    match depth {
                        None => depth = Some(s.d),
                        Some(x) if x != s.d => bail!("calls com alturas de pilha diferentes ({x} e {})", s.d),
                        _ => {}
                    }
                    p.has_calls = true;
                    s.ok &= !bit(RAX);
                    continue;
                }
                f if is_tail(f) => bail!("tail call"),
                _ => {}
            }
            match m {
                Mnemonic::Push if r0.is_some_and(|r| r != RSP) => {
                    let r = r0.unwrap();
                    s.d += 8;
                    let v = (CALLEE & bit(r) != 0 && s.ok & bit(r) != 0).then_some(r);
                    s.slots.insert(s.d, v);
                    if v.is_some() || (r == RAX && s.ok & bit(RAX) != 0) {
                        p.frame_ops.insert(a);
                    } else {
                        // valor que não é o save de um callee-saved (alinhamento ou argumento de
                        // pilha do chamado): a escrita na memória fica (`sc_store64(sp - K, r)`)
                        if p.push_store.insert(a, (-s.d, r)).is_some_and(|x| x != (-s.d, r)) {
                            bail!("push com alturas diferentes");
                        }
                    }
                }
                Mnemonic::Pop if r0.is_some_and(|r| r != RSP) => {
                    let r = r0.unwrap();
                    let Some(v) = s.slots.remove(&s.d) else { bail!("pop sem push correspondente em {a:#x}") };
                    s.d -= 8;
                    s.ok &= !(bit(r) & bit(RAX));
                    match v {
                        Some(x) if x == r => {
                            s.ok |= bit(r);
                            if r == RBP {
                                s.fp = None;
                            }
                            p.pop_restore.insert(a, r);
                        }
                        Some(_) => bail!("pop restaura registrador trocado em {a:#x}"),
                        None => {
                            if CALLEE & bit(r) != 0 {
                                bail!("pop de slot sem valor salvo em callee-saved");
                            }
                            p.pop_junk.insert(a, r);
                        }
                    }
                    p.frame_ops.insert(a);
                }
                Mnemonic::Sub | Mnemonic::Add if r0 == Some(RSP) && imm1().is_some() => {
                    if emit_flags(a) != 0 {
                        bail!("flags de add/sub rsp vivas");
                    }
                    let k = imm1().unwrap();
                    s.d += if m == Mnemonic::Sub { k } else { -k };
                    if s.d < 0 {
                        bail!("rsp acima do frame de entrada");
                    }
                    drop_below(&mut s);
                    p.frame_ops.insert(a);
                }
                Mnemonic::Lea if r0 == Some(RSP) && ins.memory_index() == Register::None => {
                    let disp = ins.memory_displacement64() as i64;
                    match (idx(ins.memory_base()), s.fp) {
                        (Some(RSP), _) => s.d -= disp,
                        (Some(RBP), Some(d0)) => s.d = d0 - disp,
                        _ => bail!("lea rsp não reconhecido"),
                    }
                    if s.d < 0 {
                        bail!("rsp acima do frame de entrada");
                    }
                    drop_below(&mut s);
                    p.frame_ops.insert(a);
                }
                Mnemonic::Mov if r0 == Some(RBP) && r1 == Some(RSP) => {
                    if !s.slots.values().any(|v| *v == Some(RBP)) {
                        bail!("mov rbp, rsp sem salvar rbp");
                    }
                    s.ok &= !bit(RBP);
                    s.fp = Some(s.d);
                    p.fp = true;
                    p.frame_ops.insert(a);
                }
                Mnemonic::Mov if r0 == Some(RSP) && r1 == Some(RBP) => {
                    let Some(d0) = s.fp else { bail!("mov rsp, rbp sem frame pointer") };
                    s.d = d0;
                    drop_below(&mut s);
                    p.frame_ops.insert(a);
                }
                Mnemonic::Leave => {
                    let Some(d0) = s.fp else { bail!("leave sem frame pointer") };
                    s.d = d0;
                    drop_below(&mut s);
                    let Some(Some(RBP)) = s.slots.remove(&s.d) else { bail!("leave sem rbp salvo") };
                    s.d -= 8;
                    s.ok |= bit(RBP);
                    s.fp = None;
                    p.pop_restore.insert(a, RBP);
                    p.frame_ops.insert(a);
                }
                _ => {
                    let base = ins.memory_base();
                    let has_mem = (0..ins.op_count()).any(|k| ins.op_kind(k) == OpKind::Memory);
                    let fb = has_mem && !ins.is_ip_rel_memory_operand() && (base == Register::RSP || (s.fp.is_some() && base == Register::RBP));
                    let (r, w) = if fb { rwm.rw_nobase(ins) } else { rwm.rw(ins) };
                    if (r | w) & bit(RSP) != 0 {
                        bail!("uso de rsp fora do prólogo/epílogo ({})", crate::lift::operands::format_insn(ins));
                    }
                    if s.fp.is_some() && (r | w) & bit(RBP) != 0 {
                        bail!("rbp (frame pointer) como valor ({})", crate::lift::operands::format_insn(ins));
                    }
                    if fb {
                        if matches!(ins.memory_segment(), Register::FS | Register::GS) {
                            bail!("frame com prefixo de segmento");
                        }
                        let disp = ins.memory_displacement64() as i64;
                        let k = if base == Register::RSP { disp - s.d } else { disp - s.fp.unwrap() };
                        let sz = ins.memory_size().size() as i64;
                        if m != Mnemonic::Lea && sz > 0 && ins.memory_index() == Register::None {
                            if k < -s.d {
                                bail!("red zone ({})", crate::lift::operands::format_insn(ins));
                            }
                            // slots de push eliminados (valor salvo não está mais na memória)
                            if s.slots.iter().any(|(&h, v)| v.is_some() && k < -h + 8 && -h < k + sz) {
                                bail!("acesso a slot de push ({})", crate::lift::operands::format_insn(ins));
                            }
                            exposed.extend(s.slots.keys().filter(|&&h| k < -h + 8 && -h < k + sz));
                        } else {
                            // lea / acesso indexado: o endereço escapa → todo slot sem valor salvo
                            exposed.extend(s.slots.iter().filter(|(_, v)| v.is_none()).map(|(h, _)| *h));
                        }
                        if let Some(&k0) = p.frame_mem.get(&a)
                            && k0 != k
                        {
                            bail!("acesso ao frame com alturas diferentes");
                        }
                        p.frame_mem.insert(a, k);
                    }
                    s.ok &= !(w & (CALLEE | bit(RAX)));
                }
            }
        }
        let last = *blk.insns.last().unwrap();
        for succ in cfg.local_succs(last) {
            match st_at.get_mut(&succ) {
                Some(x) => {
                    if x.d != s.d || x.fp != s.fp || x.slots != s.slots {
                        bail!("frame: estados diferentes na junção {succ:#x}");
                    }
                    let ok = x.ok & s.ok;
                    if ok != x.ok {
                        x.ok = ok;
                        work.push(succ);
                    }
                }
                None => {
                    st_at.insert(succ, s.clone());
                    work.push(succ);
                }
            }
        }
    }
    // push sem valor salvo que ninguém lê (alinhamento antes de calls a funções provadamente sem
    // argumentos de pilha): eliminado como os saves
    let dead: Vec<u64> = p.push_store.iter().filter(|(_, (k, _))| !exposed.contains(&-k)).map(|(a, _)| *a).collect();
    for a in dead {
        p.push_store.remove(&a);
        p.frame_ops.insert(a);
    }
    for a in p.push_store.keys() {
        p.frame_ops.remove(a);
    }
    p.depth = depth.unwrap_or(0) as u64;
    p.pushes = p.frame_ops.iter().filter(|a| cfg.insns[a].mnemonic() == Mnemonic::Push).count();
    Ok(())
}

/// `call [rax+slot]` precedido, no mesmo bloco, de `mov rax, [O+disp]` sem memória/escrita de O
/// no meio: a carga da vtable vai para dentro de `sc::vcall(ctx, O, ...)` (mesma ordem D5).
fn find_vfolds(cfg: &FuncCfg, rwm: &mut Rw, p: &mut Plan) {
    for b in &cfg.blocks {
        for (k, &a) in b.insns.iter().enumerate() {
            if cfg.flow[&a] != Flow::CallIndirect {
                continue;
            }
            let ins = &cfg.insns[&a];
            if ins.op_kind(0) != OpKind::Memory
                || ins.is_ip_rel_memory_operand()
                || ins.memory_index() != Register::None
                || ins.memory_base() != Register::RAX
                || matches!(ins.memory_segment(), Register::FS | Register::GS)
            {
                continue;
            }
            let mut j = k;
            let mut o_written: Regs = 0;
            while j > 0 {
                j -= 1;
                let q = b.insns[j];
                let qi = &cfg.insns[&q];
                let (r, w) = rwm.rw(qi);
                if w & bit(RAX) != 0 {
                    let ok = qi.mnemonic() == Mnemonic::Mov
                        && qi.op_count() == 2
                        && qi.op_kind(0) == OpKind::Register
                        && qi.op0_register() == Register::RAX
                        && qi.op_kind(1) == OpKind::Memory
                        && !qi.is_ip_rel_memory_operand()
                        && qi.memory_index() == Register::None
                        && !matches!(qi.memory_segment(), Register::FS | Register::GS)
                        && cfg.flow[&q] == Flow::Next;
                    if ok
                        && let Some(o) = idx(qi.memory_base())
                        && o != RAX
                        && o != RSP
                        && qi.memory_base().size() == 8
                        && o_written & bit(o) == 0
                    {
                        let disp = qi.memory_displacement64();
                        if disp <= 0xFFFF {
                            p.vfold.insert(a, (q, o, disp));
                            p.vfold_loads.insert(q);
                        }
                    }
                    break;
                }
                if r & bit(RAX) != 0 || rwm.touches_memory(qi) || cfg.flow[&q] != Flow::Next {
                    break;
                }
                o_written |= w;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Eff {
    Nop,
    /// (lidas, escritas com certeza), por partes
    Normal(Parts, Parts),
    Call(Parts),
    Ret(Parts),
    Kill(Parts),
}

impl Plan {
    fn eff(&self, cfg: &FuncCfg, a: u64, call_reads: &BTreeMap<u64, Regs>, rwp: &BTreeMap<u64, (Parts, Parts, Parts)>) -> Eff {
        if let Some(r) = self.pop_junk.get(&a) {
            return Eff::Kill(pbit(*r));
        }
        if matches!(cfg.flow[&a], Flow::Ret) {
            let keep = (self.ret_keep as Parts) << (4 * RAX);
            let rax = if self.returns_rax { pbit(RAX) & !keep } else { 0 };
            return Eff::Ret(rax | parts_of(self.ret_sync.get(&a).copied().unwrap_or(0)));
        }
        if self.frame_ops.contains(&a) || self.vfold_loads.contains(&a) {
            return Eff::Nop;
        }
        if let Some(r) = call_reads.get(&a) {
            return Eff::Call(parts_of(*r));
        }
        let (r, w, _) = rwp[&a];
        Eff::Normal(r, w)
    }
}

fn backward(cfg: &FuncCfg, eff: &BTreeMap<u64, Eff>, succs: &BTreeMap<u64, Vec<u64>>) -> (BTreeMap<u64, Parts>, BTreeMap<u64, Parts>) {
    let caller = parts_of(CALLER);
    let mut lin: BTreeMap<u64, Parts> = cfg.insns.keys().map(|&a| (a, 0)).collect();
    let mut lout = lin.clone();
    loop {
        let mut ch = false;
        for &a in cfg.insns.keys().rev() {
            let o = succs[&a].iter().fold(0, |acc, s| acc | lin.get(s).copied().unwrap_or(0));
            let i = match eff[&a] {
                Eff::Nop => o,
                Eff::Normal(r, w) => r | (o & !w),
                Eff::Call(r) => r | (o & !caller),
                Eff::Ret(r) => r,
                Eff::Kill(w) => o & !w,
            };
            if lout[&a] != o || lin[&a] != i {
                lout.insert(a, o);
                lin.insert(a, i);
                ch = true;
            }
        }
        if !ch {
            break;
        }
    }
    (lin, lout)
}

/// Fluxo para frente (`must` = interseção, senão união) a partir da entrada.
fn forward(cfg: &FuncCfg, succs: &BTreeMap<u64, Vec<u64>>, init: Regs, must: bool, tf: &dyn Fn(u64, Regs) -> Regs) -> BTreeMap<u64, Regs> {
    let mut inn: BTreeMap<u64, Regs> = BTreeMap::new();
    inn.insert(cfg.entry, init);
    let mut work: BTreeSet<u64> = BTreeSet::from([cfg.entry]);
    while let Some(a) = work.pop_first() {
        let o = tf(a, inn[&a]);
        for s in &succs[&a] {
            let n = match inn.get(s) {
                None => o,
                Some(x) => {
                    if must {
                        x & o
                    } else {
                        x | o
                    }
                }
            };
            if inn.get(s) != Some(&n) {
                inn.insert(*s, n);
                work.insert(*s);
            }
        }
    }
    inn
}

/// Monta o plano (ou o motivo de inelegibilidade).
pub fn plan(prog: &Program, cfg: &FuncCfg, emit_flags: &dyn Fn(u64) -> Flags, glob: &NativeGlobal, pnames: BTreeMap<usize, String>) -> Result<Plan> {
    if !cfg.eh_calls.is_empty() || !cfg.landing_pads.is_empty() || prog.eh.contains_key(&cfg.entry) {
        bail!("D7 (LSDA)");
    }
    let mut p = Plan { pnames, ..Default::default() };
    let mut rwm = Rw::default();
    for (&a, f) in &cfg.flow {
        match f {
            Flow::Call { target: Dest::Stub(s), .. } | Flow::Jmp { target: Dest::Stub(s) } => {
                if let Some(n) = prog.stub_import_symbol(*s)
                    && (crate::lift::emit::SETJMP_IMPORTS.contains(&n) || crate::lift::emit::LONGJMP_IMPORTS.contains(&n))
                {
                    bail!("setjmp/longjmp (D6)");
                }
                if prog.stubs.get(s).is_some_and(|x| x.target.is_none()) {
                    bail!("stub sem alvo resolvido");
                }
            }
            Flow::CallIndirect | Flow::JmpIndirect => {
                if let Some(n) = crate::lift::emit::slot_import(prog, &cfg.insns[&a])
                    && (crate::lift::emit::SETJMP_IMPORTS.contains(&n) || crate::lift::emit::LONGJMP_IMPORTS.contains(&n))
                {
                    bail!("setjmp/longjmp (D6)");
                }
            }
            _ => {}
        }
    }
    frame(cfg, &mut rwm, emit_flags, &mut p, Some(glob))?;
    find_vfolds(cfg, &mut rwm, &mut p);
    let fm = p.frame_mem.clone();
    p.rw = cfg.insns.iter().map(|(&a, i)| (a, if fm.contains_key(&a) { rwm.rw_nobase(i) } else { rwm.rw(i) })).collect();
    let mut rwp: BTreeMap<u64, (Parts, Parts, Parts)> = cfg.insns.iter().map(|(&a, i)| (a, rwm.rwp(i, fm.contains_key(&a)))).collect();
    for (&a, &(_, r)) in &p.push_store {
        p.rw.insert(a, (bit(r), 0));
        rwp.insert(a, (pbit(r), 0, 0));
    }
    let succs: BTreeMap<u64, Vec<u64>> = cfg.insns.keys().map(|&a| (a, cfg.local_succs(a))).collect();
    let is_call = |a: u64| matches!(cfg.flow[&a], Flow::Call { .. } | Flow::CallIndirect);

    // escritas "próprias" (não frame, não call, não carga de vtable dobrada)
    let mut own_w: Regs = 0;
    for (&a, &(_, w)) in &p.rw {
        if !p.frame_ops.contains(&a) && !p.vfold_loads.contains(&a) && !is_call(a) && !p.pop_junk.contains_key(&a) {
            own_w |= w;
        }
    }
    p.returns_rax = own_w & bit(RAX) != 0;
    p.ret_extra = glob.ret_of(cfg.entry) & own_w & CALLER & !bit(RAX);
    p.ret_reads = if p.returns_rax { bit(RAX) } else { 0 } | p.ret_extra;
    if p.returns_rax {
        // partes de rax nunca escritas (talvez) em caminho algum da entrada até um `ret`
        let fr0 = p.frame_ops.clone();
        let pj0 = p.pop_junk.clone();
        let vl0 = p.vfold_loads.clone();
        let rwp0 = &rwp;
        let un = forward(cfg, &succs, 0xF, true, &|a, e| {
            if is_call(a) || vl0.contains(&a) || pj0.get(&a) == Some(&RAX) {
                0
            } else if fr0.contains(&a) {
                e
            } else {
                e & !((rwp0[&a].2 >> (4 * RAX)) & 0xF) as Regs
            }
        });
        let mut keep: Regs = 0xF;
        for (&a, f) in &cfg.flow {
            if matches!(f, Flow::Ret) {
                keep &= un.get(&a).copied().unwrap_or(0xF);
            }
        }
        if keep != 0xF {
            p.ret_keep = keep as u8;
        }
    }

    // sujos (may): caller-saved escritos desde o último call
    let fr = p.frame_ops.clone();
    let vl = p.vfold_loads.clone();
    let pj = p.pop_junk.clone();
    let rwc = p.rw.clone();
    p.dirty_in = forward(cfg, &succs, 0, false, &|a, d| {
        if is_call(a) {
            0
        } else if fr.contains(&a) || vl.contains(&a) || pj.contains_key(&a) {
            d
        } else {
            d | (rwc[&a].1 & CALLER)
        }
    });
    // valores da entrada (must)
    p.e_in = forward(cfg, &succs, 0xFFFF, true, &|a, e| {
        if is_call(a) {
            e & !CALLER
        } else if let Some(r) = pj.get(&a) {
            e & !bit(*r)
        } else if fr.contains(&a) {
            e
        } else {
            e & !rwc[&a].1
        }
    });
    for (&a, f) in &cfg.flow {
        if matches!(f, Flow::Ret) {
            p.ret_sync.insert(a, p.ret_extra & p.dirty_in.get(&a).copied().unwrap_or(0));
        }
    }
    // leituras de cada call: sujos (sincronizados) + registradores do alvo
    let mut call_reads: BTreeMap<u64, Regs> = BTreeMap::new();
    for &a in cfg.insns.keys() {
        if !is_call(a) {
            continue;
        }
        let dirty = p.dirty_in.get(&a).copied().unwrap_or(0) & CALLER;
        let tr = match p.vfold.get(&a) {
            Some(&(_, o, _)) => bit(o),
            None => p.rw[&a].0 & !bit(RSP),
        };
        let dirty = if p.vfold.contains_key(&a) { dirty & !bit(RAX) } else { dirty };
        call_reads.insert(a, dirty | tr);
    }
    let eff: BTreeMap<u64, Eff> = cfg.insns.keys().map(|&a| (a, p.eff(cfg, a, &call_reads, &rwp))).collect();
    let (linp, loutp) = backward(cfg, &eff, &succs);
    let lin: BTreeMap<u64, Regs> = linp.iter().map(|(&a, &x)| (a, regs_of(x))).collect();
    let lout: BTreeMap<u64, Regs> = loutp.iter().map(|(&a, &x)| (a, regs_of(x))).collect();
    p.lout_parts = loutp;
    p.live_entry = lin[&cfg.entry] & !bit(RSP);
    if lin[&cfg.entry] & bit(RSP) != 0 {
        bail!("rsp lido como valor");
    }
    if p.fp && p.live_entry & bit(RBP) != 0 {
        bail!("rbp da entrada lido com frame pointer");
    }
    for (&a, &r) in &p.pop_junk {
        if lout[&a] & bit(r) != 0 {
            bail!("pop de alinhamento em registrador vivo ({})", NAMES[r]);
        }
    }
    for (&a, &r) in &p.pop_restore {
        if lout[&a] & bit(r) != 0 {
            bail!("callee-saved lido depois do pop que o restaura ({})", NAMES[r]);
        }
    }
    p.live_out = lout;
    // valor da entrada lido onde outra definição é possível → local inicializado com o parâmetro
    let named: Regs = p.pnames.keys().fold(0, |acc, r| acc | bit(*r));
    if named != 0 {
        let e = &p.e_in;
        let eff2: BTreeMap<u64, Eff> = eff
            .iter()
            .map(|(&a, x)| {
                let ein = e.get(&a).copied().unwrap_or(0) & named;
                let wc = p.rw.get(&a).map(|x| x.1).unwrap_or(0);
                let y = match *x {
                    Eff::Normal(r, w) => Eff::Normal(r & !parts_of(ein & !wc), w),
                    Eff::Call(r) => Eff::Call(r & !parts_of(ein)),
                    Eff::Ret(r) => Eff::Ret(r & !parts_of(ein)),
                    o => o,
                };
                (a, y)
            })
            .collect();
        let (lin2, _) = backward(cfg, &eff2, &succs);
        p.mixed = regs_of(lin2[&cfg.entry]) & named;
    }
    Ok(p)
}

/// `sp + K` (endereço no frame relativo ao rsp da entrada).
pub fn sp_expr(k: i64) -> String {
    match k {
        0 => "sp".into(),
        k if k > 0 => format!("sp + 0x{k:x}ull"),
        k => format!("sp - 0x{:x}ull", k.unsigned_abs()),
    }
}

/// Máscara de bits de um conjunto de partes (4 bits) de um registrador.
pub fn parts_mask(p: u8) -> u64 {
    const M: [u64; 4] = [0xFF, 0xFF00, 0xFFFF_0000, 0xFFFF_FFFF_0000_0000];
    (0..4).filter(|k| p & (1 << k) != 0).fold(0, |a, k| a | M[k])
}

/// Tipo de retorno da função nativa e máscara dos bits de `rax` que ela devolve (os demais o
/// adaptador preserva do `ctx->rax` da entrada).
pub fn ret_ty(p: &Plan) -> (&'static str, u64) {
    if !p.returns_rax {
        return ("void", 0);
    }
    let w = !p.ret_keep & 0xF;
    match (p.ret_keep, w) {
        (0, _) => ("uint64_t", !0),
        (_, 0b0001) => ("uint8_t", 0xFF),
        (_, 0b0011) => ("uint16_t", 0xFFFF),
        (_, 0b0111) => ("uint32_t", 0xFFFF_FFFF),
        _ => ("uint64_t", parts_mask(w)),
    }
}

/// Tokens que nunca podem aparecer no corpo de uma função `--native-sig` (fora de comentários).
/// `musttail`/`sc_dispatch_resolve` (N1): um tail call num corpo nativo não sincroniza os locais com
/// o `ctx`, faz o `rsp` sofrer dois pops (o `ret` do alvo e o `+= d+8` do adaptador) e nunca desfaz
/// o `ctx->rsp -= d`. Os demais: pilha/frame que o adaptador já modela.
pub const NATIVE_FORBIDDEN: &[&str] =
    &["musttail", "sc_dispatch_resolve", "sc_push", "sc_pop", "sc::push", "sc::pop", "sc::ret(", "sc::EhSnap", "ctx->rsp", "ctx->rbp", "sc_eh_"];

/// Primeiro token proibido ([`NATIVE_FORBIDDEN`]) no código (comentários `//` ignorados).
pub fn forbidden_in_native(lines: &[String]) -> Option<&'static str> {
    let code_only: String = lines.iter().map(|l| l.split("//").next().unwrap_or("")).collect::<Vec<_>>().join("\n");
    NATIVE_FORBIDDEN.iter().copied().find(|bad| code_only.contains(bad))
}

/// N3: endereços `sc_fn_<hex>` citados nos arquivos (recursivo, ordem determinística) de `dir`.
pub fn scan_fn_refs(dir: &std::path::Path) -> Result<BTreeSet<u64>> {
    fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) -> std::io::Result<()> {
        if d.is_file() {
            out.push(d.to_path_buf());
            return Ok(());
        }
        for e in std::fs::read_dir(d)? {
            walk(&e?.path(), out)?;
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(dir, &mut files).map_err(|e| anyhow::anyhow!("--ffi-boundary {}: {e}", dir.display()))?;
    files.sort();
    let mut s = BTreeSet::new();
    for f in files {
        let Ok(t) = std::fs::read(&f) else { continue };
        let t = String::from_utf8_lossy(&t);
        for (k, _) in t.match_indices("sc_fn_") {
            let h: String = t[k + 6..].chars().take_while(|c| c.is_ascii_hexdigit()).collect();
            if !h.is_empty()
                && let Ok(a) = u64::from_str_radix(&h, 16)
            {
                s.insert(a);
            }
        }
    }
    Ok(s)
}

// ---------------------------------------------------------------------------------------------
// Pós-processamento textual do corpo nativo.

/// Linha `L = E;` / `L op= E;` / `L++;` com `L` no início: (op, E).
pub fn assign_of<'s>(t: &'s str, l: &str) -> Option<(&'s str, &'s str)> {
    let r = t.strip_prefix(l)?;
    if r == "++;" || r == "--;" {
        return Some((r, ""));
    }
    let r = r.strip_prefix(' ')?;
    for op in ["=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>="] {
        if let Some(e) = r.strip_prefix(op).and_then(|x| x.strip_prefix(' '))
            && let Some(e) = e.strip_suffix(';')
            && !e.contains('{')
        {
            return Some((op, e));
        }
    }
    None
}

fn count_tok(l: &str, name: &str) -> usize {
    crate::typed::simplify::tokenize(l).iter().filter(|t| matches!(t, crate::typed::simplify::Tok::Ident(n) if n == name)).count()
}

/// Elimina locais nunca lidos (`-Wunused-but-set-variable`): atribuição pura some, com efeito
/// (carga/chamada) vira `static_cast<void>(E);`. Devolve os locais removidos.
pub fn dse(lines: &mut Vec<String>, locals: &[&str]) -> BTreeSet<String> {
    let mut removed = BTreeSet::new();
    loop {
        let mut ch = false;
        for &l in locals {
            if removed.contains(l) {
                continue;
            }
            let mut uses = 0;
            let mut any = false;
            for x in lines.iter() {
                let n = count_tok(x, l);
                if n == 0 {
                    continue;
                }
                any = true;
                let t = x.trim_start();
                uses += match assign_of(t, l) {
                    Some(_) => n - 1,
                    None => n,
                };
            }
            if !any {
                continue;
            }
            if uses > 0 {
                continue;
            }
            let mut out = Vec::with_capacity(lines.len());
            for x in lines.drain(..) {
                let t = x.trim_start();
                match assign_of(t, l) {
                    Some((_, e)) if count_tok(t, l) == 1 => {
                        use crate::typed::simplify::{Kind, classify};
                        let ind = &x[..x.len() - t.len()];
                        match if e.is_empty() { Kind::Pure } else { classify(e) } {
                            Kind::Pure => continue,
                            Kind::Effect => out.push(format!("{ind}{e};")),
                            Kind::Load => out.push(format!("{ind}static_cast<void>({e});")),
                        }
                    }
                    _ => out.push(x),
                }
            }
            *lines = out;
            removed.insert(l.to_string());
            ch = true;
        }
        if !ch {
            break;
        }
    }
    removed
}

/// `setcc` de um registrador contra ele mesmo (`mov rcx, rax; cmp rcx, rax; setne al` vira
/// `static_cast<uint8_t>(rax != rax)` depois da propagação de cópias): o resultado é constante e
/// o clang recusaria com `-Wtautological-compare`. `== <= >=` → `1u`, `!= < >` → `0u`. Só
/// operandos sem efeito (local, opcionalmente em `static_cast<uintN_t>(...)`). Devolve quantos.
pub fn fold_self_compare(lines: &mut [String]) -> usize {
    const PRE: &str = "static_cast<uint8_t>(";
    let simple = |x: &str| {
        let x = x.trim();
        let inner = x.strip_prefix("static_cast<").and_then(|r| r.split_once(">(")).and_then(|(ty, r)| {
            matches!(ty, "uint8_t" | "uint16_t" | "uint32_t" | "uint64_t" | "int8_t" | "int16_t" | "int32_t" | "int64_t").then_some(r)?.strip_suffix(')')
        });
        let v = inner.unwrap_or(x);
        NAMES.contains(&v) || (v.starts_with("xmm") && v[3..].chars().all(|c| c.is_ascii_digit()) && v.len() > 3)
    };
    let mut n = 0;
    for l in lines.iter_mut() {
        let mut from = 0;
        while let Some(k) = l[from..].find(PRE).map(|k| k + from) {
            let s = k + PRE.len();
            let (mut d, mut end) = (1i32, None);
            for (q, c) in l[s..].char_indices() {
                match c {
                    '(' => d += 1,
                    ')' => {
                        d -= 1;
                        if d == 0 {
                            end = Some(s + q);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(e) = end else { break };
            let inner = &l[s..e];
            let hit = [(" == ", "1u"), (" <= ", "1u"), (" >= ", "1u"), (" != ", "0u"), (" < ", "0u"), (" > ", "0u")]
                .iter()
                .find_map(|(op, v)| inner.split_once(op).filter(|(a, b)| a.trim() == b.trim() && simple(a)).map(|_| *v));
            match hit {
                Some(v) => {
                    l.replace_range(k..=e, v);
                    n += 1;
                    from = k + v.len();
                }
                None => from = s,
            }
        }
    }
    n
}

/// Sequência de saída (mesma indentação, até um `return`): `R = E;` cujo único uso está numa
/// linha seguinte da sequência (`return R;`, `ctx->X = R;`, ...) é levado para esse uso — o local
/// morre no `return` (`rax = rdi; rdx = rsi; ctx->rdx = rdx; return rax;` → `ctx->rdx = rsi;
/// return rdi;`). `E` puro: nada no meio escreve o que ele lê; `E` com carga: nada no meio acessa
/// memória e o destino não tem outra carga. Devolve quantos.
pub fn forward_returns(lines: &mut Vec<String>) -> usize {
    use crate::typed::simplify as s;
    let indent = |l: &str| l.len() - l.trim_start().len();
    let gpr_def = |t: &str| -> Option<(&'static str, String)> {
        NAMES.iter().filter(|n| **n != "rsp").find_map(|n| match assign_of(t, n) {
            Some(("=", e)) => Some((*n, e.to_string())),
            _ => None,
        })
    };
    let run_line = |t: &str| !t.contains('{') && !t.contains('}') && !t.starts_with('#') && !t.ends_with(':') && (gpr_def(t).is_some() || (t.starts_with("ctx->r") && t.contains(" = ")));
    let mut n = 0;
    let mut i = 0;
    while i < lines.len() {
        if !lines[i].trim_start().starts_with("return ") {
            i += 1;
            continue;
        }
        let ind = indent(&lines[i]);
        let mut st = i;
        while st > 0 && indent(&lines[st - 1]) == ind && run_line(lines[st - 1].trim_start()) {
            st -= 1;
        }
        'again: loop {
            for j in st..i {
                let Some((r, e)) = gpr_def(lines[j].trim_start()) else { continue };
                if count_tok(&e, r) > 0 {
                    continue;
                }
                let kind = s::classify(&e);
                if matches!(kind, s::Kind::Effect) {
                    continue;
                }
                let code = |l: &str| l.split(" //").next().unwrap_or("").to_string();
                let users: Vec<usize> = (j + 1..=i).filter(|&k| count_tok(&code(&lines[k]), r) > 0).collect();
                let [k] = users[..] else { continue };
                let ck = code(&lines[k]);
                if count_tok(&ck, r) != 1 || assign_of(ck.trim_start(), r).is_some() {
                    continue;
                }
                let rd = s::reads_pub(&e);
                let ok = match kind {
                    s::Kind::Pure => (j + 1..k).all(|q| !s::conflicts_pub(&rd, &lines[q])),
                    _ => s::mem_ops_pub(&ck).0 == 0 && (j + 1..k).all(|q| s::mem_ops_pub(&lines[q]) == (0, 0, false) && !s::conflicts_pub(&rd, &lines[q])),
                };
                if !ok {
                    continue;
                }
                let kt = ck.trim_start().to_string();
                let new = if kt == format!("return {r};") {
                    format!("return {e};")
                } else if let Some(ty) = kt.strip_prefix("return static_cast<").and_then(|x| x.strip_suffix(&format!(">({r});"))) {
                    let bits = ty.trim_start_matches("uint").trim_end_matches("_t");
                    let narrow = s::is_primary(&e)
                        && (e.starts_with(&format!("static_cast<{ty}>("))
                            || e.starts_with(&format!("sc_load{bits}("))
                            || e.starts_with(&format!("sc_load_stack{bits}("))
                            || e.starts_with(&format!("sc::field_get<{ty}>(")));
                    if narrow { format!("return {e};") } else { format!("return static_cast<{ty}>({e});") }
                } else {
                    let wrapped = if s::is_primary(&e) { e.clone() } else { format!("({e})") };
                    s::replace_ident2(&kt, r, &e, &wrapped)
                };
                // `r15 = rax; rax = r15;` encaminhado vira `rax = rax;` (-Wself-assign): some com a linha.
                // idem `rdx = ctx->rdx; ctx->rdx = rdx;` → `ctx->rdx = ctx->rdx;` (no-op)
                if new.strip_suffix(';').and_then(|x| x.split_once(" = ")).is_some_and(|(a, b)| a == b) {
                    lines.remove(k);
                    i -= 1;
                } else {
                    let cmt = lines[k].find(" //").map(|x| lines[k][x..].to_string()).unwrap_or_default();
                    lines[k] = format!("{}{new}{cmt}", " ".repeat(ind));
                }
                lines.remove(j);
                i -= 1;
                n += 1;
                continue 'again;
            }
            break;
        }
        i += 1;
    }
    n
}

/// Linha de chamada nativa (`sc::call/icall/vcall`, com ou sem `rax = `) ou sincronização
/// `ctx->r = r;` antes dela.
fn call_line(l: &str) -> bool {
    let t = l.strip_prefix("rax = ").unwrap_or(l);
    t.starts_with("sc::call") || t.starts_with("sc::icall") || t.starts_with("sc::vcall")
}

/// Leva `R = E;` (R caller-saved, uso único) para dentro do argumento da chamada seguinte no
/// mesmo bloco: depois do `call` o valor antigo de R está morto (todo uso posterior é precedido
/// do `R = ctx->R` da recarga). `E` puro: nada no meio escreve o que ele lê; `E` com carga: nada
/// no meio acessa memória e a linha da chamada não tem outra carga (ordem D5 preservada: os
/// argumentos são avaliados antes do corpo do helper). Devolve quantos.
pub fn inline_call_args(v: &mut Vec<String>) -> usize {
    use crate::typed::simplify as s;
    let caller: Vec<&str> = regs_iter(CALLER).map(|i| NAMES[i]).collect();
    let mut n = 0;
    let mut j = 0;
    while j < v.len() {
        let is_sync = v[j].starts_with("ctx->") && caller.iter().any(|r| v[j] == format!("ctx->{r} = {r};"));
        if !call_line(&v[j]) && !is_sync {
            j += 1;
            continue;
        }
        let mut changed = false;
        for &r in &caller {
            let lhs_rax = r == "rax" && v[j].starts_with("rax = ");
            let code_j = v[j].split(" //").next().unwrap_or("");
            let cnt = count_tok(code_j, r) - usize::from(lhs_rax);
            if cnt != 1 {
                continue;
            }
            // sincronização `ctx->R = R;`: o local R ainda pode ser lido pela chamada que vem logo
            // depois (alvo `sc_load64(rax + 0x108)` de um `icall`, outro argumento) — aí o uso não é único
            if is_sync {
                let mut k = j + 1;
                let mut used = false;
                while k < v.len() {
                    let ck = v[k].split(" //").next().unwrap_or("");
                    let lhs = r == "rax" && ck.starts_with("rax = ");
                    if count_tok(ck, r) > usize::from(lhs) {
                        used = true;
                        break;
                    }
                    if call_line(&v[k]) {
                        break;
                    }
                    if ck.contains('{') || ck.contains('}') || ck.ends_with(':') || ck.starts_with('#') {
                        used = true; // saiu do bloco antes da chamada: conservador
                        break;
                    }
                    k += 1;
                }
                if used {
                    continue;
                }
            }
            // definição mais próxima
            let mut i = j;
            let mut found = None;
            while i > 0 {
                i -= 1;
                if count_tok(&v[i], r) > 0 || v[i].contains('{') || v[i].contains('}') || v[i].starts_with('#') {
                    if let Some(("=", e)) = assign_of(&v[i], r)
                        && count_tok(&v[i], r) == 1 + count_tok(e, r)
                    {
                        found = Some((i, e.to_string()));
                    }
                    break;
                }
            }
            let Some((i, e)) = found else { continue };
            if count_tok(&e, r) > 0 {
                continue;
            }
            let ok = match s::classify(&e) {
                s::Kind::Pure => {
                    let rd = s::reads_pub(&e);
                    (i + 1..j).all(|k| !s::conflicts_pub(&rd, &v[k]))
                }
                s::Kind::Load => {
                    let (loads, _, _) = s::mem_ops_pub(&v[j]);
                    loads == 0 && (i + 1..j).all(|k| s::mem_ops_pub(&v[k]) == (0, 0, false) && !s::conflicts_pub(&s::reads_pub(&e), &v[k]))
                }
                s::Kind::Effect => false,
            };
            if !ok {
                continue;
            }
            let (bare, wrapped) = (e.clone(), if s::is_primary(&e) { e.clone() } else { format!("({e})") });
            // só a ocorrência do argumento (não o `rax = ` do resultado nem o comentário)
            let line = std::mem::take(&mut v[j]);
            let (code, cmt) = match line.find(" //") {
                Some(k) => line.split_at(k),
                None => (line.as_str(), ""),
            };
            v[j] = if lhs_rax {
                format!("rax = {}{cmt}", s::replace_ident2(&code["rax = ".len()..], r, &bare, &wrapped))
            } else {
                format!("{}{cmt}", s::replace_ident2(code, r, &bare, &wrapped))
            };
            v.remove(i);
            j -= 1;
            n += 1;
            changed = true;
            break;
        }
        if !changed {
            j += 1;
        }
    }
    n
}
