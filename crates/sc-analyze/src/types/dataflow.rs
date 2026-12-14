//! Interpretação abstrata intraprocedural (por função) sobre o CFG decodificado com `iced-x86`.
//!
//! Cada registrador de 64 bits (e cada slot de 8 bytes da pilha) carrega um valor simbólico
//! `Val = deref(…deref(base + p0)… + pN) + add`, com `base` ∈ {argumento inteiro de entrada,
//! retorno de uma chamada, constante absoluta, ponteiro de pilha da entrada}. O reticulado é
//! plano (valor conhecido ou desconhecido), o encontro em junções é a igualdade, e o ponto fixo
//! é calculado por worklist em ordem de endereço (determinístico). Na passada final, cada
//! instrução emite os fatos factuais: acessos `[base + off]`, chamadas (diretas, imports,
//! virtuais `call [[obj+k]+slot*8]`), stores e constantes `imm32`.

use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, MemorySize, Mnemonic, OpAccess, OpKind, Register};
use std::collections::{BTreeMap, BTreeSet};

/// Registradores de argumento inteiro (System V), por número de GPR do `iced` (`Register::number`).
pub const ARG_REGS: [usize; 6] = [7, 6, 2, 1, 8, 9];
const CALLER_SAVED: [usize; 9] = [0, 1, 2, 6, 7, 8, 9, 10, 11];
const RSP: usize = 4;
const RBP: usize = 5;
const MAX_PATH: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Base {
    /// i-ésimo argumento inteiro na entrada (0 = `rdi`).
    Arg(u8),
    /// Valor de `rax` após a chamada no endereço dado.
    Ret(u64),
    /// Constante absoluta (endereço global ou imediato).
    Abs,
    /// `rsp` na entrada da função.
    Frame,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Val {
    pub base: Base,
    pub path: [i64; MAX_PATH],
    pub plen: u8,
    pub add: i64,
    /// Largura do último load que produziu o valor (0 = endereço/valor não carregado).
    pub lw: u8,
}

impl Val {
    pub fn new(base: Base) -> Val {
        Val { base, path: [0; MAX_PATH], plen: 0, add: 0, lw: 0 }
    }
    pub fn abs(c: i64) -> Val {
        Val { add: c, ..Val::new(Base::Abs) }
    }
    pub fn arg(i: u8) -> Val {
        Val::new(Base::Arg(i))
    }
    pub fn norm(self) -> Val {
        Val { add: 0, lw: 0, ..self }
    }
    pub fn path(&self) -> &[i64] {
        &self.path[..self.plen as usize]
    }
    pub fn is_ptrlike(&self) -> bool {
        self.lw == 0 || self.lw == 8
    }
    /// `Arg(i)` puro (sem deref), com deslocamento `add`.
    pub fn as_arg_addr(&self) -> Option<(u8, i64)> {
        match self.base {
            Base::Arg(i) if self.plen == 0 => Some((i, self.add)),
            _ => None,
        }
    }
    /// Constante absoluta pura.
    pub fn as_const(&self) -> Option<i64> {
        (self.base == Base::Abs && self.plen == 0).then_some(self.add)
    }
    fn deref(self, off: i64, w: u8) -> Option<Val> {
        if !self.is_ptrlike() || self.plen as usize >= MAX_PATH || self.base == Base::Frame && self.plen == 0 {
            return None;
        }
        let mut v = self;
        v.path[v.plen as usize] = off;
        v.plen += 1;
        v.add = 0;
        v.lw = w;
        Some(v)
    }
    pub fn describe(&self) -> String {
        let mut s = match self.base {
            Base::Arg(i) => format!("arg{i}"),
            Base::Ret(a) => format!("ret@{a:#x}"),
            Base::Abs => "abs".into(),
            Base::Frame => "frame".into(),
        };
        for p in self.path() {
            s = format!("[{s}{p:+#x}]");
        }
        if self.add != 0 || self.plen == 0 && self.base == Base::Abs {
            s = format!("{s}{:+#x}", self.add);
        }
        s
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    Int,
    Float,
    Double,
    Xmm,
    Other,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Int => "int",
            Kind::Float => "float",
            Kind::Double => "double",
            Kind::Xmm => "xmm128",
            Kind::Other => "other",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Acc {
    pub site: u64,
    /// Endereço-base normalizado (sem `add`).
    pub base: Val,
    pub off: i64,
    pub width: u8,
    pub kind: Kind,
    pub write: bool,
    pub indexed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Direct(u64),
    Import(String),
    /// `call [[obj] + disp]`: `obj` = endereço do subobjeto cujo vptr foi lido.
    Virtual { obj: Val, disp: i64 },
    Indirect,
}

#[derive(Clone, Debug)]
pub struct CallF {
    pub site: u64,
    pub target: Target,
    /// (posição do argumento inteiro 0..6, valor) para os registradores com valor conhecido.
    pub args: Vec<(u8, Val)>,
    /// Bits dos registradores de argumento escritos desde a última chamada em todo caminho
    /// (exclui registradores usados para formar o alvo indireto).
    pub def: u8,
    /// Houve outra chamada antes desta em todos os caminhos: os registradores de argumento
    /// definidos desde então são exatamente os argumentos (limite superior de aridade).
    pub exact: bool,
}

impl CallF {
    pub fn arg(&self, j: u8) -> Option<Val> {
        self.args.iter().find(|(k, _)| *k == j).map(|(_, v)| *v)
    }
    /// Limite inferior do número de argumentos inteiros (prefixo contíguo de `def`).
    pub fn n_args_lb(&self) -> u8 {
        let mut n = 0;
        while n < 6 && self.def & (1 << n) != 0 {
            n += 1;
        }
        n
    }
    /// Limite superior do número de argumentos inteiros (se `exact`).
    pub fn n_args_ub(&self) -> Option<u8> {
        self.exact.then(|| 8 - self.def.leading_zeros() as u8)
    }
}

#[derive(Clone, Debug)]
pub struct StoreF {
    pub site: u64,
    pub base: Val,
    pub off: i64,
    pub width: u8,
    pub src: Val,
}

#[derive(Clone, Debug)]
pub struct ConstF {
    pub site: u64,
    pub imm: u32,
    pub mnem: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub accs: Vec<Acc>,
    pub calls: Vec<CallF>,
    pub stores: Vec<StoreF>,
    pub consts: Vec<ConstF>,
    /// Bits dos argumentos de entrada efetivamente lidos (exceto repasse intocado em chamada).
    pub used_args: u8,
    /// `rax` em cada `ret`.
    pub rets: Vec<Option<Val>>,
    pub insns: u32,
    pub truncated: bool,
}

#[derive(Clone, PartialEq, Debug)]
struct St {
    r: [Option<Val>; 16],
    stk: BTreeMap<i64, Val>,
    def: u8,
    called: bool,
}

impl St {
    fn entry() -> St {
        let mut r = [None; 16];
        for (i, &g) in ARG_REGS.iter().enumerate() {
            r[g] = Some(Val::arg(i as u8));
        }
        r[RSP] = Some(Val::new(Base::Frame));
        St { r, stk: BTreeMap::new(), def: 0, called: false }
    }
    fn meet(&mut self, o: &St) -> bool {
        let mut changed = false;
        for i in 0..16 {
            if self.r[i].is_some() && self.r[i] != o.r[i] {
                self.r[i] = None;
                changed = true;
            }
        }
        let before = self.stk.len();
        self.stk.retain(|k, v| o.stk.get(k) == Some(v));
        changed |= before != self.stk.len();
        let d = self.def & o.def;
        changed |= d != self.def;
        self.def = d;
        if self.called && !o.called {
            self.called = false;
            changed = true;
        }
        changed
    }
    fn get(&self, reg: Register) -> Option<Val> {
        let full = reg.full_register();
        if !full.is_gpr64() {
            return None;
        }
        let v = self.r[full.number()]?;
        if reg.is_gpr64() {
            Some(v)
        } else if reg.is_gpr32() {
            if let Some(c) = v.as_const() {
                Some(Val::abs(c as u32 as i64))
            } else if matches!(v.lw, 1 | 2 | 4) {
                Some(v)
            } else {
                None
            }
        } else {
            None
        }
    }
    fn set(&mut self, reg: Register, v: Option<Val>) {
        let full = reg.full_register();
        if !full.is_gpr64() {
            return;
        }
        self.r[full.number()] = if reg.is_gpr64() || reg.is_gpr32() { v } else { None };
    }
    fn stk_write(&mut self, off: i64, w: u8, v: Option<Val>) {
        let lo = off - 7;
        let hi = off + w.max(1) as i64;
        let ks: Vec<i64> = self.stk.range(lo..hi).map(|(k, _)| *k).collect();
        for k in ks {
            self.stk.remove(&k);
        }
        if w == 8 {
            if let Some(v) = v {
                self.stk.insert(off, v);
            }
        }
    }
    fn load(&self, base: Val, off: i64, w: u8, indexed: bool) -> Option<Val> {
        if indexed {
            return None;
        }
        if base.base == Base::Frame && base.plen == 0 {
            return if w == 8 { self.stk.get(&off).copied() } else { None };
        }
        base.deref(off, w)
    }
}

/// Endereço de um operando de memória: (base normalizada, deslocamento, indexado?).
fn mem_addr(st: &St, ins: &Instruction) -> Option<(Val, i64, bool)> {
    if matches!(ins.memory_segment(), Register::FS | Register::GS) {
        return None;
    }
    if ins.is_ip_rel_memory_operand() {
        return Some((Val::abs(0), ins.ip_rel_memory_address() as i64, false));
    }
    let base = ins.memory_base();
    let idx = ins.memory_index();
    let disp = ins.memory_displacement64() as i64;
    let mut v = if base == Register::None {
        Val::abs(0)
    } else {
        let v = st.get(base)?;
        if !v.is_ptrlike() || !base.is_gpr64() {
            return None;
        }
        v
    };
    let mut indexed = false;
    if idx != Register::None {
        match st.get(idx).and_then(|iv| iv.as_const()) {
            Some(c) => v.add = v.add.wrapping_add(c.wrapping_mul(ins.memory_index_scale() as i64)),
            None => indexed = true,
        }
    }
    let off = v.add.wrapping_add(disp);
    Some((v.norm(), off, indexed))
}

fn mem_kind(ms: MemorySize) -> (u8, Kind) {
    let sz = ms.size();
    let et = ms.element_type();
    let k = if sz == 16 {
        Kind::Xmm
    } else {
        match et {
            MemorySize::Float32 => Kind::Float,
            MemorySize::Float64 => Kind::Double,
            MemorySize::Float80 | MemorySize::Float16 => Kind::Other,
            _ if sz <= 8 => Kind::Int,
            _ => Kind::Other,
        }
    };
    (sz.min(255) as u8, k)
}

fn interesting(base: &Val) -> bool {
    match base.base {
        Base::Arg(_) | Base::Ret(_) => true,
        Base::Abs => base.plen >= 1,
        Base::Frame => false,
    }
}

fn is_write(a: OpAccess) -> bool {
    matches!(a, OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite)
}
fn is_read(a: OpAccess) -> bool {
    matches!(a, OpAccess::Read | OpAccess::CondRead | OpAccess::ReadWrite | OpAccess::ReadCondWrite)
}

/// Mapa de imports usado para classificar alvos de chamada.
pub struct CallEnv<'a> {
    pub stubs: &'a BTreeMap<u64, String>,
    pub slots: &'a BTreeMap<u64, String>,
}

struct Ctx<'a> {
    env: &'a CallEnv<'a>,
    fac: InstructionInfoFactory,
    start: u64,
    end: u64,
}

impl Ctx<'_> {
    fn classify_target(&self, st: &St, ins: &Instruction) -> (Target, u8) {
        let mut mask = 0u8; // bits de registradores de argumento usados para formar o alvo
        let mut note = |r: Register| {
            let f = r.full_register();
            if f.is_gpr64() {
                if let Some(j) = ARG_REGS.iter().position(|&g| g == f.number()) {
                    mask |= 1 << j;
                }
            }
        };
        let t = match ins.op0_kind() {
            OpKind::NearBranch64 | OpKind::NearBranch32 => {
                let t = ins.near_branch_target();
                match self.env.stubs.get(&t) {
                    Some(n) => Target::Import(n.clone()),
                    None => Target::Direct(t),
                }
            }
            OpKind::Memory => {
                note(ins.memory_base());
                note(ins.memory_index());
                if ins.is_ip_rel_memory_operand() {
                    match self.env.slots.get(&ins.ip_rel_memory_address()) {
                        Some(n) => Target::Import(n.clone()),
                        None => Target::Indirect,
                    }
                } else {
                    match mem_addr(st, ins).and_then(|(b, o, ix)| st.load(b, o, 8, ix)) {
                        Some(fv) => virt(fv),
                        None => Target::Indirect,
                    }
                }
            }
            OpKind::Register => {
                note(ins.op0_register());
                match st.get(ins.op0_register()) {
                    Some(fv) => virt(fv),
                    None => Target::Indirect,
                }
            }
            _ => Target::Indirect,
        };
        (t, mask)
    }

    fn emit_call(&self, st: &St, ins: &Instruction, f: &mut Facts) {
        let (target, mask) = self.classify_target(st, ins);
        let mut args = vec![];
        for (j, &g) in ARG_REGS.iter().enumerate() {
            if let Some(v) = st.r[g] {
                args.push((j as u8, v));
            }
        }
        f.calls.push(CallF { site: ins.ip(), target, args, def: st.def & !mask, exact: st.called });
    }

    /// Aplica uma instrução ao estado. `emit` = passada final (gera fatos).
    fn step(&mut self, st: &mut St, ins: &Instruction, mut emit: Option<&mut Facts>) {
        let m = ins.mnemonic();
        let info = self.fac.info(ins);
        let mut writes: [Register; 8] = [Register::None; 8];
        let mut nw = 0;
        let mut reads: [Register; 8] = [Register::None; 8];
        let mut nr = 0;
        for u in info.used_registers() {
            if is_write(u.access()) && nw < 8 {
                writes[nw] = u.register();
                nw += 1;
            }
            if is_read(u.access()) && nr < 8 {
                reads[nr] = u.register();
                nr += 1;
            }
        }
        let mem_op = (0..ins.op_count()).find(|&i| ins.op_kind(i) == OpKind::Memory);
        let mem_access = mem_op.map(|i| info.op_access(i));
        let zero_idiom = matches!(m, Mnemonic::Xor | Mnemonic::Sub | Mnemonic::Pxor | Mnemonic::Xorps)
            && ins.op_count() == 2
            && ins.op0_kind() == OpKind::Register
            && ins.op1_kind() == OpKind::Register
            && ins.op0_register() == ins.op1_register();

        // argumentos de entrada lidos
        if !matches!(m, Mnemonic::Push | Mnemonic::Call) && !zero_idiom {
            for &r in &reads[..nr] {
                let f = r.full_register();
                if f.is_gpr64() {
                    if let Some(Val { base: Base::Arg(k), .. }) = st.r[f.number()] {
                        st_used(&mut emit, k);
                    }
                }
            }
        }

        let mem = match (mem_op, m) {
            (Some(_), Mnemonic::Lea | Mnemonic::Nop) => None,
            (Some(_), _) => mem_addr(st, ins),
            _ => None,
        };

        if let Some(f) = emit.as_deref_mut() {
            f.insns += 1;
            if let (Some((base, off, indexed)), Some(acc)) = (mem, mem_access) {
                if interesting(&base) && acc != OpAccess::NoMemAccess && acc != OpAccess::None {
                    let (w, kind) = mem_kind(ins.memory_size());
                    if w > 0 {
                        f.accs.push(Acc { site: ins.ip(), base, off, width: w, kind, write: is_write(acc), indexed });
                    }
                }
            }
            for i in 0..ins.op_count() {
                if matches!(ins.op_kind(i), OpKind::Immediate32 | OpKind::Immediate32to64) {
                    let imm = ins.immediate(i) as u32;
                    if imm >= 0x10000 {
                        let mnem = match m {
                            Mnemonic::Cmp => "cmp",
                            Mnemonic::Mov => "mov",
                            Mnemonic::Push => "push",
                            Mnemonic::Test | Mnemonic::And | Mnemonic::Or => "mask",
                            _ => "other",
                        };
                        f.consts.push(ConstF { site: ins.ip(), imm, mnem });
                    }
                }
            }
        }

        // bits de argumento definidos
        let mut def_add = 0u8;
        for &r in &writes[..nw] {
            let f = r.full_register();
            if f.is_gpr64() {
                if let Some(j) = ARG_REGS.iter().position(|&g| g == f.number()) {
                    def_add |= 1 << j;
                }
            }
        }

        match m {
            Mnemonic::Call => {
                if let Some(f) = emit.as_deref_mut() {
                    self.emit_call(st, ins, f);
                }
                for &g in &CALLER_SAVED {
                    st.r[g] = None;
                }
                st.r[0] = Some(Val::new(Base::Ret(ins.ip())));
                st.def = 0;
                st.called = true;
                return;
            }
            Mnemonic::Jmp => {
                let external = match ins.op0_kind() {
                    OpKind::NearBranch64 | OpKind::NearBranch32 => {
                        let t = ins.near_branch_target();
                        t < self.start || t >= self.end
                    }
                    _ => true,
                };
                if external {
                    if let Some(f) = emit.as_deref_mut() {
                        self.emit_call(st, ins, f);
                    }
                }
                return;
            }
            Mnemonic::Ret => {
                if let Some(f) = emit.as_deref_mut() {
                    f.rets.push(st.r[0]);
                }
                return;
            }
            _ => {}
        }

        let handled = self.semantics(st, ins, m, mem, zero_idiom, &mut emit);
        if !handled {
            for &r in &writes[..nw] {
                let f = r.full_register();
                if f.is_gpr64() {
                    st.r[f.number()] = None;
                }
            }
            if let (Some((base, off, _)), Some(acc)) = (mem, mem_access) {
                if is_write(acc) && base.base == Base::Frame && base.plen == 0 {
                    st.stk_write(off, ins.memory_size().size() as u8, None);
                }
            }
        }
        st.def |= def_add;
    }

    /// Semântica das instruções relevantes. Devolve `false` para usar o efeito genérico.
    fn semantics(
        &mut self,
        st: &mut St,
        ins: &Instruction,
        m: Mnemonic,
        mem: Option<(Val, i64, bool)>,
        zero_idiom: bool,
        emit: &mut Option<&mut Facts>,
    ) -> bool {
        let k0 = ins.op0_kind();
        let k1 = if ins.op_count() > 1 { ins.op1_kind() } else { OpKind::Register };
        if zero_idiom {
            let r = ins.op0_register();
            if r.is_gpr64() || r.is_gpr32() {
                st.set(r, Some(Val::abs(0)));
                return true;
            }
            return false;
        }
        match m {
            Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Movsx | Mnemonic::Movsxd => {
                if k0 == OpKind::Register {
                    let d = ins.op0_register();
                    let v = match k1 {
                        OpKind::Register => {
                            let s = ins.op1_register();
                            if m == Mnemonic::Mov && d.is_gpr64() && s.is_gpr64() { st.get(s) } else if m == Mnemonic::Mov && d.is_gpr32() { st.get(s) } else { None }
                        }
                        OpKind::Memory => {
                            let w = ins.memory_size().size() as u8;
                            let partial = !(d.is_gpr64() || d.is_gpr32());
                            match mem {
                                Some((b, o, ix)) if !partial => st.load(b, o, w, ix),
                                _ => None,
                            }
                        }
                        OpKind::Immediate64 | OpKind::Immediate32to64 => Some(Val::abs(ins.immediate(1) as i64)),
                        OpKind::Immediate32 => Some(Val::abs(ins.immediate(1) as u32 as i64)),
                        _ => None,
                    };
                    st.set(d, v);
                    return true;
                }
                if k0 == OpKind::Memory {
                    let w = ins.memory_size().size() as u8;
                    let src = match k1 {
                        OpKind::Register => {
                            let s = ins.op1_register();
                            if s.is_gpr64() || s.is_gpr32() { st.get(s) } else { None }
                        }
                        OpKind::Immediate32to64 | OpKind::Immediate64 => Some(Val::abs(ins.immediate(1) as i64)),
                        OpKind::Immediate32 => Some(Val::abs(ins.immediate(1) as u32 as i64)),
                        OpKind::Immediate16 => Some(Val::abs(ins.immediate(1) as u16 as i64)),
                        OpKind::Immediate8 => Some(Val::abs(ins.immediate(1) as u8 as i64)),
                        _ => None,
                    };
                    if let Some((b, o, ix)) = mem {
                        if b.base == Base::Frame && b.plen == 0 {
                            if !ix {
                                st.stk_write(o, w, src);
                            }
                        } else if let (Some(f), Some(sv), false) = (emit.as_deref_mut(), src, ix) {
                            if interesting(&b) {
                                f.stores.push(StoreF { site: ins.ip(), base: b, off: o, width: w, src: sv });
                            }
                        }
                    }
                    return true;
                }
                false
            }
            Mnemonic::Lea => {
                let d = ins.op0_register();
                let v = mem_addr(st, ins).and_then(|(b, o, ix)| (!ix).then_some(Val { add: o, ..b }));
                if d.is_gpr64() {
                    st.set(d, v);
                } else {
                    st.set(d, v.and_then(|v| v.as_const().map(|c| Val::abs(c as u32 as i64))));
                }
                true
            }
            Mnemonic::Add | Mnemonic::Sub if k0 == OpKind::Register && ins.op0_register().is_gpr64() => {
                let imm = match k1 {
                    OpKind::Immediate8to64 | OpKind::Immediate32to64 => Some(ins.immediate(1) as i64),
                    _ => None,
                };
                let d = ins.op0_register();
                let v = match (st.get(d), imm) {
                    (Some(v), Some(i)) if v.is_ptrlike() || v.as_const().is_some() => {
                        let i = if m == Mnemonic::Sub { i.wrapping_neg() } else { i };
                        Some(Val { add: v.add.wrapping_add(i), lw: 0, ..v })
                    }
                    _ => None,
                };
                st.set(d, v);
                true
            }
            Mnemonic::Push => {
                let v = match k0 {
                    OpKind::Register => st.get(ins.op0_register()),
                    OpKind::Immediate8to64 | OpKind::Immediate32to64 => Some(Val::abs(ins.immediate(0) as i64)),
                    _ => None,
                };
                match st.r[RSP] {
                    Some(sp) if sp.base == Base::Frame && sp.plen == 0 => {
                        let n = sp.add - 8;
                        st.stk_write(n, 8, v);
                        st.r[RSP] = Some(Val { add: n, ..sp });
                    }
                    _ => st.r[RSP] = None,
                }
                true
            }
            Mnemonic::Pop => {
                let d = ins.op0_register();
                match st.r[RSP] {
                    Some(sp) if sp.base == Base::Frame && sp.plen == 0 => {
                        let v = st.stk.get(&sp.add).copied();
                        st.r[RSP] = Some(Val { add: sp.add + 8, ..sp });
                        st.set(d, v);
                    }
                    _ => {
                        st.r[RSP] = None;
                        st.set(d, None);
                    }
                }
                true
            }
            Mnemonic::Leave => {
                match st.r[RBP] {
                    Some(bp) if bp.base == Base::Frame && bp.plen == 0 => {
                        let v = st.stk.get(&bp.add).copied();
                        st.r[RSP] = Some(Val { add: bp.add + 8, ..bp });
                        st.r[RBP] = v;
                    }
                    _ => {
                        st.r[RSP] = None;
                        st.r[RBP] = None;
                    }
                }
                true
            }
            _ => false,
        }
    }
}

fn st_used(emit: &mut Option<&mut Facts>, k: u8) {
    if let Some(f) = emit.as_deref_mut() {
        f.used_args |= 1 << k;
    }
}

fn virt(fv: Val) -> Target {
    if fv.plen >= 2 && fv.base != Base::Frame {
        let p = fv.plen as usize;
        let mut obj = fv;
        obj.plen = (p - 2) as u8;
        obj.add = fv.path[p - 2];
        obj.path[p - 2] = 0;
        obj.path[p - 1] = 0;
        obj.lw = 0;
        Target::Virtual { obj, disp: fv.path[p - 1] }
    } else {
        Target::Indirect
    }
}

/// Analisa uma função `[start, start+size)`.
pub fn analyze(code: &[u8], start: u64, jt: &BTreeMap<u64, Vec<u64>>, env: &CallEnv) -> Facts {
    let end = start + code.len() as u64;
    let mut cx = Ctx { env, fac: InstructionInfoFactory::new(), start, end };
    let mut insns: BTreeMap<u64, Instruction> = BTreeMap::new();
    let mut leaders: BTreeSet<u64> = BTreeSet::from([start]);
    let mut work = vec![start];
    let mut dec = Decoder::with_ip(64, code, start, DecoderOptions::NONE);
    let inr = |a: u64| a >= start && a < end;
    const MAX_INSNS: usize = 200_000;
    while let Some(a) = work.pop() {
        let mut ip = a;
        loop {
            if !inr(ip) || insns.contains_key(&ip) || insns.len() >= MAX_INSNS {
                break;
            }
            if dec.set_position((ip - start) as usize).is_err() {
                break;
            }
            dec.set_ip(ip);
            let ins = dec.decode();
            if ins.is_invalid() {
                break;
            }
            insns.insert(ip, ins);
            let nip = ins.next_ip();
            match ins.flow_control() {
                FlowControl::ConditionalBranch => {
                    let t = ins.near_branch_target();
                    if inr(t) {
                        leaders.insert(t);
                        work.push(t);
                    }
                    leaders.insert(nip);
                    ip = nip;
                }
                FlowControl::UnconditionalBranch => {
                    let t = ins.near_branch_target();
                    if inr(t) {
                        leaders.insert(t);
                        work.push(t);
                    }
                    break;
                }
                FlowControl::IndirectBranch => {
                    if let Some(ts) = jt.get(&ip) {
                        for &t in ts {
                            if inr(t) {
                                leaders.insert(t);
                                work.push(t);
                            }
                        }
                    }
                    break;
                }
                FlowControl::Return | FlowControl::Exception | FlowControl::Interrupt => break,
                _ => ip = nip,
            }
        }
    }
    // blocos
    struct Blk {
        insns: Vec<Instruction>,
        succ: Vec<usize>,
    }
    let mut blocks: Vec<Blk> = vec![];
    let mut bidx: BTreeMap<u64, usize> = BTreeMap::new();
    let mut succ_addrs: Vec<Vec<u64>> = vec![];
    for &l in &leaders {
        if !insns.contains_key(&l) {
            continue;
        }
        let mut v = vec![];
        let mut ip = l;
        let mut succ = vec![];
        while let Some(ins) = insns.get(&ip) {
            v.push(*ins);
            let nip = ins.next_ip();
            match ins.flow_control() {
                FlowControl::ConditionalBranch => {
                    succ.push(ins.near_branch_target());
                    succ.push(nip);
                    break;
                }
                FlowControl::UnconditionalBranch => {
                    succ.push(ins.near_branch_target());
                    break;
                }
                FlowControl::IndirectBranch => {
                    if let Some(ts) = jt.get(&ip) {
                        succ.extend(ts.iter().copied());
                    }
                    break;
                }
                FlowControl::Return | FlowControl::Exception | FlowControl::Interrupt => break,
                _ => {
                    if leaders.contains(&nip) {
                        succ.push(nip);
                        break;
                    }
                    ip = nip;
                }
            }
        }
        bidx.insert(l, blocks.len());
        blocks.push(Blk { insns: v, succ: vec![] });
        succ_addrs.push(succ);
    }
    for (i, sa) in succ_addrs.iter().enumerate() {
        let mut s: Vec<usize> = sa.iter().filter_map(|a| bidx.get(a).copied()).collect();
        s.sort_unstable();
        s.dedup();
        blocks[i].succ = s;
    }
    let mut facts = Facts::default();
    if blocks.is_empty() {
        return facts;
    }
    // ponto fixo
    let mut ins_st: Vec<Option<St>> = vec![None; blocks.len()];
    ins_st[0] = Some(St::entry());
    let mut wl: BTreeSet<usize> = BTreeSet::from([0]);
    let cap = 30 * blocks.len() + 100;
    let mut iters = 0;
    while let Some(b) = wl.pop_first() {
        iters += 1;
        if iters > cap {
            facts.truncated = true;
            break;
        }
        let mut st = ins_st[b].clone().unwrap();
        for ins in &blocks[b].insns {
            cx.step(&mut st, ins, None);
        }
        for &s in &blocks[b].succ {
            match &mut ins_st[s] {
                None => {
                    ins_st[s] = Some(st.clone());
                    wl.insert(s);
                }
                Some(old) => {
                    if old.meet(&st) {
                        wl.insert(s);
                    }
                }
            }
        }
    }
    for (b, blk) in blocks.iter().enumerate() {
        let Some(mut st) = ins_st[b].clone() else { continue };
        for ins in &blk.insns {
            cx.step(&mut st, ins, Some(&mut facts));
        }
    }
    facts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(code: &[u8]) -> Facts {
        let stubs = BTreeMap::new();
        let slots = BTreeMap::new();
        let env = CallEnv { stubs: &stubs, slots: &slots };
        analyze(code, 0x1000, &BTreeMap::new(), &env)
    }

    #[test]
    fn vcall_on_field() {
        // push rbp; mov rbp,rsp; push rbx; push rax; mov rbx,rdi; mov rdi,[rdi+0x60];
        // lea rsi,[rbx+0x6c]; mov rax,[rdi]; call [rax+0xf8]; mov [rbx+0x6c],rax; add rsp,8; pop rbx; pop rbp; ret
        let code = [
            0x55, 0x48, 0x89, 0xe5, 0x53, 0x50, 0x48, 0x89, 0xfb, 0x48, 0x8b, 0x7f, 0x60, 0x48, 0x8d, 0x73, 0x6c, 0x48, 0x8b,
            0x07, 0xff, 0x90, 0xf8, 0x00, 0x00, 0x00, 0x48, 0x89, 0x43, 0x6c, 0x48, 0x83, 0xc4, 0x08, 0x5b, 0x5d, 0xc3,
        ];
        let f = run(&code);
        assert_eq!(f.calls.len(), 1);
        let c = &f.calls[0];
        match &c.target {
            Target::Virtual { obj, disp } => {
                assert_eq!(*disp, 0xf8);
                assert_eq!(obj.base, Base::Arg(0));
                assert_eq!(obj.path(), &[0x60]);
                assert_eq!(obj.add, 0);
            }
            t => panic!("{t:?}"),
        }
        assert_eq!(c.arg(1).unwrap().as_arg_addr(), Some((0, 0x6c)));
        assert_eq!(c.n_args_lb(), 2);
        // store do retorno em [this+0x6c]
        assert!(f.stores.iter().any(|s| s.off == 0x6c && s.src.base == Base::Ret(c.site)));
        // acesso de leitura em [this+0x60]
        assert!(f.accs.iter().any(|a| a.off == 0x60 && a.base == Val::arg(0) && !a.write && a.width == 8));
        assert_eq!(f.rets.len(), 1);
    }

    #[test]
    fn spill_and_reload() {
        // mov [rsp-8], rdi ; mov rax, [rsp-8] ; mov dword [rax+0x10], 5 ; ret
        let code = [0x48, 0x89, 0x7c, 0x24, 0xf8, 0x48, 0x8b, 0x44, 0x24, 0xf8, 0xc7, 0x40, 0x10, 0x05, 0x00, 0x00, 0x00, 0xc3];
        let f = run(&code);
        assert!(f.accs.iter().any(|a| a.off == 0x10 && a.base == Val::arg(0) && a.write && a.width == 4));
    }
}
