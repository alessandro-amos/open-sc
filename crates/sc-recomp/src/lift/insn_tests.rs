//! `sc-recomp emit-insn-tests` — Etapa 3/4 da Fase 2: teste diferencial por instrução (D2).
//!
//! Para cada uma das formas do conjunto de 99% (`out/phase0/isa_forms.tsv`), sintetiza com o
//! encoder do `iced-x86` um conjunto de **variantes** (registradores, imediatos, base/índice/
//! escala/deslocamento, RIP-relativo, contagens de shift) da forma exata — conferida decodificando
//! de volta — e, se o `SimCitysub` estiver disponível, uma variante com os operandos de uma
//! instância real do binário. Cada variante:
//!
//! - mora num *slot* de 64 B do layout fixo abaixo (o mesmo endereço no runner x86_64 e no
//!   verificador arm64, hint de `mmap` ≥ `0x8000000000` como em D9): `guest = 0x100000000 + off`
//!   e `host = REGION_BASE + off`, de modo que `sc_img(ctx, off)` com
//!   `ctx->image_base_host = REGION_BASE` cai exatamente onde o x86_64 real executa;
//! - operandos de memória apontam para a janela *scratch* (`WIN_OFF`, 1 KB): o runner/verificador
//!   resolve base/índice por vetor (offsets desalinhados 0..15, cruzando a fronteira de 16 B);
//!   RIP-relativo é fixo na codificação e aponta para dentro da janela;
//! - é levantada isoladamente com `emit_all_defined_flags` (`lift_isolated`).
//!
//! Saídas: `insn_cases.bin` (descritor binário portátil, little-endian, lido por
//! `runtime/tools/sc_insn_harness.h`) e `lifted_insns.cpp` (wrappers + tabela `g_sc_insn_fns`).

use super::coverage::{self, form_of};
use super::emit::{self, LiftedFn};
use super::liveness;
use super::operands::format_insn;
use super::program::Program;
use anyhow::{Context, Result, bail, ensure};
use iced_x86::{
    Code, Decoder, DecoderOptions, Encoder, FlowControl, Instruction, MemoryOperand, Mnemonic, OpCodeOperandKind as K, OpKind,
    Register,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

// ---- layout fixo (espelhado no header do insn_cases.bin) ---------------------------------------

pub const GUEST_BASE: u64 = 0x1_0000_0000;
/// Base da região no runner e no verificador (D9: hint ≥ 0x8000000000, honrado em arm64,
/// x86_64/Rosetta 2 e Linux x86_64).
pub const REGION_BASE: u64 = 0x9C_0000_0000;
pub const CTX_OFF: u32 = 0x0000;
pub const STUB_OFF: u32 = 0x4000;
pub const WIN_PAGE_OFF: u32 = 0x8000;
pub const WIN_OFF: u32 = 0x9000;
pub const WIN_SIZE: u32 = 1024;
/// Zona dos operandos de memória explícitos (offset na janela).
pub const DATA_LO: u32 = 128;
pub const DATA_HI: u32 = 384;
/// Zona do `rsp` das instruções que usam a pilha (push/pop/call/ret).
pub const STACK_LO: u32 = 640;
pub const STACK_HI: u32 = 768;
pub const SLOT_OFF: u32 = 0x10000;
pub const SLOT_SIZE: u32 = 64;
/// Pousos dentro do slot: L1 = logo após a instrução (fallthrough), L2/L3 = alvos de desvio.
pub const LAND2: u32 = 32;
pub const LAND3: u32 = 48;
pub const SEED: u64 = 0x5C1D_2013_D2D2_0002;
pub const DEFAULT_VECTORS: u32 = 10_000;

pub const MAGIC: &[u8; 8] = b"SCINSNC1";
pub const VERSION: u32 = 1;

// ---- classificação ------------------------------------------------------------------------------

pub mod class {
    pub const DATA: u8 = 0;
    pub const JCC: u8 = 1;
    pub const JMP_REL: u8 = 2;
    pub const JMP_IND: u8 = 3;
    pub const CALL_REL: u8 = 4;
    pub const CALL_IND: u8 = 5;
    pub const RET: u8 = 6;
    pub const UD2: u8 = 7;
    pub const NAMES: [&str; 8] = ["dados", "jcc", "jmp", "jmp-indireto", "call", "call-indireto", "ret", "ud2"];
}
pub mod fpop {
    pub const NONE: u8 = 0;
    pub const ADD: u8 = 1;
    pub const SUB: u8 = 2;
    pub const MUL: u8 = 3;
    pub const DIV: u8 = 4;
    pub const CMP: u8 = 5;
    pub const CVT_SS2SD: u8 = 6;
    pub const CVT_SD2SS: u8 = 7;
    pub const CVT_SI2SS: u8 = 8;
    pub const MOVE: u8 = 9;
}
pub mod lane {
    pub const INT: u8 = 0;
    pub const F32: u8 = 1;
    pub const F64: u8 = 2;
}
pub mod memk {
    pub const NONE: u8 = 0;
    pub const ACCESS: u8 = 1;
    pub const NOACCESS: u8 = 2;
}
pub mod opk {
    pub const NONE: u8 = 0;
    pub const GPR: u8 = 1;
    pub const XMM: u8 = 2;
    pub const MEM: u8 = 3;
    pub const IMM: u8 = 4;
}
pub mod shiftk {
    pub const NONE: u8 = 0;
    pub const IMM: u8 = 1;
    pub const CL: u8 = 2;
}
pub const REG_NONE: u8 = 0xFF;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpLoc {
    pub kind: u8,
    pub reg: u8,
    pub size: u8,
    pub high8: u8,
}

#[derive(Debug, Clone, Default)]
pub struct Variant {
    pub form: u32,
    pub index: u32,
    pub slot_off: u32,
    pub bytes: Vec<u8>,
    pub ins: Instruction,
    pub class: u8,
    pub xmm_form: bool,
    pub fp_op: u8,
    pub lane: u8,
    pub packed: bool,
    pub uses_stack: bool,
    pub real: bool,
    pub mem_kind: u8,
    pub mem_rip: bool,
    pub mem_base: u8,
    pub mem_index: u8,
    pub mem_scale: u8,
    pub mem_size: u8,
    pub mem_align: u8,
    pub mem_disp: i64,
    pub mem_rip_off: u32,
    pub shift_kind: u8,
    pub shift_count: u8,
    pub opsize: u8,
    pub undefined: u8,
    pub modified: u8,
    pub rotate: bool,
    pub ops: [OpLoc; 3],
    pub nops: u8,
    pub imm: u64,
    pub next_off: u32,
    pub taken_off: u32,
    pub disasm: String,
    pub symbol: String,
}

#[derive(Debug, Clone)]
pub struct FormCase {
    pub name: String,
    pub total: u64,
    pub class: u8,
    pub xmm_form: bool,
    pub first: u32,
    pub variants: Vec<Variant>,
    pub real_instance: Option<(u64, String)>,
}

// ---- PRNG determinístico (splitmix64) ------------------------------------------------------------

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed)
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
}

pub fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

// ---- registradores -------------------------------------------------------------------------------

const R64: [Register; 16] = [
    Register::RAX,
    Register::RCX,
    Register::RDX,
    Register::RBX,
    Register::RSP,
    Register::RBP,
    Register::RSI,
    Register::RDI,
    Register::R8,
    Register::R9,
    Register::R10,
    Register::R11,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];
const R32: [Register; 16] = [
    Register::EAX,
    Register::ECX,
    Register::EDX,
    Register::EBX,
    Register::ESP,
    Register::EBP,
    Register::ESI,
    Register::EDI,
    Register::R8D,
    Register::R9D,
    Register::R10D,
    Register::R11D,
    Register::R12D,
    Register::R13D,
    Register::R14D,
    Register::R15D,
];
const R16: [Register; 16] = [
    Register::AX,
    Register::CX,
    Register::DX,
    Register::BX,
    Register::SP,
    Register::BP,
    Register::SI,
    Register::DI,
    Register::R8W,
    Register::R9W,
    Register::R10W,
    Register::R11W,
    Register::R12W,
    Register::R13W,
    Register::R14W,
    Register::R15W,
];
const R8: [Register; 16] = [
    Register::AL,
    Register::CL,
    Register::DL,
    Register::BL,
    Register::SPL,
    Register::BPL,
    Register::SIL,
    Register::DIL,
    Register::R8L,
    Register::R9L,
    Register::R10L,
    Register::R11L,
    Register::R12L,
    Register::R13L,
    Register::R14L,
    Register::R15L,
];
const R8H: [Register; 4] = [Register::AH, Register::CH, Register::DH, Register::BH];

fn gpr_index(r: Register) -> Option<(u8, bool)> {
    if let Some(i) = R8H.iter().position(|&x| x == r) {
        return Some((i as u8, true));
    }
    let full = r.full_register();
    R64.iter().position(|&x| x == full).map(|i| (i as u8, false))
}

fn rand_gpr(rng: &mut Rng, size: usize, allow_high8: bool) -> Register {
    if size == 1 && allow_high8 && rng.chance(20) {
        return R8H[rng.below(4) as usize];
    }
    let i = rng.below(16) as usize;
    match size {
        1 => R8[i],
        2 => R16[i],
        4 => R32[i],
        _ => R64[i],
    }
}

// ---- construção de instruções --------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Opnd {
    R(Register),
    M(MemoryOperand),
    I(i64),
    U64(u64),
    Br(u64),
}

fn build(code: Code, ops: &[Opnd]) -> Result<Instruction> {
    use Opnd::*;
    let r = match *ops {
        [] => Ok(Instruction::with(code)),
        [Br(t)] => Instruction::with_branch(code, t),
        [R(a)] => Instruction::with1(code, a),
        [M(a)] => Instruction::with1(code, a),
        [I(a)] => Instruction::with1(code, a as i32),
        [R(a), R(b)] => Instruction::with2(code, a, b),
        [R(a), M(b)] => Instruction::with2(code, a, b),
        [M(a), R(b)] => Instruction::with2(code, a, b),
        [R(a), I(b)] => Instruction::with2(code, a, b as i32),
        [R(a), U64(b)] => Instruction::with2(code, a, b),
        [M(a), I(b)] => Instruction::with2(code, a, b as i32),
        [R(a), R(b), I(c)] => Instruction::with3(code, a, b, c as i32),
        [R(a), R(b), R(c)] => Instruction::with3(code, a, b, c),
        [M(a), R(b), R(c)] => Instruction::with3(code, a, b, c),
        [R(a), M(b), I(c)] => Instruction::with3(code, a, b, c as i32),
        _ => bail!("combinação de operandos não suportada pelo gerador: {ops:?}"),
    };
    r.map_err(|e| anyhow::anyhow!("{code:?}: {e}"))
}

fn encode_at(ins: &Instruction, ip: u64) -> Result<(Vec<u8>, Instruction)> {
    let mut enc = Encoder::new(64);
    enc.encode(ins, ip).map_err(|e| anyhow::anyhow!("encode {:?}: {e}", ins.code()))?;
    let bytes = enc.take_buffer();
    ensure!(!bytes.is_empty() && bytes.len() <= 15, "tamanho {}", bytes.len());
    let mut d = Decoder::with_ip(64, &bytes, ip, DecoderOptions::NONE);
    let back = d.decode();
    ensure!(!back.is_invalid() && back.len() == bytes.len(), "decodificação de volta falhou para {:?}", ins.code());
    Ok((bytes, back))
}

fn mem_operand(base: Register, index: Register, scale: u32, disp: i64) -> MemoryOperand {
    let size = if disp == 0 { 0 } else { 1 };
    MemoryOperand::new(base, index, scale, disp, size, false, Register::None)
}
fn rip_operand(target: u64) -> MemoryOperand {
    MemoryOperand::new(Register::RIP, Register::None, 1, target as i64, 8, false, Register::None)
}

/// Contagens de shift da bateria de borda (imediato e CL).
pub const SHIFT_EDGES: [u8; 11] = [0, 1, 7, 8, 15, 16, 31, 32, 63, 64, 255];

fn is_shift(m: Mnemonic) -> bool {
    matches!(m, Mnemonic::Shl | Mnemonic::Sal | Mnemonic::Shr | Mnemonic::Sar | Mnemonic::Rol | Mnemonic::Ror)
}

/// Escolhas de operandos de memória por variante.
#[derive(Debug, Clone, Copy)]
enum MemPlan {
    /// RIP-relativo para `WIN_OFF + off` (offset na janela).
    Rip(u32),
    Base { base: usize, index: Option<(usize, u32)>, disp: i64 },
}

fn needs_align16(m: Mnemonic, size: usize) -> bool {
    size == 16 && !matches!(m, Mnemonic::Movups | Mnemonic::Movupd | Mnemonic::Movdqu | Mnemonic::Lddqu)
}

fn plan_mem(rng: &mut Rng, k: usize, uses_stack: bool, align: u32, size: u32) -> MemPlan {
    // Variantes 1..=6 (0 é a instância real, quando existe): RIP-relativo com offsets que
    // percorrem 0..15 dentro da linha de 16 B, incluindo as que cruzam a fronteira.
    if (1..=6).contains(&k) {
        let span = DATA_HI - DATA_LO - 16 - size;
        let line = DATA_LO + 16 * (rng.below((span / 16) as u64) as u32);
        let subs = [(16 - size.min(16) / 2) % 16, 15, 1, 7, 9, 0];
        let sub = if align > 1 { 0 } else { subs[k - 1] };
        return MemPlan::Rip(line + sub);
    }
    let base = rng.below(16) as usize;
    let index = if rng.chance(50) {
        let mut i = rng.below(16) as usize;
        while i == 4 || i == base {
            i = rng.below(16) as usize;
        }
        Some((i, [1u32, 2, 4, 8][rng.below(4) as usize]))
    } else {
        None
    };
    let disp = if uses_stack && base == 4 {
        rng.below(97) as i64 - 48
    } else {
        match rng.below(10) {
            0..=2 => 0,
            3..=6 => (rng.next() as i8) as i64,
            _ => (rng.next() as i32) as i64,
        }
    };
    MemPlan::Base { base, index, disp }
}

/// Uma tentativa de variante para `code` (sem a instância real).
fn synth_ops(code: Code, has_mem: bool, k: usize, ordinal: usize, rng: &mut Rng, slot_off: u32) -> Result<Vec<Opnd>> {
    let info = code.op_code();
    let m = code.mnemonic();
    let ip = GUEST_BASE + slot_off as u64;
    let uses_stack = matches!(m, Mnemonic::Push | Mnemonic::Pop | Mnemonic::Call | Mnemonic::Ret);
    let mut ops = Vec::new();
    let mut prev_reg: Option<Register> = None;
    for i in 0..info.op_count() {
        let kind = info.op_kind(i);
        let reg_size = |kk: K| match kk {
            K::r8_or_mem | K::r8_reg | K::r8_opcode => 1,
            K::r16_or_mem | K::r16_reg | K::r16_opcode => 2,
            K::r32_or_mem | K::r32_reg | K::r32_opcode => 4,
            _ => 8,
        };
        let o = match kind {
            K::r8_or_mem | K::r16_or_mem | K::r32_or_mem | K::r64_or_mem | K::xmm_or_mem | K::mem if has_mem => {
                let msize = code_mem_size(code);
                let align = if needs_align16(m, msize) { 16 } else { 1 };
                match plan_mem(rng, k, uses_stack, align, msize as u32) {
                    MemPlan::Rip(off) => Opnd::M(rip_operand(GUEST_BASE + WIN_OFF as u64 + off as u64)),
                    MemPlan::Base { base, index, disp } => {
                        let (ix, sc) = index.map(|(i, s)| (R64[i], s)).unwrap_or((Register::None, 1));
                        Opnd::M(mem_operand(R64[base], ix, sc, disp))
                    }
                }
            }
            K::xmm_or_mem | K::xmm_reg | K::xmm_rm => {
                let r = Register::XMM0 as u32 + rng.below(16) as u32;
                // 15%: mesmo registrador do operando anterior (xorps x,x / mulss x,x)
                let reg = match prev_reg {
                    Some(p) if p.is_xmm() && rng.chance(15) => p,
                    _ => xmm_reg(r),
                };
                prev_reg = Some(reg);
                Opnd::R(reg)
            }
            K::r8_or_mem | K::r16_or_mem | K::r32_or_mem | K::r64_or_mem | K::r8_reg | K::r16_reg | K::r32_reg | K::r64_reg
            | K::r8_opcode | K::r16_opcode | K::r32_opcode | K::r64_opcode => {
                let size = reg_size(kind);
                let mut reg = match prev_reg {
                    Some(p) if p.is_gpr() && p.size() == size && rng.chance(15) => p,
                    _ => rand_gpr(rng, size, true),
                };
                // jmp/call por registrador: nunca rsp (o alvo é um pouso no slot; call rsp
                // empilharia sobre o código).
                if matches!(m, Mnemonic::Jmp | Mnemonic::Call) {
                    while reg.full_register() == Register::RSP {
                        reg = rand_gpr(rng, size, false);
                    }
                }
                prev_reg = Some(reg);
                Opnd::R(reg)
            }
            K::al => Opnd::R(Register::AL),
            K::cl => Opnd::R(Register::CL),
            K::eax => Opnd::R(Register::EAX),
            K::rax => Opnd::R(Register::RAX),
            K::imm8_const_1 => Opnd::I(1),
            K::imm8 if is_shift(m) => {
                let c = if ordinal < SHIFT_EDGES.len() { SHIFT_EDGES[ordinal] } else { rng.next() as u8 };
                Opnd::I(c as i64)
            }
            K::imm8 => Opnd::I(pick_imm(rng, &[0, 1, 0x7F, 0x80, 0xFF, 0x1B, 0xE4, 0x55], rng_u8) as u8 as i64),
            K::imm8sex16 | K::imm8sex32 | K::imm8sex64 => Opnd::I(pick_imm(rng, &[0, 1, -1, 127, -128], |r| rng_u8(r) as i8 as i64)),
            K::imm16 => Opnd::I(pick_imm(rng, &[0, 1, 0x7FFF, 0x8000, 0xFFFF], rng_u16) as u16 as i64),
            K::imm32 | K::imm32sex64 => {
                Opnd::I(pick_imm(rng, &[0, 1, -1, 0x7FFF_FFFF, -0x8000_0000, 0x8000, 0xFF], rng_i32) as i32 as i64)
            }
            K::imm64 => {
                let edges: [u64; 6] = [0, 1, u64::MAX, 0x8000_0000_0000_0000, 0x7FFF_FFFF_FFFF_FFFF, 0x1_0000_0000];
                let v = if rng.chance(30) { edges[rng.below(6) as usize] } else { rng.next() };
                Opnd::U64(v)
            }
            K::br64_1 | K::br64_4 => {
                let land = if ordinal.is_multiple_of(2) { LAND2 } else { LAND3 };
                Opnd::Br(ip + land as u64)
            }
            other => bail!("tipo de operando {other:?} não suportado pelo gerador ({code:?})"),
        };
        ops.push(o);
    }
    Ok(ops)
}

fn xmm_reg(n: u32) -> Register {
    const X: [Register; 16] = [
        Register::XMM0,
        Register::XMM1,
        Register::XMM2,
        Register::XMM3,
        Register::XMM4,
        Register::XMM5,
        Register::XMM6,
        Register::XMM7,
        Register::XMM8,
        Register::XMM9,
        Register::XMM10,
        Register::XMM11,
        Register::XMM12,
        Register::XMM13,
        Register::XMM14,
        Register::XMM15,
    ];
    X[(n - Register::XMM0 as u32) as usize]
}

fn rng_u8(rng: &mut Rng) -> i64 {
    (rng.next() & 0xFF) as i64
}
fn rng_u16(rng: &mut Rng) -> i64 {
    (rng.next() & 0xFFFF) as i64
}
fn rng_i32(rng: &mut Rng) -> i64 {
    (rng.next() as u32 as i32) as i64
}
fn pick_imm(rng: &mut Rng, edges: &[i64], f: fn(&mut Rng) -> i64) -> i64 {
    if rng.chance(30) { edges[rng.below(edges.len() as u64) as usize] } else { f(rng) }
}

/// Tamanho do acesso à memória de uma forma (decodificando uma instância sintética mínima).
fn code_mem_size(code: Code) -> usize {
    // MemorySize vem do Code; uma instrução com operando de memória qualquer basta.
    let mut ins = Instruction::default();
    ins.set_code(code);
    ins.memory_size().size()
}

/// Operandos de uma instância real do binário, com RIP-relativo redirecionado para a janela.
fn real_ops(ins: &Instruction, rip_off: u32) -> Option<Vec<Opnd>> {
    let mut v = Vec::new();
    for i in 0..ins.op_count() {
        v.push(match ins.op_kind(i) {
            OpKind::Register => Opnd::R(ins.op_register(i)),
            OpKind::Memory => {
                if ins.memory_segment() != Register::DS && ins.memory_segment() != Register::None && ins.memory_segment() != Register::SS {
                    return None;
                }
                if ins.is_ip_rel_memory_operand() {
                    Opnd::M(rip_operand(GUEST_BASE + WIN_OFF as u64 + rip_off as u64))
                } else {
                    let base = ins.memory_base();
                    let index = ins.memory_index();
                    if base == Register::None || base.size() != 8 || (index != Register::None && index.size() != 8) {
                        return None;
                    }
                    Opnd::M(mem_operand(base, index, ins.memory_index_scale(), ins.memory_displacement64() as i64))
                }
            }
            OpKind::Immediate64 => Opnd::U64(ins.immediate(i)),
            OpKind::Immediate8
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate8to16
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate32to64 => Opnd::I(ins.immediate(i) as i64),
            _ => return None,
        });
    }
    Some(v)
}

/// Descreve uma variante a partir da instrução decodificada (fonte da verdade: os bytes).
fn describe(form_idx: u32, index: u32, slot_off: u32, bytes: Vec<u8>, ins: Instruction, real: bool) -> Result<Variant> {
    let m = ins.mnemonic();
    let class = match ins.flow_control() {
        FlowControl::Next => class::DATA,
        FlowControl::ConditionalBranch => class::JCC,
        FlowControl::UnconditionalBranch => class::JMP_REL,
        FlowControl::IndirectBranch => class::JMP_IND,
        FlowControl::Call => class::CALL_REL,
        FlowControl::IndirectCall => class::CALL_IND,
        FlowControl::Return => class::RET,
        FlowControl::Exception if m == Mnemonic::Ud2 => class::UD2,
        f => bail!("controle {f:?} não suportado ({})", format_insn(&ins)),
    };
    let mut v = Variant {
        form: form_idx,
        index,
        slot_off,
        bytes,
        class,
        real,
        mem_base: REG_NONE,
        mem_index: REG_NONE,
        mem_scale: 1,
        mem_align: 1,
        next_off: (ins.next_ip() - GUEST_BASE) as u32,
        disasm: format_insn(&ins),
        symbol: format!("sc_insn_f{form_idx:03}_v{index:02}"),
        ..Default::default()
    };
    v.uses_stack = matches!(m, Mnemonic::Push | Mnemonic::Pop) || matches!(class, class::CALL_REL | class::CALL_IND | class::RET);
    if matches!(class, class::JCC | class::JMP_REL | class::CALL_REL) {
        v.taken_off = (ins.near_branch_target() - GUEST_BASE) as u32;
    }
    v.nops = ins.op_count() as u8;
    for i in 0..ins.op_count().min(3) {
        v.ops[i as usize] = match ins.op_kind(i) {
            OpKind::Register => {
                let r = ins.op_register(i);
                if r.is_xmm() {
                    OpLoc { kind: opk::XMM, reg: (r as u32 - Register::XMM0 as u32) as u8, size: 16, high8: 0 }
                } else if let Some((idx, hi)) = gpr_index(r) {
                    OpLoc { kind: opk::GPR, reg: idx, size: r.size() as u8, high8: hi as u8 }
                } else {
                    bail!("registrador {r:?} fora de GPR/XMM ({})", v.disasm)
                }
            }
            OpKind::Memory => OpLoc { kind: opk::MEM, reg: REG_NONE, size: ins.memory_size().size() as u8, high8: 0 },
            OpKind::NearBranch64 => OpLoc::default(),
            _ => {
                v.imm = ins.immediate(i);
                OpLoc { kind: opk::IMM, reg: REG_NONE, size: 0, high8: 0 }
            }
        };
    }
    if (0..ins.op_count()).any(|i| ins.op_kind(i) == OpKind::Memory) {
        v.mem_kind = if matches!(m, Mnemonic::Lea | Mnemonic::Nop) { memk::NOACCESS } else { memk::ACCESS };
        v.mem_size = ins.memory_size().size() as u8;
        v.mem_align = if needs_align16(m, v.mem_size as usize) { 16 } else { 1 };
        if ins.is_ip_rel_memory_operand() {
            v.mem_rip = true;
            let t = ins.ip_rel_memory_address();
            if v.mem_kind == memk::ACCESS {
                let woff = t.wrapping_sub(GUEST_BASE + WIN_OFF as u64);
                ensure!(woff + v.mem_size as u64 <= WIN_SIZE as u64, "RIP-relativo fora da janela ({})", v.disasm);
                v.mem_rip_off = woff as u32;
            }
        } else {
            v.mem_base = match ins.memory_base() {
                Register::None => REG_NONE,
                b => gpr_index(b).context("base")?.0,
            };
            v.mem_index = match ins.memory_index() {
                Register::None => REG_NONE,
                x => gpr_index(x).context("índice")?.0,
            };
            v.mem_scale = ins.memory_index_scale() as u8;
            v.mem_disp = ins.memory_displacement64() as i64;
            if v.mem_kind == memk::ACCESS {
                ensure!(v.mem_base != REG_NONE, "acesso à memória sem base ({})", v.disasm);
                ensure!(v.mem_base != v.mem_index, "base == índice ({})", v.disasm);
                if v.uses_stack && v.mem_base == 4 {
                    ensure!((-64..=64).contains(&v.mem_disp), "base rsp com deslocamento grande em instrução de pilha");
                }
            }
        }
        if v.mem_kind == memk::ACCESS && v.mem_rip && v.mem_align == 16 {
            ensure!(v.mem_rip_off.is_multiple_of(16), "RIP-relativo desalinhado em acesso que exige 16 B ({})", v.disasm);
        }
    }
    v.xmm_form = (0..ins.op_count()).any(|i| ins.op_kind(i) == OpKind::Register && ins.op_register(i).is_xmm());
    v.opsize = match ins.op_kind(0) {
        OpKind::Register => ins.op0_register().size() as u8,
        OpKind::Memory => ins.memory_size().size() as u8,
        _ => 0,
    };
    v.undefined = liveness::from_iced(ins.rflags_undefined());
    v.modified = liveness::from_iced(ins.rflags_modified());
    if is_shift(m) {
        v.rotate = matches!(m, Mnemonic::Rol | Mnemonic::Ror);
        if ins.op_kind(1) == OpKind::Register {
            ensure!(ins.op1_register() == Register::CL, "contagem fora de CL");
            v.shift_kind = shiftk::CL;
        } else {
            v.shift_kind = shiftk::IMM;
            v.shift_count = ins.immediate(1) as u8;
        }
    }
    let (fp, ln, packed) = match m {
        Mnemonic::Addss => (fpop::ADD, lane::F32, false),
        Mnemonic::Subss => (fpop::SUB, lane::F32, false),
        Mnemonic::Mulss => (fpop::MUL, lane::F32, false),
        Mnemonic::Divss => (fpop::DIV, lane::F32, false),
        Mnemonic::Addps => (fpop::ADD, lane::F32, true),
        Mnemonic::Subps => (fpop::SUB, lane::F32, true),
        Mnemonic::Mulps => (fpop::MUL, lane::F32, true),
        Mnemonic::Divps => (fpop::DIV, lane::F32, true),
        Mnemonic::Addsd => (fpop::ADD, lane::F64, false),
        Mnemonic::Subsd => (fpop::SUB, lane::F64, false),
        Mnemonic::Mulsd => (fpop::MUL, lane::F64, false),
        Mnemonic::Divsd => (fpop::DIV, lane::F64, false),
        Mnemonic::Ucomiss | Mnemonic::Comiss => (fpop::CMP, lane::F32, false),
        Mnemonic::Ucomisd | Mnemonic::Comisd => (fpop::CMP, lane::F64, false),
        Mnemonic::Cvtss2sd => (fpop::CVT_SS2SD, lane::F32, false),
        Mnemonic::Cvtsd2ss => (fpop::CVT_SD2SS, lane::F64, false),
        Mnemonic::Cvtsi2ss | Mnemonic::Cvtsi2sd => (fpop::CVT_SI2SS, lane::INT, false),
        Mnemonic::Movsd | Mnemonic::Movlps | Mnemonic::Movlpd | Mnemonic::Movhpd => (fpop::MOVE, lane::F64, false),
        _ if v.xmm_form => (fpop::MOVE, lane::F32, false),
        _ => (fpop::NONE, lane::INT, false),
    };
    v.fp_op = fp;
    v.lane = ln;
    v.packed = packed;
    v.ins = ins;
    Ok(v)
}

fn m_of(code: Code) -> Mnemonic {
    code.mnemonic()
}

/// Quantas variantes sintetizar por forma.
fn variant_target(code: Code, has_mem: bool) -> usize {
    let info = code.op_code();
    let m = code.mnemonic();
    if info.op_count() == 0 {
        return 1;
    }
    if (0..info.op_count()).any(|i| matches!(info.op_kind(i), K::br64_1 | K::br64_4)) {
        return 2;
    }
    if matches!(m, Mnemonic::Jmp | Mnemonic::Call) && !has_mem {
        return 8;
    }
    24
}

pub fn parse_form(form: &str) -> Result<(Code, bool)> {
    let (name, mem) = match form.strip_suffix("/m") {
        Some(n) => (n, true),
        None => (form, false),
    };
    let code = Code::values().find(|c| format!("{c:?}") == name).with_context(|| format!("forma {form:?}: Code desconhecido"))?;
    Ok((code, mem))
}

/// Sintetiza as variantes de uma forma; `real` = instância real do binário (opcional).
fn synth_form(
    form: &str,
    form_idx: u32,
    first_global: u32,
    real: Option<&Instruction>,
) -> Result<Vec<Variant>> {
    let (code, has_mem) = parse_form(form)?;
    let target = variant_target(code, has_mem);
    let mut rng = Rng::new(SEED ^ fnv1a(form.as_bytes()));
    let mut out: Vec<Variant> = Vec::new();
    let mut seen: BTreeSet<Vec<u8>> = BTreeSet::new();
    let slot_of = |n: usize| SLOT_OFF + (first_global + n as u32) * SLOT_SIZE;
    // Variante 0: operandos da instância real (dados e indiretos; desvios relativos não precisam).
    if let Some(ri) = real
        && target > 2
    {
        let slot = slot_of(0);
        let msize = ri.memory_size().size() as u32;
        let rip_off = DATA_LO + 16 + if needs_align16(ri.mnemonic(), msize as usize) { 0 } else { 3 };
        if let Some(ops) = real_ops(ri, rip_off)
            && let Ok(ins) = build(code, &ops)
            && let Ok((bytes, back)) = encode_at(&ins, GUEST_BASE + slot as u64)
            && form_of(&back) == form
            && let Ok(v) = describe(form_idx, 0, slot, bytes.clone(), back, true)
        {
            seen.insert(bytes);
            out.push(v);
        }
    }
    let mut attempts = 0usize;
    let mut stale = 0usize;
    while out.len() < target {
        attempts += 1;
        stale += 1;
        // Formas com poucas codificações distintas (ex.: push r64 = 16): para quando não surge
        // nenhuma nova em 600 tentativas.
        if stale > 600 && !out.is_empty() {
            break;
        }
        ensure!(attempts < 6000, "{form}: não consegui sintetizar {target} variantes ({} obtidas)", out.len());
        let n = out.len();
        let slot = slot_of(n);
        // k: posição lógica da variante (0 reservado à instância real; RIP em 1..=6; shifts nas
        // primeiras posições cobrem a bateria de contagens).
        let reals = out.iter().filter(|v| v.real).count();
        let k = if real.is_some() && target > 2 { n } else if has_mem { n + 1 } else { n };
        let ops = match synth_ops(code, has_mem, k, n - reals, &mut rng, slot) {
            Ok(o) => o,
            Err(e) if attempts > 5000 => return Err(e),
            Err(_) => continue,
        };
        let Ok(ins) = build(code, &ops) else { continue };
        let Ok((bytes, back)) = encode_at(&ins, GUEST_BASE + slot as u64) else { continue };
        if form_of(&back) != form || back.code() != code {
            continue;
        }
        // cmpss/cmpsd/cmpps/cmppd legado: só os predicados 0..7 existem (imm8[7:3] reservados;
        // o lifter recusa). Rejeitar depois do sorteio não muda as variantes já existentes.
        if matches!(m_of(code), Mnemonic::Cmpss | Mnemonic::Cmpsd | Mnemonic::Cmpps | Mnemonic::Cmppd) && back.immediate(back.op_count() - 1) > 7 {
            continue;
        }
        if target > 2 && !seen.insert(bytes.clone()) {
            continue;
        }
        match describe(form_idx, n as u32, slot, bytes, back, false) {
            Ok(v) => {
                out.push(v);
                stale = 0;
            }
            Err(_) => continue,
        }
    }
    Ok(out)
}

/// Formas fora dos vetores do runner (com o motivo): o harness (`sc_insn_harness.h`) só carrega
/// GPRs/XMMs/MXCSR/RFLAGS/memória, e `rcp*`/`rsqrt*` têm referência própria (D2: tabela medida sob
/// Rosetta 2, conferida por `sc_rcp_rsqrt_measure --verify-runtime`). MMX e x87 são validados em
/// `crates/sc-recomp/tests/lift.rs` e `test_runtime_primitives` até o runner ganhar `mm0..7` e a
/// pilha x87; string ops (`movs*`) têm dois operandos de memória implícitos e o harness modela uma
/// janela por variante; `int3` é armadilha. Nenhuma está no conjunto de 99% (188 formas), que não
/// muda.
pub fn harness_exclusion(form: &str) -> Option<&'static str> {
    let (code, _) = parse_form(form).ok()?;
    let m = code.mnemonic();
    if matches!(m, Mnemonic::Rcpss | Mnemonic::Rcpps | Mnemonic::Rsqrtss | Mnemonic::Rsqrtps) {
        return Some("D2: aproximada; referência = tabela da Rosetta 2 (sc_rcp_rsqrt_measure)");
    }
    let op = code.op_code();
    if m == Mnemonic::Emms || (0..op.op_count()).any(|i| matches!(op.op_kind(i), K::mm_reg | K::mm_rm | K::mm_or_mem)) {
        return Some("MMX: harness sem mm0..7 (validado em tests/lift.rs)");
    }
    if (0..op.op_count()).any(|i| matches!(op.op_kind(i), K::sti_opcode | K::st0)) || form.starts_with("Fld") || form.starts_with("Fst") {
        return Some("x87: harness sem pilha x87 (validado em tests/lift.rs e test_runtime_primitives)");
    }
    if (0..op.op_count()).any(|i| matches!(op.op_kind(i), K::es_rDI | K::seg_rSI | K::seg_rDI)) {
        return Some("string op: 2 operandos de memória implícitos, harness com 1 janela (validado em tests/lift.rs)");
    }
    if m == Mnemonic::Int3 {
        return Some("int3: armadilha (sc_trap_int3), sem estado de saída comparável");
    }
    None
}

pub struct EmitConfig {
    pub forms_path: PathBuf,
    pub out_dir: PathBuf,
    pub vectors: u32,
    /// Programa real (para a variante "instância real" de cada forma).
    pub program: Option<Program>,
    pub coverage: (u64, u64),
}

pub struct EmitReport {
    pub forms: Vec<FormCase>,
    /// Formas do conjunto pedido deixadas de fora dos vetores, com o motivo.
    pub excluded: Vec<(String, u64, &'static str)>,
    pub variants: usize,
    pub grand_total: u64,
    pub covered_total: u64,
    pub cases_path: PathBuf,
    pub cpp_path: PathBuf,
    pub cases_hash: u64,
}

pub fn run(cfg: &EmitConfig) -> Result<EmitReport> {
    let rows = coverage::read_forms(&cfg.forms_path)?;
    let (sel_all, grand, covered) = coverage::select_coverage(&rows, cfg.coverage.0, cfg.coverage.1);
    let mut excluded = Vec::new();
    let mut sel = Vec::new();
    for r in sel_all {
        match harness_exclusion(&r.form) {
            Some(why) => excluded.push((r.form.clone(), r.total, why)),
            None => sel.push(r),
        }
    }
    let wanted: BTreeSet<String> = sel.iter().map(|r| r.form.clone()).collect();
    let inst: BTreeMap<String, (u64, Instruction)> = match &cfg.program {
        Some(p) => coverage::find_instances(p, &wanted),
        None => BTreeMap::new(),
    };
    let mut forms = Vec::new();
    let mut global = 0u32;
    for (fi, r) in sel.iter().enumerate() {
        let real = inst.get(&r.form).map(|(_, i)| i);
        let vs = synth_form(&r.form, fi as u32, global, real).with_context(|| format!("forma {}", r.form))?;
        let class = vs[0].class;
        let xmm_form = vs.iter().any(|v| v.xmm_form);
        forms.push(FormCase {
            name: r.form.clone(),
            total: r.total,
            class,
            xmm_form,
            first: global,
            real_instance: inst.get(&r.form).map(|(f, i)| (*f, format!("0x{:x}: {}", i.ip(), format_insn(i)))),
            variants: vs,
        });
        global += forms.last().unwrap().variants.len() as u32;
    }
    // Lifting isolado de cada variante.
    let prog = Program::synthetic(GUEST_BASE + SLOT_OFF as u64, Vec::new(), &[], Vec::new());
    let mut lifted: Vec<LiftedFn> = Vec::new();
    for f in &forms {
        for v in &f.variants {
            let mut l = emit::lift_isolated(&prog, &v.ins, &v.symbol)
                .with_context(|| format!("lift_isolated {} ({})", f.name, v.disasm))?;
            l.code = format!("// forma {} variante {}{}\n{}", f.name, v.index, if v.real { " (instância real)" } else { "" }, l.code);
            lifted.push(l);
        }
    }
    std::fs::create_dir_all(&cfg.out_dir)?;
    let cases = serialize(&forms, global, cfg.vectors)?;
    let cases_hash = fnv1a(&cases);
    let cases_path = cfg.out_dir.join("insn_cases.bin");
    std::fs::write(&cases_path, &cases)?;
    let mut cpp = emit::render_unit(
        &lifted,
        &format!(
            "emit-insn-tests: {} formas, {} variantes, wrappers isolados (emit_all_defined_flags) para o teste diferencial D2",
            forms.len(),
            global
        ),
    );
    let _ = writeln!(cpp, "// Tabela na ordem das variantes de insn_cases.bin (FNV-1a 0x{cases_hash:016x}).");
    let _ = writeln!(cpp, "extern \"C\" const ScFn g_sc_insn_fns[{global}] = {{");
    for f in &forms {
        for v in &f.variants {
            let _ = writeln!(cpp, "    {},", v.symbol);
        }
    }
    cpp.push_str("};\n");
    let _ = writeln!(cpp, "extern \"C\" const uint32_t g_sc_insn_fn_count = {global}u;");
    let _ = writeln!(cpp, "extern \"C\" const uint64_t g_sc_insn_cases_hash = 0x{cases_hash:016x}ull;");
    let cpp_path = cfg.out_dir.join("lifted_insns.cpp");
    std::fs::write(&cpp_path, cpp)?;
    Ok(EmitReport { variants: global as usize, forms, excluded, grand_total: grand, covered_total: covered, cases_path, cpp_path, cases_hash })
}

// ---- serialização ---------------------------------------------------------------------------------

struct W(Vec<u8>);
impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn str(&mut self, s: &str) -> Result<()> {
        ensure!(s.len() < 0xFFFF, "string longa");
        self.u16(s.len() as u16);
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// Formato (little-endian), espelhado em `runtime/tools/sc_insn_harness.h`.
fn serialize(forms: &[FormCase], n_variants: u32, vectors: u32) -> Result<Vec<u8>> {
    let mut w = W(Vec::new());
    w.0.extend_from_slice(MAGIC);
    w.u32(VERSION);
    w.u32(forms.len() as u32);
    w.u32(n_variants);
    w.u32(vectors);
    w.u64(REGION_BASE);
    let region_size = (SLOT_OFF + n_variants * SLOT_SIZE).div_ceil(0x4000) * 0x4000;
    w.u32(region_size);
    for v in [CTX_OFF, STUB_OFF, WIN_PAGE_OFF, WIN_OFF, WIN_SIZE, DATA_LO, DATA_HI, STACK_LO, STACK_HI, SLOT_OFF, SLOT_SIZE, LAND2, LAND3] {
        w.u32(v);
    }
    w.u64(GUEST_BASE);
    w.u64(SEED);
    for f in forms {
        w.u32(f.first);
        w.u32(f.variants.len() as u32);
        w.u8(f.class);
        w.u8(f.xmm_form as u8);
        w.u16(0);
        w.u64(f.total);
        w.str(&f.name)?;
    }
    for f in forms {
        for v in &f.variants {
            w.u32(v.form);
            w.u32(v.slot_off);
            w.u32(v.next_off);
            w.u32(v.taken_off);
            for b in [v.bytes.len() as u8, v.class, v.xmm_form as u8, v.fp_op, v.lane, v.packed as u8, v.uses_stack as u8, v.real as u8] {
                w.u8(b);
            }
            for b in [v.mem_kind, v.mem_rip as u8, v.mem_base, v.mem_index, v.mem_scale, v.mem_size, v.mem_align, v.nops] {
                w.u8(b);
            }
            w.u64(v.mem_disp as u64);
            w.u32(v.mem_rip_off);
            w.u32(0);
            for b in [v.shift_kind, v.shift_count, v.opsize, v.undefined, v.modified, v.rotate as u8, 0, 0] {
                w.u8(b);
            }
            for o in &v.ops {
                for b in [o.kind, o.reg, o.size, o.high8] {
                    w.u8(b);
                }
            }
            w.u64(v.imm);
            let mut b16 = [0u8; 16];
            b16[..v.bytes.len()].copy_from_slice(&v.bytes);
            w.0.extend_from_slice(&b16);
            w.str(&v.disasm)?;
            w.str(&v.symbol)?;
        }
    }
    Ok(w.0)
}

/// Caminho padrão do runner/verificador relativo à raiz do repositório.
pub fn default_out() -> &'static Path {
    Path::new("out/phase2")
}
