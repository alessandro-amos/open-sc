//! Relaxação segura de pilha (D5).
//!
//! Acesso relativo a `rsp` — e a `rbp` **somente** quando `rbp` é provadamente o frame pointer —
//! usa `sc_load_stack*`/`sc_store_stack*` (sem barreira) apenas se a função **não materializa o
//! endereço do próprio frame**. Caso contrário vale a regra geral (TSO, `sc_load*`/`sc_store*`).
//!
//! Frame pointer provado (`fp_proven`):
//!  - as duas primeiras instruções da função são `push rbp` e `mov rbp, rsp`;
//!  - nenhuma outra instrução escreve `rbp` (em qualquer largura), exceto `pop rbp`/`leave` de
//!    epílogo;
//!  - fluxo de dados forward (estado de `rbp` ∈ {chamador, frame, outro, conflito}): toda
//!    instrução que lê `rbp` (base de memória ou operando) vê o estado "frame", exceto o próprio
//!    `push rbp` da entrada.
//!
//! Escape do frame (`escapes`), qualquer um basta:
//!  - `lea r, [rsp+x]`, ou `lea r, [rbp+x]` com `rbp` frame pointer (exceto destino `rsp`);
//!  - leitura de `rsp` como operando explícito (`mov r, rsp`, `push rsp`, `add r, rsp`…), exceto
//!    `add/sub/and rsp, x` (só ajusta o próprio `rsp`) e o `mov rbp, rsp` do prólogo quando o frame
//!    pointer é provado;
//!  - com frame pointer provado: leitura de `rbp` como operando explícito ou índice de memória,
//!    exceto `push rbp` da entrada e `mov rsp, rbp` de epílogo.

use super::cfg::FuncCfg;
use iced_x86::{Code, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StackSafety {
    pub fp_proven: bool,
    pub escapes: bool,
    /// Primeiro motivo de escape / de frame pointer não provado (diagnóstico no código gerado).
    pub escape_reason: Option<String>,
    pub fp_reason: Option<String>,
}

impl StackSafety {
    /// Acessos relativos a `rsp` podem usar a pilha segura.
    pub fn relax_rsp(&self) -> bool {
        !self.escapes
    }
    /// Acessos relativos a `rbp` podem usar a pilha segura.
    pub fn relax_rbp(&self) -> bool {
        self.fp_proven && !self.escapes
    }
    /// Sem relaxação nenhuma (modo instrução isolada).
    pub fn none() -> StackSafety {
        StackSafety { fp_proven: false, escapes: true, escape_reason: Some("relaxação desligada".into()), fp_reason: None }
    }
}

fn is_reg(r: Register, full: Register) -> bool {
    r != Register::None && r.full_register() == full
}

fn reads(a: OpAccess) -> bool {
    matches!(a, OpAccess::Read | OpAccess::CondRead | OpAccess::ReadWrite | OpAccess::ReadCondWrite)
}
fn writes(a: OpAccess) -> bool {
    matches!(a, OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RbpState {
    Caller,
    Frame,
    Other,
    Conflict,
}

pub fn analyze(cfg: &FuncCfg) -> StackSafety {
    let mut fac = InstructionInfoFactory::new();
    let entry = cfg.entry;
    let first = cfg.insns.get(&entry);
    let second = first.and_then(|i| cfg.insns.get(&i.next_ip()));
    let prologue_push = first.is_some_and(|i| i.code() == Code::Push_r64 && i.op0_register() == Register::RBP);
    let prologue_mov = second.filter(|i| {
        matches!(i.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
            && i.op_kind(0) == OpKind::Register
            && i.op_kind(1) == OpKind::Register
            && i.op0_register() == Register::RBP
            && i.op1_register() == Register::RSP
    });
    let prologue_mov_addr = prologue_mov.map(|i| i.ip());

    // ---- frame pointer provado ----
    let mut fp_reason: Option<String> = None;
    if !prologue_push || prologue_mov.is_none() {
        fp_reason = Some("prólogo não é push rbp; mov rbp, rsp".into());
    }
    // Escritas em rbp permitidas: mov do prólogo, pop rbp, leave.
    if fp_reason.is_none() {
        for (&a, ins) in &cfg.insns {
            if Some(a) == prologue_mov_addr {
                continue;
            }
            let pop_rbp = ins.code() == Code::Pop_r64 && ins.op0_register() == Register::RBP;
            let leave = ins.mnemonic() == Mnemonic::Leave;
            let info = fac.info(ins);
            let w = info.used_registers().iter().any(|u| is_reg(u.register(), Register::RBP) && writes(u.access()));
            if w && !pop_rbp && !leave {
                fp_reason = Some(format!("rbp escrito em {a:#x}"));
                break;
            }
        }
    }
    // Fluxo de dados: todo uso de rbp vê o estado Frame.
    if fp_reason.is_none() {
        let mut st: BTreeMap<u64, RbpState> = BTreeMap::new();
        st.insert(entry, RbpState::Caller);
        let mut work = vec![entry];
        while let Some(a) = work.pop() {
            let ins = &cfg.insns[&a];
            let s = st[&a];
            let out = if Some(a) == prologue_mov_addr {
                RbpState::Frame
            } else if (ins.code() == Code::Pop_r64 && ins.op0_register() == Register::RBP) || ins.mnemonic() == Mnemonic::Leave {
                RbpState::Other
            } else {
                s
            };
            for t in cfg.local_succs(a) {
                let m = match st.get(&t) {
                    None => out,
                    Some(&o) if o == out => o,
                    Some(_) => RbpState::Conflict,
                };
                if st.get(&t) != Some(&m) {
                    st.insert(t, m);
                    work.push(t);
                }
            }
        }
        for (&a, ins) in &cfg.insns {
            if a == entry || Some(a) == prologue_mov_addr {
                continue;
            }
            let leave = ins.mnemonic() == Mnemonic::Leave;
            let info = fac.info(ins);
            let uses_rbp = leave
                || info.used_registers().iter().any(|u| is_reg(u.register(), Register::RBP) && reads(u.access()))
                || info.used_memory().iter().any(|m| is_reg(m.base(), Register::RBP) || is_reg(m.index(), Register::RBP));
            if uses_rbp && st.get(&a).copied() != Some(RbpState::Frame) {
                fp_reason = Some(format!("rbp lido em {a:#x} fora do frame ({:?})", st.get(&a)));
                break;
            }
        }
    }
    let fp_proven = fp_reason.is_none();

    // ---- escape do frame ----
    let mut escape_reason: Option<String> = None;
    'outer: for (&a, ins) in &cfg.insns {
        let info = fac.info(ins);
        let m = ins.mnemonic();
        for i in 0..ins.op_count() {
            match ins.op_kind(i) {
                OpKind::Memory => {
                    let base = ins.memory_base();
                    let idx = ins.memory_index();
                    if m == Mnemonic::Lea {
                        let dest_rsp = is_reg(ins.op0_register(), Register::RSP);
                        if !dest_rsp && (is_reg(base, Register::RSP) || (fp_proven && is_reg(base, Register::RBP))) {
                            escape_reason = Some(format!("lea do frame em {a:#x}"));
                            break 'outer;
                        }
                    }
                    if fp_proven && is_reg(idx, Register::RBP) {
                        escape_reason = Some(format!("rbp como índice em {a:#x}"));
                        break 'outer;
                    }
                }
                OpKind::Register => {
                    let r = ins.op_register(i);
                    if !reads(info.op_access(i)) {
                        continue;
                    }
                    if is_reg(r, Register::RSP) {
                        let adjust = i == 0 && matches!(m, Mnemonic::Add | Mnemonic::Sub | Mnemonic::And);
                        let fp_mov = fp_proven && Some(a) == prologue_mov_addr;
                        if !adjust && !fp_mov {
                            escape_reason = Some(format!("rsp lido como valor em {a:#x}"));
                            break 'outer;
                        }
                    }
                    if fp_proven && is_reg(r, Register::RBP) {
                        let entry_push = a == entry;
                        let epilogue_mov = matches!(ins.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
                            && is_reg(ins.op0_register(), Register::RSP);
                        if !entry_push && !epilogue_mov {
                            escape_reason = Some(format!("rbp lido como valor em {a:#x}"));
                            break 'outer;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    StackSafety { fp_proven, escapes: escape_reason.is_some(), escape_reason, fp_reason }
}
