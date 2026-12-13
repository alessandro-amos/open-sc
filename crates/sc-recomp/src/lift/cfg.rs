//! CFG intra-função (D4): descida recursiva a partir do início da função, com as mesmas regras
//! de `sc-analyze` (Fase 0) para fallthrough em outra entrada (tail call implícita), chamada a
//! função/import que não retorna e `int3`. `jmp` indireto vira `switch` quando o site está em
//! `jump_tables` (alvos de `jump_table_targets`) e tail call indireta caso contrário.
//!
//! Exceções (D7): todos os landing pads da LSDA da função são raízes da descida (rótulos
//! `L_<hex>`), e cada `call` coberto por um call site com landing pad ganha a aresta
//! `call → landing pad` em [`FuncCfg::local_succs`] (liveness de flags e fluxo de `rbp` do D5 a
//! enxergam). O emissor envolve esses `call` em `try`/`catch` ([`FuncCfg::eh_calls`]).

use super::program::Program;
use anyhow::{Result, bail};
use iced_x86::{ConditionCode, FlowControl, Instruction, Mnemonic};
use std::collections::{BTreeMap, BTreeSet};

/// Destino de um desvio direto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Dest {
    /// Rótulo dentro da própria função.
    Local(u64),
    /// Início de outra função guest (tail call / chamada direta para `sc_fn_<hex>`).
    Func(u64),
    /// Stub de `__TEXT,__stubs` (import).
    Stub(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Flow {
    /// Instrução comum: segue para `fall`.
    Next,
    Jcc { cc: ConditionCode, target: Dest },
    Jmp { target: Dest },
    Call { target: Dest, returns: bool },
    CallIndirect,
    /// `jmp` indireto de jump table (site em `jump_tables`).
    Switch,
    /// `jmp` indireto que é tail call.
    JmpIndirect,
    Ret,
    /// `ud2`, `int3`, `hlt`, `int n`.
    Trap,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub start: u64,
    pub insns: Vec<u64>,
}

#[derive(Debug, Clone)]
pub struct FuncCfg {
    pub entry: u64,
    pub insns: BTreeMap<u64, Instruction>,
    pub flow: BTreeMap<u64, Flow>,
    /// Para instruções que caem na seguinte (Next, Jcc, Call que retorna, CallIndirect, int3
    /// seguido de código): destino do fallthrough.
    pub fall: BTreeMap<u64, Dest>,
    /// Alvos locais de desvio (precisam de rótulo).
    pub targets: BTreeSet<u64>,
    /// Destino de cada entrada de cada jump table (site → alvos na ordem do índice).
    pub switches: BTreeMap<u64, Vec<Dest>>,
    pub blocks: Vec<Block>,
    /// D7: `call` (direto ou indireto) coberto por call site com landing pad.
    pub eh_calls: BTreeMap<u64, EhCall>,
    /// D7: todos os landing pads da LSDA da função (raízes da descida).
    pub landing_pads: BTreeSet<u64>,
}

/// Call site de exceção de uma instrução `call` (D7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EhCall {
    pub landing_pad: u64,
    /// 0 = cleanup puro; senão chave da cadeia em `FuncEh::chains`.
    pub action: u64,
}

impl FuncCfg {
    /// Sucessores locais (para análises de fluxo de dados).
    pub fn local_succs(&self, a: u64) -> Vec<u64> {
        let mut v = Vec::new();
        let mut push = |d: &Dest| {
            if let Dest::Local(t) = d
                && !v.contains(t)
            {
                v.push(*t);
            }
        };
        match &self.flow[&a] {
            Flow::Jcc { target, .. } => push(target),
            Flow::Jmp { target } => push(target),
            Flow::Switch => self.switches[&a].iter().for_each(&mut push),
            _ => {}
        }
        if let Some(f) = self.fall.get(&a) {
            push(f);
        }
        if let Some(e) = self.eh_calls.get(&a) {
            push(&Dest::Local(e.landing_pad));
        }
        v
    }

    /// Bloco que contém `a`.
    pub fn block_of(&self, a: u64) -> Option<&Block> {
        let i = self.blocks.partition_point(|b| b.start <= a);
        let b = self.blocks.get(i.checked_sub(1)?)?;
        b.insns.contains(&a).then_some(b)
    }
}

fn classify_jump(prog: &Program, entry: u64, t: u64) -> Result<Dest> {
    if prog.in_stubs(t) {
        Ok(Dest::Stub(t))
    } else if t != entry && prog.is_entry(t) {
        Ok(Dest::Func(t))
    } else if prog.in_text(t) {
        Ok(Dest::Local(t))
    } else {
        bail!("desvio para fora de __text/__stubs: {t:#x}")
    }
}

/// `ud2`, `int3`, nop, início de outra função ou byte inválido em `a` (nada executável depois
/// de uma chamada que não retorna) — mesma regra de `sc-analyze`.
fn is_trap_at(prog: &Program, a: u64) -> bool {
    if prog.is_entry(a) {
        return true;
    }
    match prog.decode_at(a) {
        Some(i) => matches!(i.mnemonic(), Mnemonic::Ud2 | Mnemonic::Int3 | Mnemonic::Nop),
        None => true,
    }
}

/// Monta o CFG da função que começa em `entry`.
pub fn build(prog: &Program, entry: u64) -> Result<FuncCfg> {
    if !prog.in_text(entry) {
        bail!("{entry:#x} fora de __text");
    }
    let mut insns: BTreeMap<u64, Instruction> = BTreeMap::new();
    let mut flow: BTreeMap<u64, Flow> = BTreeMap::new();
    let mut fall: BTreeMap<u64, Dest> = BTreeMap::new();
    let mut targets: BTreeSet<u64> = BTreeSet::from([entry]);
    let mut switches: BTreeMap<u64, Vec<Dest>> = BTreeMap::new();
    // D7: landing pads como raízes (a entrada é visitada primeiro).
    let mut landing_pads = BTreeSet::new();
    if let Some(fe) = prog.eh.get(&entry) {
        for lp in fe.landing_pads() {
            match classify_jump(prog, entry, lp)? {
                Dest::Local(t) => {
                    landing_pads.insert(t);
                    targets.insert(t);
                }
                d => bail!("função {entry:#x}: landing pad {lp:#x} não é local ({d:?})"),
            }
        }
    }
    let mut work: Vec<u64> = landing_pads.iter().rev().copied().collect();
    work.push(entry);
    while let Some(start) = work.pop() {
        let mut a = start;
        loop {
            if insns.contains_key(&a) {
                break;
            }
            let Some(ins) = prog.decode_at(a) else {
                bail!("função {entry:#x}: opcode inválido ou fora de __text em {a:#x}");
            };
            insns.insert(a, ins);
            let next = ins.next_ip();
            let mut falls = false;
            let f = match ins.flow_control() {
                FlowControl::Next => {
                    falls = true;
                    Flow::Next
                }
                FlowControl::ConditionalBranch => {
                    let target = classify_jump(prog, entry, ins.near_branch_target())?;
                    if let Dest::Local(t) = target {
                        work.push(t);
                        targets.insert(t);
                    }
                    falls = true;
                    Flow::Jcc { cc: ins.condition_code(), target }
                }
                FlowControl::UnconditionalBranch => {
                    let target = classify_jump(prog, entry, ins.near_branch_target())?;
                    if let Dest::Local(t) = target {
                        work.push(t);
                        targets.insert(t);
                    }
                    Flow::Jmp { target }
                }
                FlowControl::Call => {
                    let t = ins.near_branch_target();
                    let target = if prog.in_stubs(t) {
                        Dest::Stub(t)
                    } else if prog.is_entry(t) {
                        Dest::Func(t)
                    } else {
                        bail!("função {entry:#x}: call em {a:#x} para {t:#x}, que não é início de função nem stub");
                    };
                    let returns = !prog.is_noreturn_target(t) || (!prog.in_stubs(t) && !is_trap_at(prog, next));
                    falls = returns;
                    Flow::Call { target, returns }
                }
                FlowControl::IndirectCall => {
                    falls = true;
                    Flow::CallIndirect
                }
                FlowControl::IndirectBranch => {
                    if let Some(jt) = prog.jump_tables.get(&a) {
                        let mut ds = Vec::with_capacity(jt.targets.len());
                        for &t in &jt.targets {
                            let d = classify_jump(prog, entry, t)?;
                            if let Dest::Local(t) = d {
                                work.push(t);
                                targets.insert(t);
                            }
                            ds.push(d);
                        }
                        switches.insert(a, ds);
                        Flow::Switch
                    } else {
                        Flow::JmpIndirect
                    }
                }
                FlowControl::Return => Flow::Ret,
                FlowControl::Interrupt => {
                    falls = ins.mnemonic() == Mnemonic::Int3 && !is_trap_at(prog, next);
                    Flow::Trap
                }
                FlowControl::Exception => Flow::Trap,
                FlowControl::XbeginXabortXend => bail!("função {entry:#x}: xbegin/xabort em {a:#x}"),
            };
            flow.insert(a, f);
            if !falls {
                break;
            }
            if next != entry && prog.is_entry(next) {
                fall.insert(a, Dest::Func(next));
                break;
            }
            fall.insert(a, Dest::Local(next));
            a = next;
        }
    }

    // Sem sobreposição de instruções (salto para o meio de outra instrução).
    let mut prev: Option<&Instruction> = None;
    for ins in insns.values() {
        if let Some(p) = prev
            && p.next_ip() > ins.ip()
        {
            bail!("função {entry:#x}: instruções sobrepostas em {:#x} e {:#x}", p.ip(), ins.ip());
        }
        prev = Some(ins);
    }

    // Blocos básicos em ordem de endereço.
    let mut blocks: Vec<Block> = Vec::new();
    let mut prev_falls_into: Option<u64> = None;
    for (&a, _) in &insns {
        let continues = prev_falls_into == Some(a) && !targets.contains(&a);
        if continues {
            blocks.last_mut().unwrap().insns.push(a);
        } else {
            blocks.push(Block { start: a, insns: vec![a] });
        }
        // Bloco continua só depois de instrução sem desvio (Next, Call que retorna, call indireto).
        prev_falls_into = match (&flow[&a], fall.get(&a)) {
            (Flow::Next | Flow::Call { .. } | Flow::CallIndirect, Some(Dest::Local(n))) => Some(*n),
            _ => None,
        };
    }

    // D7: call sites com landing pad das instruções `call`.
    let mut eh_calls = BTreeMap::new();
    if let Some(fe) = prog.eh.get(&entry) {
        for (&a, f) in &flow {
            if !matches!(f, Flow::Call { .. } | Flow::CallIndirect) {
                continue;
            }
            if let Some(cs) = fe.call_site_for(insns[&a].next_ip())
                && cs.landing_pad != 0
            {
                eh_calls.insert(a, EhCall { landing_pad: cs.landing_pad, action: cs.action });
            }
        }
    }

    Ok(FuncCfg { entry, insns, flow, fall, targets, switches, blocks, eh_calls, landing_pads })
}
