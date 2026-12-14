//! Contexto de emissão de uma instrução e leitura/escrita de operandos em C++.
//!
//! Convenções do C++ gerado (zero UB):
//! - registradores guest vivem no `CpuCtx` (`ctx->rax`…); leitura de 32/16/8 bits é
//!   `static_cast<uintN_t>(ctx->rax)` (`ah`/`bh`/`ch`/`dh`: `ctx->rax >> 8`);
//! - escrita de 32 bits zera os 32 bits altos (`ctx->rax = static_cast<uint32_t>(v)`); escrita de
//!   16/8 bits preserva os bits altos (`(ctx->rax & ~0xFFFFull) | v`, `ah`: máscara `0xFF00`);
//! - memória só via `sc_load*`/`sc_store*` (TSO) ou `sc_load_stack*`/`sc_store_stack*` (pilha
//!   segura, D5); endereço efetivo em `uint64_t` (aritmética modular), RIP-relativo como
//!   `sc_img(ctx, offset_de_imagem)` = `ctx->image_base_host + offset` (D3);
//! - temporários tipados (`const uint32_t a = …`) dentro do bloco `{ }` de cada instrução.

use super::liveness::{self, Flags};
use super::program::Program;
use anyhow::{Result, bail, ensure};
use iced_x86::{ConditionCode, Instruction, OpKind, Register};

/// Erro de forma não suportada (o texto começa com este prefixo).
pub const UNSUPPORTED: &str = "não suportada";

#[macro_export]
macro_rules! unsupported {
    ($cx:expr, $($arg:tt)*) => {
        anyhow::bail!("{} {}: {:?} ({})", $crate::lift::operands::UNSUPPORTED, format!($($arg)*), $cx.ins.code(), $cx.text())
    };
}

pub struct InsnCx<'a> {
    pub prog: &'a Program,
    pub ins: &'a Instruction,
    /// Flags que esta instrução precisa calcular.
    pub emit: Flags,
    pub relax_rsp: bool,
    pub relax_rbp: bool,
    /// Linhas do corpo (dentro do `{ }` da instrução).
    pub out: Vec<String>,
    /// Flags lidas (para declarar os locais).
    pub flags_read: Flags,
    /// Flags escritas.
    pub flags_written: Flags,
    ea_declared: bool,
    /// Modo `--typed` (Fase 5): expressão que substitui o endereço efetivo do operando de memória
    /// (`self + off::campo`), com o mesmo valor; `None` no emissor clássico.
    pub ea_override: Option<String>,
    /// Modo `--typed` (Fase 5, Passo 5.3): condição já calculada a partir do `cmp`/`test`
    /// anterior (dobrado) para `setcc`/`cmovcc`; [`InsnCx::cond`] a devolve sem ler flags.
    /// `None` no emissor clássico.
    pub cond_override: Option<String>,
}

impl<'a> InsnCx<'a> {
    pub fn new(prog: &'a Program, ins: &'a Instruction, emit: Flags, relax_rsp: bool, relax_rbp: bool) -> Self {
        InsnCx { prog, ins, emit, relax_rsp, relax_rbp, out: Vec::new(), flags_read: 0, flags_written: 0, ea_declared: false, ea_override: None, cond_override: None }
    }

    pub fn text(&self) -> String {
        format_insn(self.ins)
    }

    pub fn line(&mut self, s: impl Into<String>) {
        self.out.push(s.into());
    }

    pub fn guest(&self) -> String {
        format!("0x{:x}ull", self.ins.ip())
    }

    // ---- larguras ----

    /// Largura em bytes do operando `i` (registrador ou memória).
    pub fn width(&self, i: u32) -> usize {
        match self.ins.op_kind(i) {
            OpKind::Register => self.ins.op_register(i).size(),
            OpKind::Memory => self.ins.memory_size().size(),
            _ => 0,
        }
    }

    // ---- registradores ----

    pub fn gpr_field(r: Register) -> Option<&'static str> {
        Some(match r.full_register() {
            Register::RAX => "rax",
            Register::RCX => "rcx",
            Register::RDX => "rdx",
            Register::RBX => "rbx",
            Register::RSP => "rsp",
            Register::RBP => "rbp",
            Register::RSI => "rsi",
            Register::RDI => "rdi",
            Register::R8 => "r8",
            Register::R9 => "r9",
            Register::R10 => "r10",
            Register::R11 => "r11",
            Register::R12 => "r12",
            Register::R13 => "r13",
            Register::R14 => "r14",
            Register::R15 => "r15",
            _ => return None,
        })
    }

    pub fn is_high8(r: Register) -> bool {
        matches!(r, Register::AH | Register::CH | Register::DH | Register::BH)
    }

    /// Expressão de leitura de um GPR na largura do próprio registrador.
    pub fn read_gpr(&self, r: Register) -> Result<String> {
        let Some(f) = Self::gpr_field(r) else { unsupported!(self, "registrador {r:?}") };
        Ok(match r.size() {
            8 => format!("ctx->{f}"),
            4 => format!("static_cast<uint32_t>(ctx->{f})"),
            2 => format!("static_cast<uint16_t>(ctx->{f})"),
            1 if Self::is_high8(r) => format!("static_cast<uint8_t>(ctx->{f} >> 8)"),
            1 => format!("static_cast<uint8_t>(ctx->{f})"),
            _ => unsupported!(self, "registrador {r:?}"),
        })
    }

    /// Instrução de escrita de um GPR (`expr` já do tipo da largura do registrador).
    pub fn write_gpr(&self, r: Register, expr: &str) -> Result<String> {
        let Some(f) = Self::gpr_field(r) else { unsupported!(self, "registrador {r:?}") };
        Ok(match r.size() {
            8 => format!("ctx->{f} = {expr};"),
            4 => format!("ctx->{f} = static_cast<uint32_t>({expr});"),
            2 => format!("ctx->{f} = (ctx->{f} & ~0xFFFFull) | static_cast<uint16_t>({expr});"),
            1 if Self::is_high8(r) => {
                format!("ctx->{f} = (ctx->{f} & ~0xFF00ull) | (static_cast<uint64_t>(static_cast<uint8_t>({expr})) << 8);")
            }
            1 => format!("ctx->{f} = (ctx->{f} & ~0xFFull) | static_cast<uint8_t>({expr});"),
            _ => unsupported!(self, "registrador {r:?}"),
        })
    }

    pub fn xmm_index(&self, r: Register) -> Result<u32> {
        if !r.is_xmm() {
            unsupported!(self, "registrador {r:?} (só XMM)");
        }
        Ok(r as u32 - Register::XMM0 as u32)
    }
    pub fn xmm(&self, r: Register) -> Result<String> {
        Ok(format!("ctx->xmm[{}]", self.xmm_index(r)?))
    }
    /// Registrador MMX (`mm0..mm7` → `ctx->mm[i]`, D2).
    pub fn mm(&self, r: Register) -> Result<String> {
        if !r.is_mm() {
            unsupported!(self, "registrador {r:?} (só MMX)");
        }
        Ok(format!("ctx->mm[{}]", r as u32 - Register::MM0 as u32))
    }

    // ---- memória ----

    /// Operando de memória relativo à pilha segura (D5)?
    pub fn mem_is_stack(&self) -> bool {
        if self.ins.is_ip_rel_memory_operand() {
            return false;
        }
        let b = self.ins.memory_base();
        if b == Register::None || b.size() != 8 {
            return false;
        }
        (b == Register::RSP && self.relax_rsp) || (b == Register::RBP && self.relax_rbp)
    }

    /// Expressão do endereço efetivo (sem declarar `ea`).
    pub fn ea_expr(&self) -> Result<String> {
        let ins = self.ins;
        match ins.memory_segment() {
            Register::FS | Register::GS => unsupported!(self, "prefixo de segmento {:?}", ins.memory_segment()),
            _ => {}
        }
        if let Some(e) = &self.ea_override {
            return Ok(e.clone());
        }
        if ins.is_ip_rel_memory_operand() {
            let t = ins.ip_rel_memory_address();
            return Ok(format!("sc_img(ctx, 0x{:x}ull)", t.wrapping_sub(self.prog.image_base)));
        }
        let base = ins.memory_base();
        let index = ins.memory_index();
        let addr32 = (base != Register::None && base.size() == 4) || (index != Register::None && index.size() == 4);
        let mut parts = Vec::new();
        if base != Register::None {
            let Some(f) = Self::gpr_field(base) else { unsupported!(self, "base {base:?}") };
            parts.push(format!("ctx->{f}"));
        }
        if index != Register::None {
            let Some(f) = Self::gpr_field(index) else { unsupported!(self, "índice {index:?}") };
            let sc = ins.memory_index_scale();
            parts.push(if sc == 1 { format!("ctx->{f}") } else { format!("ctx->{f} * {sc}u") });
        }
        let disp = ins.memory_displacement64();
        if disp != 0 || parts.is_empty() {
            parts.push(format!("0x{disp:x}ull"));
        }
        let e = parts.join(" + ");
        Ok(if addr32 { format!("static_cast<uint64_t>(static_cast<uint32_t>({e}))") } else { e })
    }

    /// Nome da variável do endereço efetivo, declarando-a na primeira chamada.
    pub fn ea(&mut self) -> Result<String> {
        if !self.ea_declared {
            let e = self.ea_expr()?;
            self.out.push(format!("const uint64_t ea = {e};"));
            self.ea_declared = true;
        }
        Ok("ea".into())
    }

    fn mem_suffix(w: usize) -> Result<&'static str> {
        Ok(match w {
            1 => "8",
            2 => "16",
            4 => "32",
            8 => "64",
            16 => "128",
            _ => bail!("largura de memória {w}"),
        })
    }

    pub fn load(&mut self, w: usize) -> Result<String> {
        let ea = self.ea()?;
        let stack = if self.mem_is_stack() { "_stack" } else { "" };
        Ok(format!("sc_load{stack}{}({ea})", Self::mem_suffix(w)?))
    }
    pub fn store(&mut self, w: usize, v: &str) -> Result<String> {
        let ea = self.ea()?;
        let stack = if self.mem_is_stack() { "_stack" } else { "" };
        Ok(format!("sc_store{stack}{}({ea}, {v});", Self::mem_suffix(w)?))
    }
    /// Escrita de `w` bytes em `ea + off` (partes de um operando maior, ex.: `tbyte` do x87).
    pub fn store_at(&mut self, off: u64, w: usize, v: &str) -> Result<String> {
        if off == 0 {
            return self.store(w, v);
        }
        let ea = self.ea()?;
        let stack = if self.mem_is_stack() { "_stack" } else { "" };
        Ok(format!("sc_store{stack}{}({ea} + {off}u, {v});", Self::mem_suffix(w)?))
    }

    // ---- operandos inteiros genéricos ----

    /// Leitura do operando `i` como `uint{8w}_t` (imediatos truncados para `w`).
    pub fn rd(&mut self, i: u32, w: usize) -> Result<String> {
        match self.ins.op_kind(i) {
            OpKind::Register => {
                let r = self.ins.op_register(i);
                ensure!(r.size() == w || !r.is_gpr(), "largura {w} != registrador {r:?}");
                self.read_gpr(r)
            }
            OpKind::Memory => self.load(w),
            OpKind::Immediate8
            | OpKind::Immediate8_2nd
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate64
            | OpKind::Immediate8to16
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate32to64 => Ok(lit(self.ins.immediate(i), w)),
            k => unsupported!(self, "operando {k:?}"),
        }
    }

    /// Escrita do operando `i` (registrador ou memória) com `v` do tipo da largura `w`.
    pub fn wr(&mut self, i: u32, w: usize, v: &str) -> Result<String> {
        match self.ins.op_kind(i) {
            OpKind::Register => self.write_gpr(self.ins.op_register(i), v),
            OpKind::Memory => self.store(w, v),
            k => unsupported!(self, "destino {k:?}"),
        }
    }

    // ---- flags ----

    /// Expressão booleana de um código de condição (marca as flags lidas). Sem parênteses externos:
    /// só é usada como condição de `if` ou à esquerda de `?:` (precedência menor que `||`/`==`).
    pub fn cond(&mut self, cc: ConditionCode) -> Result<String> {
        use liveness::{CF, OF, PF, SF, ZF};
        if let Some(c) = &self.cond_override {
            return Ok(c.clone());
        }
        let (e, f) = match cc {
            ConditionCode::o => ("of", OF),
            ConditionCode::no => ("!of", OF),
            ConditionCode::b => ("cf", CF),
            ConditionCode::ae => ("!cf", CF),
            ConditionCode::e => ("zf", ZF),
            ConditionCode::ne => ("!zf", ZF),
            ConditionCode::be => ("cf || zf", CF | ZF),
            ConditionCode::a => ("!cf && !zf", CF | ZF),
            ConditionCode::s => ("sf", SF),
            ConditionCode::ns => ("!sf", SF),
            ConditionCode::p => ("pf", PF),
            ConditionCode::np => ("!pf", PF),
            ConditionCode::l => ("sf != of", SF | OF),
            ConditionCode::ge => ("sf == of", SF | OF),
            ConditionCode::le => ("zf || sf != of", ZF | SF | OF),
            ConditionCode::g => ("!zf && sf == of", ZF | SF | OF),
            ConditionCode::None => unsupported!(self, "sem código de condição"),
        };
        self.flags_read |= f;
        Ok(e.to_string())
    }

    pub fn read_flag(&mut self, f: Flags) -> &'static str {
        self.flags_read |= f;
        liveness::FLAG_NAMES.iter().find(|(b, _, _)| *b == f).map(|x| x.1).unwrap_or("cf")
    }

    /// Grava as flags pedidas (`self.emit`) a partir de `fl_expr` (bits RFLAGS, `uint64_t`).
    /// `producible`: flags que a expressão modela; indefinidas fora dela recebem `false`.
    pub fn flags_from(&mut self, fl_expr: &str, producible: Flags) -> Result<()> {
        let e = self.emit;
        if e == 0 {
            return Ok(());
        }
        let undefined = liveness::insn_flags(self.ins).undefined;
        let missing = e & !producible & !undefined;
        if missing != 0 {
            unsupported!(self, "flags {} não modeladas", liveness::names(missing));
        }
        if e & producible != 0 {
            self.out.push(format!("const uint64_t fl = {fl_expr};"));
        }
        for (b, n, c) in liveness::FLAG_NAMES {
            if e & b == 0 {
                continue;
            }
            if producible & b != 0 {
                self.out.push(format!("{n} = (fl & {c}) != 0;"));
            } else {
                self.out.push(format!("{n} = false;"));
            }
        }
        self.flags_written |= e;
        Ok(())
    }

    /// Atribuição direta de uma flag (se pedida).
    pub fn set_flag(&mut self, f: Flags, expr: &str) {
        if self.emit & f != 0 {
            let n = liveness::FLAG_NAMES.iter().find(|(b, _, _)| *b == f).unwrap().1;
            self.out.push(format!("{n} = {expr};"));
            self.flags_written |= f;
        }
    }
}

/// Tipo C++ sem sinal de `w` bytes.
pub fn ty(w: usize) -> &'static str {
    match w {
        1 => "uint8_t",
        2 => "uint16_t",
        4 => "uint32_t",
        _ => "uint64_t",
    }
}

pub fn bits(w: usize) -> usize {
    w * 8
}

/// Literal sem sinal truncado para `w` bytes.
pub fn lit(v: u64, w: usize) -> String {
    match w {
        1 => format!("0x{:x}u", v as u8),
        2 => format!("0x{:x}u", v as u16),
        4 => format!("0x{:x}u", v as u32),
        _ => format!("0x{v:x}ull"),
    }
}

/// Texto Intel da instrução (comentários e diagnósticos).
pub fn format_insn(ins: &Instruction) -> String {
    use iced_x86::{Formatter, IntelFormatter};
    let mut f = IntelFormatter::new();
    let o = f.options_mut();
    o.set_hex_prefix("0x");
    o.set_hex_suffix("");
    o.set_uppercase_hex(false);
    o.set_leading_zeros(false);
    o.set_show_branch_size(false);
    o.set_space_after_operand_separator(true);
    o.set_branch_leading_zeros(false);
    let mut s = String::new();
    f.format(ins, &mut s);
    s
}
