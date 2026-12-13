//! Liveness das 6 flags de status (D2): análise backward sobre o CFG da função com os dados de
//! RFLAGS do `iced-x86` (`rflags_read/modified`, que já unem written|cleared|set|undefined).
//!
//! Regras além do `iced-x86`:
//! - `call` (direto ou indireto): nenhuma flag lida (ABI) e todas mortas depois (o chamado as
//!   destrói); no código gerado o call não calcula nada.
//! - Fronteiras da função (`ret`, tail call, armadilha): nada vivo (as flags não fazem parte da
//!   ABI SysV).
//! - shift/rotate por `cl`: com contagem mascarada 0 as flags ficam como estavam, então a
//!   instrução *lê* as flags que modifica e não mata nenhuma (o gerado calcula sob `if (c)`).
//! - shift/rotate por imediato com contagem mascarada 0: não lê nem escreve nada.
//! - exceções (D7): o `call` coberto por call site tem o landing pad como sucessor
//!   ([`FuncCfg::local_succs`]); como o `call` mata todas as flags, nada vivo no landing pad
//!   "sobe" para antes do `call`. Registradores (inclusive `rax`/`rdx` que o `catch` grava na
//!   entrada do landing pad) moram sempre no `CpuCtx`, fora desta análise: nunca há local C++ a
//!   preservar para eles.

use super::cfg::FuncCfg;
use iced_x86::{FlowControl, Instruction, Mnemonic, OpKind, RflagsBits};
use std::collections::BTreeMap;

/// Conjunto de flags de status (bit 0..5 = CF PF AF ZF SF OF).
pub type Flags = u8;
pub const CF: Flags = 1;
pub const PF: Flags = 2;
pub const AF: Flags = 4;
pub const ZF: Flags = 8;
pub const SF: Flags = 16;
pub const OF: Flags = 32;
pub const ALL: Flags = 63;

/// (bit, nome do local C++, constante RFLAGS de sc_flags.h), na ordem de `sc_flags_pack`.
pub const FLAG_NAMES: [(Flags, &str, &str); 6] =
    [(CF, "cf", "SC_CF"), (PF, "pf", "SC_PF"), (AF, "af", "SC_AF"), (ZF, "zf", "SC_ZF"), (SF, "sf", "SC_SF"), (OF, "of", "SC_OF")];

pub fn from_iced(b: u32) -> Flags {
    let mut f = 0;
    if b & RflagsBits::CF != 0 {
        f |= CF;
    }
    if b & RflagsBits::PF != 0 {
        f |= PF;
    }
    if b & RflagsBits::AF != 0 {
        f |= AF;
    }
    if b & RflagsBits::ZF != 0 {
        f |= ZF;
    }
    if b & RflagsBits::SF != 0 {
        f |= SF;
    }
    if b & RflagsBits::OF != 0 {
        f |= OF;
    }
    f
}

pub fn names(f: Flags) -> String {
    let v: Vec<&str> = FLAG_NAMES.iter().filter(|(b, _, _)| f & b != 0).map(|(_, n, _)| *n).collect();
    if v.is_empty() { "-".into() } else { v.join(",") }
}

/// Efeito de uma instrução sobre as flags de status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InsnFlags {
    /// Lidas pela instrução (inclui as preservadas condicionalmente).
    pub uses: Flags,
    /// Certamente redefinidas (mortas antes da instrução).
    pub kills: Flags,
    /// Que a instrução pode alterar (o gerado calcula as vivas destas).
    pub modified: Flags,
    /// Indefinidas pela Intel (valor determinístico no gerado; excluídas no teste por instrução).
    pub undefined: Flags,
}

fn is_shift_rotate(m: Mnemonic) -> bool {
    matches!(
        m,
        Mnemonic::Shl
            | Mnemonic::Sal
            | Mnemonic::Shr
            | Mnemonic::Sar
            | Mnemonic::Rol
            | Mnemonic::Ror
            | Mnemonic::Rcl
            | Mnemonic::Rcr
            | Mnemonic::Shld
            | Mnemonic::Shrd
    )
}

/// Contagem mascarada de um shift/rotate por imediato (None se a contagem vem de `cl`).
pub fn shift_imm_count(ins: &Instruction) -> Option<u32> {
    // shld/shrd: contagem no operando 2
    let ci = if matches!(ins.mnemonic(), Mnemonic::Shld | Mnemonic::Shrd) { 2 } else { 1 };
    if ins.op_count() <= ci {
        return None;
    }
    match ins.op_kind(ci) {
        OpKind::Register => None,
        _ => {
            let w = if ins.op_kind(0) == OpKind::Register { ins.op0_register().size() } else { ins.memory_size().size() };
            let mask = if w == 8 { 63 } else { 31 };
            Some(ins.immediate(ci) as u32 & mask)
        }
    }
}

pub fn insn_flags(ins: &Instruction) -> InsnFlags {
    if matches!(ins.flow_control(), FlowControl::Call | FlowControl::IndirectCall) {
        return InsnFlags { uses: 0, kills: ALL, modified: 0, undefined: 0 };
    }
    let read = from_iced(ins.rflags_read());
    let modified = from_iced(ins.rflags_modified());
    let undefined = from_iced(ins.rflags_undefined());
    if is_shift_rotate(ins.mnemonic()) {
        return match shift_imm_count(ins) {
            Some(0) => InsnFlags::default(),
            Some(_) => InsnFlags { uses: read, kills: modified, modified, undefined },
            // contagem em CL: com contagem 0 as flags passam intactas, então nada é morto (kills 0)
            // e o que estiver vivo depois continua vivo antes; nenhuma leitura extra é necessária.
            None => InsnFlags { uses: read, kills: 0, modified, undefined },
        };
    }
    InsnFlags { uses: read, kills: modified, modified, undefined }
}

/// Resultado: flags vivas na entrada e na saída de cada instrução.
#[derive(Debug, Clone, Default)]
pub struct Liveness {
    pub live_in: BTreeMap<u64, Flags>,
    pub live_out: BTreeMap<u64, Flags>,
}

impl Liveness {
    /// Flags que a instrução em `a` precisa calcular (modificadas ∩ vivas na saída).
    pub fn emit(&self, cfg: &FuncCfg, a: u64) -> Flags {
        insn_flags(&cfg.insns[&a]).modified & self.live_out.get(&a).copied().unwrap_or(0)
    }
    pub fn entry_live(&self, cfg: &FuncCfg) -> Flags {
        self.live_in.get(&cfg.entry).copied().unwrap_or(0)
    }
}

/// Ponto fixo backward: live_out(i) = ∪ live_in(sucessores locais); live_in(i) = uses(i) ∪
/// (live_out(i) − kills(i)).
pub fn analyze(cfg: &FuncCfg) -> Liveness {
    let info: BTreeMap<u64, InsnFlags> = cfg.insns.iter().map(|(&a, i)| (a, insn_flags(i))).collect();
    let succs: BTreeMap<u64, Vec<u64>> = cfg.insns.keys().map(|&a| (a, cfg.local_succs(a))).collect();
    let mut live_in: BTreeMap<u64, Flags> = cfg.insns.keys().map(|&a| (a, 0)).collect();
    let mut live_out: BTreeMap<u64, Flags> = live_in.clone();
    loop {
        let mut changed = false;
        for &a in cfg.insns.keys().rev() {
            let out = succs[&a].iter().fold(0, |acc, s| acc | live_in.get(s).copied().unwrap_or(0));
            let f = info[&a];
            let inn = f.uses | (out & !f.kills);
            if live_out[&a] != out || live_in[&a] != inn {
                live_out.insert(a, out);
                live_in.insert(a, inn);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    Liveness { live_in, live_out }
}
