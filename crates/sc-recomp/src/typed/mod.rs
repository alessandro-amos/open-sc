//! Fase 5, Passo 5.2 — `sc-recomp emit --typed`: C++ estruturado e legível sobre o mesmo
//! IR/CFG do lifter clássico (D2/D4/D5/D6/D7), função por função, com fallback automático.
//!
//! Por função:
//! 1. CFG ([`cfg::build`]) e o emissor clássico ([`lemit::setup_emitter`]: liveness de flags,
//!    pilha segura D5, seletores de jump table D4, snapshots D7). A semântica de cada instrução de
//!    dados continua vindo de `ops_*.rs` (fonte única); aqui só muda a forma:
//!    - corpo de instrução simplificado ([`simplify`]): temporários substituídos sob regras que
//!      preservam a ordem das operações de memória (D5), casts redundantes removidos;
//!    - `cmp`/`test`/`ucomis*` imediatamente antes de `jcc`, com as flags mortas depois do salto
//!      (liveness D2), viram a condição do `if` (com/sem sinal conforme o `cc`; FP via
//!      `sc::jcc_<cc>(sc_ucomiss(...))`, mesma semântica de NaN/ZF/PF/CF);
//!    - `this` provado (fluxo de dados do Passo 5.1, `annotate::this_regs`) → `self` e
//!      `sc::field_get/field_set<T>(self, off::campo)` com `namespace sc_off::<Classe>` no arquivo;
//!    - `call` → `sc::call/icall/vcall(ctx, ..., ret)` (`sc_typed_rt.h`) com o nome do alvo.
//! 2. Grafo de blocos → [`structure::structure`] (if/else, laços, switch, early return) com
//!    verificação independente aresta por aresta.
//! 3. Qualquer pré-condição que não fecha (setjmp D6, instrução não suportada, verificação
//!    estrutural) → a função sai do emissor clássico, byte a byte igual ao `emit` sem `--typed`.

pub mod local_renames;
pub mod magic;
pub mod native;
pub mod simplify;
pub mod structure;
pub mod view;
#[cfg(test)]
mod tests;
#[cfg(test)]
#[path = "native_tests.rs"]
mod native_tests;

use crate::annotate::{self, Annotations};
use crate::emit::fn_symbol;
use crate::lift::cfg::{self, Dest, Flow, FuncCfg};
use crate::lift::emit::{self as lemit, FnEmitter, JtSelector, LONGJMP_IMPORTS, LiftOptions, LiftedFn, SETJMP_IMPORTS, StubCall};
use crate::lift::liveness;
use crate::lift::operands::{InsnCx, format_insn, ty as cty};
use crate::lift::program::Program;
use anyhow::{Result, bail};
use iced_x86::{ConditionCode, Instruction, Mnemonic, OpKind, Register};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;
use structure::{BlockInfo, Graph, StructStats, Term, Tgt};

/// Contexto compartilhado do `--typed` (montado uma vez).
#[derive(Debug, Clone, Default)]
pub struct TypedCtx {
    pub ann: Option<Arc<Annotations>>,
    /// Por classe de `ann.classes`: nome do namespace `sc_off::<ns>` (único).
    pub ns: Vec<String>,
    /// Por classe: offset → nome da constante (`--renames` aprovado, senão `m_0x<hex>`).
    pub fields: Vec<BTreeMap<i64, String>>,
    /// Só funções em `[lo, hi)` saem estruturadas (bissecção); as demais, clássicas.
    pub range: Option<(u64, u64)>,
    /// Passo 5.3: aliases `uint64_t &rax = ctx->rax;` (corpo sem `ctx->` repetido).
    pub alias_regs: bool,
    /// Passo 5.2b: `--native-sig` (registradores como locais, assinatura nativa + adaptador).
    pub native_sig: bool,
    /// Passo 5.2b: prova global (registradores lidos depois do retorno) e nomes nativos.
    pub native: Option<Arc<native::NativeGlobal>>,
    /// N3: endereços chamados por código fora do conjunto provado (ex.: `sc_fn_<hex>` em `src/manual`,
    /// borda FFI de crate Rust): tratados como fronteira (devolvem todos os caller-saved).
    pub ffi_boundary: BTreeSet<u64>,
    /// Acabamento visual: `self->campo` (`sc::FieldAt`, `struct ScView_<Classe>`) em vez de
    /// `sc::field_get/field_set(self, off::campo)`.
    pub field_views: bool,
    /// Acabamento visual: divisão inteira por constante (idioma `imul` mágico do clang) revertida
    /// para `x / D` quando a identidade é exata em todo o domínio ([`magic`]).
    pub magic_div: bool,
    /// Passo 5.4b: nomes legíveis aprovados para os locais de registrador das funções nativas
    /// (`--local-renames metadata/local_renames.toml`); `None` = saída idêntica à anterior.
    pub local_renames: Option<Arc<local_renames::LocalRenames>>,
}

const CPP_KEYWORDS: &[&str] = &[
    "alignas", "alignof", "and", "asm", "auto", "bool", "break", "case", "catch", "char", "class", "const", "constexpr", "continue",
    "default", "delete", "do", "double", "else", "enum", "explicit", "export", "extern", "false", "float", "for", "friend", "goto", "if",
    "inline", "int", "long", "mutable", "namespace", "new", "noexcept", "not", "nullptr", "operator", "or", "private", "protected",
    "public", "register", "return", "short", "signed", "sizeof", "static", "struct", "switch", "template", "this", "throw", "true",
    "try", "typedef", "typeid", "typename", "union", "unsigned", "using", "virtual", "void", "volatile", "while", "xor", "off", "self",
];

fn sanitize_ident(s: &str) -> String {
    let mut o = String::new();
    let mut prev_us = false;
    for c in s.chars() {
        let c = if c.is_ascii_alphanumeric() { c } else { '_' };
        if c == '_' && prev_us {
            continue;
        }
        prev_us = c == '_';
        o.push(c);
    }
    let o = o.trim_matches('_').to_string();
    if o.is_empty() || o.as_bytes()[0].is_ascii_digit() { format!("c_{o}") } else { o }
}

fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

impl TypedCtx {
    pub fn new(ann: Option<Arc<Annotations>>, range: Option<(u64, u64)>) -> TypedCtx {
        let mut ns = Vec::new();
        let mut fields = Vec::new();
        if let Some(a) = &ann {
            let mut seen: BTreeMap<String, usize> = BTreeMap::new();
            for c in &a.classes {
                let mut n = sanitize_ident(&c.name);
                if n.len() > 72 {
                    n = format!("{}_{:08x}", &n[..64], fnv1a(&c.name));
                }
                *seen.entry(n.clone()).or_default() += 1;
                ns.push(n);
            }
            // nomes repetidos (ex.: `A::B_C` e `A_B::C`): todos ganham sufixo do hash do nome real
            for (i, c) in a.classes.iter().enumerate() {
                if seen[&ns[i]] > 1 {
                    ns[i] = format!("{}_{:08x}", ns[i], fnv1a(&c.name));
                }
            }
            for c in &a.classes {
                let mut m: BTreeMap<i64, String> = BTreeMap::new();
                let mut used: BTreeSet<String> = BTreeSet::new();
                for (&off, f) in &c.fields {
                    if !(0..=0xFFFF_FFFF).contains(&off) {
                        continue;
                    }
                    // vptr nunca é renomeado (mesma regra do `--annotate`, Passo 5.1)
                    let base = match &f.name {
                        _ if off == 0 && c.has_vtable && f.width == 8 => "vptr".to_string(),
                        Some(n) if !CPP_KEYWORDS.contains(&n.as_str()) && !n.starts_with("m_0x") && n != "vptr" => n.clone(),
                        _ => format!("m_0x{off:x}"),
                    };
                    let name = if used.contains(&base) { format!("{base}_0x{off:x}") } else { base };
                    used.insert(name.clone());
                    m.insert(off, name);
                }
                // vptr implícito: classe com vtable e sem campo declarado em +0x0
                if c.has_vtable && !m.contains_key(&0) && !used.contains("vptr") {
                    m.insert(0, "vptr".to_string());
                }
                fields.push(m);
            }
        }
        TypedCtx { ann, ns, fields, range, alias_regs: true, native_sig: false, native: None, ffi_boundary: BTreeSet::new(), field_views: true, magic_div: true, local_renames: None }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TypedStats {
    pub typed: usize,
    pub fallback: usize,
    pub st: StructStats,
    /// `cmp`/`test` (inteiros) e `ucomis*`/`comis*` dobrados na condição do salto.
    pub folded_int: usize,
    pub folded_fp: usize,
    /// Passo 5.3: `cmp`/`test`/`ucomis*` dobrados na condição do `setcc`/`cmovcc` seguinte, e o total
    /// de `setcc`/`cmovcc` nas funções estruturadas.
    pub folded_setcc: usize,
    pub folded_cmov: usize,
    pub setcc_total: usize,
    pub cmov_total: usize,
    /// Passo 5.3: `push`/`pop` consecutivos agrupados em `sc::push/pop(ctx, ...)` (linhas removidas)
    /// e funções com aliases `uint64_t &rax = ctx->rax` (com o total de registradores).
    pub pushpop_groups: usize,
    pub pushpop_lines_saved: usize,
    pub alias_fns: usize,
    pub alias_regs: usize,
    pub self_reads: usize,
    /// Passo 5.3: `cmp`/`test` não dobrados com flags em forma legível (`zf = a == b;`).
    pub readable_flags: usize,
    /// Acessos `sc::field_get/field_set` e quantos usam constante nomeada (`--renames`).
    pub field_get: usize,
    pub field_set: usize,
    pub field_off_named: usize,
    pub field_off_m0x: usize,
    pub self_fns: usize,
    pub calls_direct: usize,
    pub calls_vcall: usize,
    pub calls_indirect: usize,
    /// Instruções que ficaram em bloco `{ ... }` (temporários que não puderam ser substituídos).
    pub insn_blocks: usize,
    /// `goto` do emissor clássico nas mesmas funções (antes).
    pub classic_gotos: usize,
    pub classic_lines: usize,
    pub typed_lines: usize,
    /// Passo 5.2b (`--native-sig`): funções nativas (folha sem `CpuCtx*`, folha com `ctx`, com
    /// chamadas), as que ficaram no `--typed` normal e detalhes.
    pub native: usize,
    pub native_leaf_noctx: usize,
    pub native_leaf_ctx: usize,
    pub native_calls: usize,
    pub native_fallback: usize,
    pub native_void: usize,
    pub native_params: usize,
    pub native_named_params: usize,
    pub native_frame_ops: usize,
    pub native_pushpop: usize,
    pub native_call_sites: usize,
    pub native_call_args: usize,
    pub native_inlined_args: usize,
    pub native_vfold: usize,
    pub native_syncs: usize,
    pub native_reloads: usize,
    pub native_ret_extra: usize,
    pub native_mixed: usize,
    pub native_dse: usize,
    pub native_lines: usize,
    pub native_frame_mem: usize,
    pub native_ret_narrow: usize,
    pub native_partial_full: usize,
    pub native_ret_fwd: usize,
    pub native_self_cmp: usize,
    /// Acabamento visual: divisões por constante revertidas (`x / D`), sem e com sinal, e
    /// registradores auxiliares do idioma omitidos por estarem mortos (`--native-sig`).
    pub magic_udiv: usize,
    pub magic_sdiv: usize,
    pub magic_urem: usize,
    pub magic_aux_dead: usize,
    /// Acabamento visual: funções com `self->campo` (`ScView_<Classe>`), acessos `self->campo`
    /// (leitura/escrita/`.addr()`) e funções que mantiveram `off::` (forma não coberta).
    pub view_fns: usize,
    pub view_reads: usize,
    pub view_writes: usize,
    pub view_addrs: usize,
    pub view_kept_off: usize,
    /// Passo 5.4b (`--local-renames`): funções nativas com locais renomeados, locais renomeados e
    /// entradas aprovadas recusadas pela guarda do emissor (colisão etc.).
    pub local_fns: usize,
    pub local_vars: usize,
    pub local_refused: usize,
}

impl TypedStats {
    pub fn add(&mut self, o: &TypedStats) {
        self.typed += o.typed;
        self.fallback += o.fallback;
        self.st.add(&o.st);
        self.folded_int += o.folded_int;
        self.folded_fp += o.folded_fp;
        self.folded_setcc += o.folded_setcc;
        self.folded_cmov += o.folded_cmov;
        self.setcc_total += o.setcc_total;
        self.cmov_total += o.cmov_total;
        self.pushpop_groups += o.pushpop_groups;
        self.pushpop_lines_saved += o.pushpop_lines_saved;
        self.alias_fns += o.alias_fns;
        self.alias_regs += o.alias_regs;
        self.self_reads += o.self_reads;
        self.readable_flags += o.readable_flags;
        self.field_get += o.field_get;
        self.field_set += o.field_set;
        self.field_off_named += o.field_off_named;
        self.field_off_m0x += o.field_off_m0x;
        self.magic_udiv += o.magic_udiv;
        self.magic_sdiv += o.magic_sdiv;
        self.magic_urem += o.magic_urem;
        self.magic_aux_dead += o.magic_aux_dead;
        self.view_fns += o.view_fns;
        self.view_reads += o.view_reads;
        self.view_writes += o.view_writes;
        self.view_addrs += o.view_addrs;
        self.view_kept_off += o.view_kept_off;
        self.local_fns += o.local_fns;
        self.local_vars += o.local_vars;
        self.local_refused += o.local_refused;
        self.self_fns += o.self_fns;
        self.calls_direct += o.calls_direct;
        self.calls_vcall += o.calls_vcall;
        self.calls_indirect += o.calls_indirect;
        self.insn_blocks += o.insn_blocks;
        self.classic_gotos += o.classic_gotos;
        self.classic_lines += o.classic_lines;
        self.typed_lines += o.typed_lines;
        self.native += o.native;
        self.native_leaf_noctx += o.native_leaf_noctx;
        self.native_leaf_ctx += o.native_leaf_ctx;
        self.native_calls += o.native_calls;
        self.native_fallback += o.native_fallback;
        self.native_void += o.native_void;
        self.native_params += o.native_params;
        self.native_named_params += o.native_named_params;
        self.native_frame_ops += o.native_frame_ops;
        self.native_pushpop += o.native_pushpop;
        self.native_call_sites += o.native_call_sites;
        self.native_call_args += o.native_call_args;
        self.native_inlined_args += o.native_inlined_args;
        self.native_vfold += o.native_vfold;
        self.native_syncs += o.native_syncs;
        self.native_reloads += o.native_reloads;
        self.native_ret_extra += o.native_ret_extra;
        self.native_mixed += o.native_mixed;
        self.native_dse += o.native_dse;
        self.native_lines += o.native_lines;
        self.native_frame_mem += o.native_frame_mem;
        self.native_ret_narrow += o.native_ret_narrow;
        self.native_partial_full += o.native_partial_full;
        self.native_ret_fwd += o.native_ret_fwd;
        self.native_self_cmp += o.native_self_cmp;
    }
}

/// Constantes de offset usadas por uma função: namespace → (classe, nome → offset).
/// Uso de um campo num arquivo: offset, largura (bytes; 0 = sem largura escalar) e formas usadas
/// (`off::campo` no `namespace sc_off::<ns>`, e/ou `self->campo` na `struct ScView_<ns>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldUse {
    pub off: i64,
    pub width: u32,
    pub via_off: bool,
    pub via_view: bool,
}

/// namespace → (nome da classe, campo → uso).
pub type Offsets = BTreeMap<String, (String, BTreeMap<String, FieldUse>)>;

#[derive(Debug, Clone)]
pub struct TypedFn {
    pub lifted: LiftedFn,
    /// `Some(motivo)` quando a função saiu do emissor clássico.
    pub fallback: Option<String>,
    pub stats: TypedStats,
    pub offsets: Offsets,
    /// Passo 5.2b: motivo de a função estruturada não ter saído em `--native-sig`.
    pub native_fallback: Option<String>,
}

fn count_gotos(code: &str) -> usize {
    code.lines().filter(|l| !l.trim_start().starts_with("//")).map(|l| l.matches("goto L_").count()).sum()
}

/// Levanta `addr` no modo `--typed` (ou clássico, com o motivo, se alguma pré-condição falha).
pub fn lift_function_typed(prog: &Program, addr: u64, opts: &LiftOptions, tcx: &TypedCtx) -> Result<TypedFn> {
    let cfg = cfg::build(prog, addr)?;
    let classic = lemit::lift_cfg(prog, &cfg, opts)?;
    let fallback = |classic: LiftedFn, why: String| {
        let st = TypedStats { fallback: 1, ..Default::default() };
        Ok(TypedFn { lifted: classic, fallback: Some(why), stats: st, offsets: Offsets::new(), native_fallback: None })
    };
    if let Some((lo, hi)) = tcx.range
        && !(lo..hi).contains(&addr)
    {
        return fallback(classic, "fora de --typed-range".into());
    }
    if opts.emit_all_defined_flags || !classic.unsupported.is_empty() {
        return fallback(classic, "modo de flags completo / instrução não suportada".into());
    }
    let mut native_fb = None;
    if tcx.native_sig {
        match typed_cfg(prog, &cfg, opts, tcx, true) {
            Ok((lifted, mut st, offsets)) => {
                st.typed = 1;
                st.native = 1;
                st.classic_gotos = count_gotos(&classic.code);
                st.classic_lines = classic.code.lines().count();
                st.typed_lines = lifted.code.lines().count();
                return Ok(TypedFn { lifted, fallback: None, stats: st, offsets, native_fallback: None });
            }
            Err(e) => native_fb = Some(format!("{e:#}")),
        }
    }
    match typed_cfg(prog, &cfg, opts, tcx, false) {
        Ok((lifted, mut st, offsets)) => {
            st.typed = 1;
            st.native_fallback = usize::from(native_fb.is_some());
            st.classic_gotos = count_gotos(&classic.code);
            st.classic_lines = classic.code.lines().count();
            st.typed_lines = lifted.code.lines().count();
            Ok(TypedFn { lifted, fallback: None, stats: st, offsets, native_fallback: native_fb })
        }
        Err(e) => fallback(classic, format!("{e:#}")),
    }
}

struct SelfInfo {
    class: usize,
    reg: Register,
    this_at: BTreeMap<u64, u32>,
}

struct TEm<'a> {
    em: FnEmitter<'a>,
    prog: &'a Program,
    cfg: &'a FuncCfg,
    tcx: &'a TypedCtx,
    selfi: Option<SelfInfo>,
    /// `cmp`/`test`/`ucomis*` dobrados no `jcc` seguinte.
    folded: BTreeSet<u64>,
    /// Condição (verdadeira, negada) pronta para o `jcc` do bloco.
    pending: Option<(String, String)>,
    /// Passo 5.3: `cmp`/`test`/`ucomis*` em `p` dobrado no `setcc`/`cmovcc` em `q` (p → q).
    cc_fold: BTreeMap<u64, u64>,
    /// Condição verdadeira pronta para o `setcc`/`cmovcc` em `q`.
    cc_pending: BTreeMap<u64, String>,
    jt_tgt: BTreeSet<u64>,
    st: TypedStats,
    /// Passo 5.2b: plano `--native-sig` (registradores como locais).
    nat: Option<native::Plan>,
    /// Passo 5.2b: parâmetro com nome lido (valor da entrada) sem substituição → local inicializado.
    leftover: native::Regs,
}

fn cc_name(cc: ConditionCode) -> &'static str {
    match cc {
        ConditionCode::o => "o",
        ConditionCode::no => "no",
        ConditionCode::b => "b",
        ConditionCode::ae => "ae",
        ConditionCode::e => "e",
        ConditionCode::ne => "ne",
        ConditionCode::be => "be",
        ConditionCode::a => "a",
        ConditionCode::s => "s",
        ConditionCode::ns => "ns",
        ConditionCode::p => "p",
        ConditionCode::np => "np",
        ConditionCode::l => "l",
        ConditionCode::ge => "ge",
        ConditionCode::le => "le",
        ConditionCode::g => "g",
        ConditionCode::None => "none",
    }
}

/// Código de condição com o predicado negado (`jcc` ↔ `jncc`).
pub fn inverse_cc(cc: ConditionCode) -> ConditionCode {
    use ConditionCode as C;
    match cc {
        C::o => C::no,
        C::no => C::o,
        C::b => C::ae,
        C::ae => C::b,
        C::e => C::ne,
        C::ne => C::e,
        C::be => C::a,
        C::a => C::be,
        C::s => C::ns,
        C::ns => C::s,
        C::p => C::np,
        C::np => C::p,
        C::l => C::ge,
        C::ge => C::l,
        C::le => C::g,
        C::g => C::le,
        C::None => C::None,
    }
}

/// Negação textual de uma condição (`zf` → `!zf`, `!zf` → `zf`, resto → `!(c)`).
pub fn negate(c: &str) -> String {
    let id = |s: &str| !s.is_empty() && s.chars().all(|x| x.is_ascii_alphanumeric() || x == '_');
    if id(c) {
        format!("!{c}")
    } else if let Some(r) = c.strip_prefix('!')
        && id(r)
    {
        r.to_string()
    } else {
        format!("!({c})")
    }
}

/// Literal sem sinal de largura `w` (sem sufixo em 8/16 bits: comparação em `int` sem `-Wsign-compare`).
fn ulit(v: u64, w: usize) -> String {
    let body = if v < 10 { format!("{v}") } else { format!("0x{v:x}") };
    match w {
        1 | 2 => body,
        4 => format!("{body}u"),
        _ => format!("{body}ull"),
    }
}

/// Literal com sinal do imediato `v` (já truncado a `w` bytes).
fn slit(v: u64, w: usize) -> String {
    let bits = w * 8;
    let sv: i64 = if bits == 64 { v as i64 } else { ((v << (64 - bits)) as i64) >> (64 - bits) };
    if (i32::MIN as i64..=i32::MAX as i64).contains(&sv) && sv != i32::MIN as i64 {
        format!("{sv}")
    } else {
        format!("static_cast<int{bits}_t>(0x{v:x}ull)")
    }
}

/// Condição inteira legível de `cmp`/`test` + `cc` ou `None` (usa o predicado exato `sc::jcc_*`).
/// `a`/`b`: expressões `uintN_t` dos operandos (do lifter clássico); `imm`: imediato truncado.
pub fn int_cond(test: bool, cc: ConditionCode, w: usize, a: &str, b: &str, imm: Option<u64>, same: bool) -> Option<(String, String)> {
    let bits = w * 8;
    let st = format!("int{bits}_t");
    let max_u: u64 = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
    let sx = |x: &str| simplify::cleanup(&format!("static_cast<{st}>({x})"));
    let bu = imm.map(|v| ulit(v, w)).unwrap_or_else(|| b.to_string());
    let rel = |l: String, op: &str, r: String, nop: &str| Some((format!("{l} {op} {r}"), format!("{l} {nop} {r}")));
    if !test {
        if a == b {
            return None; // auto-comparação: -Wtautological-compare
        }
        let sv = imm.map(|v| if bits == 64 { v as i64 } else { ((v << (64 - bits)) as i64) >> (64 - bits) });
        let (smin, smax) = if bits == 64 { (i64::MIN, i64::MAX) } else { (-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1) };
        let bs = imm.map(|v| slit(v, w)).unwrap_or_else(|| sx(b));
        return match cc {
            ConditionCode::e => rel(a.to_string(), "==", bu, "!="),
            ConditionCode::ne => rel(a.to_string(), "!=", bu, "=="),
            ConditionCode::b if imm != Some(0) => rel(a.to_string(), "<", bu, ">="),
            ConditionCode::ae if imm != Some(0) => rel(a.to_string(), ">=", bu, "<"),
            ConditionCode::be if imm != Some(max_u) => rel(a.to_string(), "<=", bu, ">"),
            ConditionCode::a if imm != Some(max_u) => rel(a.to_string(), ">", bu, "<="),
            ConditionCode::l if sv != Some(smin) => rel(sx(a), "<", bs, ">="),
            ConditionCode::ge if sv != Some(smin) => rel(sx(a), ">=", bs, "<"),
            ConditionCode::le if sv != Some(smax) => rel(sx(a), "<=", bs, ">"),
            ConditionCode::g if sv != Some(smax) => rel(sx(a), ">", bs, "<="),
            ConditionCode::s if imm == Some(0) => rel(sx(a), "<", "0".into(), ">="),
            ConditionCode::ns if imm == Some(0) => rel(sx(a), ">=", "0".into(), "<"),
            ConditionCode::s => rel(format!("static_cast<{st}>({a} - {b})"), "<", "0".into(), ">="),
            ConditionCode::ns => rel(format!("static_cast<{st}>({a} - {b})"), ">=", "0".into(), "<"),
            _ => None,
        };
    }
    let r = if same { a.to_string() } else { format!("({a} & {bu})") };
    match cc {
        ConditionCode::e | ConditionCode::be => rel(r, "==", "0".into(), "!="),
        ConditionCode::ne | ConditionCode::a => rel(r, "!=", "0".into(), "=="),
        ConditionCode::s | ConditionCode::l => rel(sx(&r), "<", "0".into(), ">="),
        ConditionCode::ns | ConditionCode::ge => rel(sx(&r), ">=", "0".into(), "<"),
        ConditionCode::le => rel(sx(&r), "<=", "0".into(), ">"),
        ConditionCode::g => rel(sx(&r), ">", "0".into(), "<="),
        _ => None,
    }
}

/// Texto seguro em comentário `//` (ASCII, sem `\`, sem `sc_fn_`), truncado.
fn comment(s: &str) -> String {
    let mut c = annotate::clean(s);
    if c.len() > 140 {
        c.truncate(137);
        c.push_str("...");
    }
    c
}

/// Substitui `ea` (declarado em `cx.out` como `const uint64_t ea = E;`) dentro de `x`.
fn subst_ea(out: &[String], x: &str) -> Option<String> {
    let mut e = None;
    for l in out {
        if let Some(r) = l.strip_prefix("const uint64_t ea = ").and_then(|r| r.strip_suffix(';')) {
            e = Some(r.to_string());
        } else {
            return None;
        }
    }
    Some(match e {
        Some(e) => simplify::replace_ident(x, "ea", &e),
        None => x.to_string(),
    })
}

/// Linha que declara variável (precisa de escopo próprio: `goto`/`case` não podem pulá-la).
fn is_decl(l: &str) -> bool {
    const TYPES: &[&str] = &[
        "const", "uint8_t", "uint16_t", "uint32_t", "uint64_t", "int8_t", "int16_t", "int32_t", "int64_t", "bool", "float", "double",
        "ScXmm", "unsigned", "auto", "alignas", "static", "ScJmpEntry",
    ];
    let w = l.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).next().unwrap_or("");
    TYPES.contains(&w) || simplify::parse_def(l).is_some()
}

/// `Some(false)` para `setcc`, `Some(true)` para `cmovcc` (inteiros).
fn setcc_cmov(ins: &Instruction) -> Option<bool> {
    if ins.condition_code() == ConditionCode::None {
        return None;
    }
    let m = format!("{:?}", ins.mnemonic());
    if m.starts_with("Set") {
        Some(false)
    } else if m.starts_with("Cmov") {
        Some(true)
    } else {
        None
    }
}

const GPR64: [Register; 16] = [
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

/// Ocorrências de `ctx-><f>` (campo inteiro, não prefixo de outro nome) em `l`: (início, fim).
fn ctx_field_spans(l: &str, f: &str) -> Vec<(usize, usize)> {
    let pat = format!("ctx->{f}");
    let b = l.as_bytes();
    let mut v = Vec::new();
    let mut from = 0;
    while let Some(k) = l[from..].find(&pat) {
        let st = from + k;
        let en = st + pat.len();
        from = en;
        let before_ok = st == 0 || !(b[st - 1].is_ascii_alphanumeric() || b[st - 1] == b'_' || b[st - 1] == b'>' || b[st - 1] == b'.');
        let after_ok = en == b.len() || !(b[en].is_ascii_alphanumeric() || b[en] == b'_');
        if before_ok && after_ok {
            v.push((st, en));
        }
    }
    v
}

/// O span `(st, en)` de `ctx->f` é escrito (`=`, `op=`, `++`, `--`)?
fn span_is_write(l: &str, st: usize, en: usize) -> bool {
    let after = l[en..].trim_start();
    let before = l[..st].trim_end();
    let assign = ["=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>="].iter().any(|op| after.starts_with(op) && !after.starts_with("=="));
    assign || after.starts_with("++") || after.starts_with("--") || before.ends_with("++") || before.ends_with("--") || before.ends_with('&')
}

/// Linha com chamada que recebe `ctx` (pode escrever qualquer registrador), exceto `sc_img(ctx, ..)`.
fn has_ctx_call(l: &str) -> bool {
    let t = simplify::tokenize(l);
    t.iter().enumerate().any(|(i, tok)| {
        *tok == simplify::Tok::Ident("ctx".into())
            && !matches!(t.get(i + 1), Some(simplify::Tok::Punct(p)) if p == "->")
            && !(i >= 2 && t[i - 2] == simplify::Tok::Ident("sc_img".into()))
    })
}

/// Substitui leituras de `ctx-><f>` por `self` nas linhas de **uma** instrução, enquanto `f` contém
/// o `this` provado: para de substituir `f` depois da linha que o escreve e para tudo depois de
/// uma chamada com `ctx` (a linha da chamada avalia os argumentos antes). Devolve as trocas.
pub fn self_subst_lines(lines: &mut [String], fields: &[&str]) -> usize {
    let mut live: Vec<&str> = fields.to_vec();
    let mut n = 0;
    for l in lines.iter_mut() {
        if live.is_empty() {
            break;
        }
        if l.starts_with('#') || l.contains('{') || l.contains('}') {
            break;
        }
        let mut written = Vec::new();
        for &f in &live {
            let spans = ctx_field_spans(l, f);
            if spans.is_empty() {
                continue;
            }
            let mut out = String::with_capacity(l.len());
            let mut last = 0;
            for (st, en) in spans {
                out.push_str(&l[last..st]);
                if span_is_write(l, st, en) {
                    out.push_str(&l[st..en]);
                    written.push(f);
                } else {
                    out.push_str("self");
                    n += 1;
                }
                last = en;
            }
            out.push_str(&l[last..]);
            *l = out;
        }
        if has_ctx_call(l) {
            break;
        }
        live.retain(|f| !written.contains(f));
    }
    n
}

/// Linhas `push`/`pop` de um registrador inteiro: (tso, push?, operando).
fn pushpop_line(l: &str) -> Option<(bool, bool, String)> {
    let gpr_ok = |f: &str| f != "rsp" && GPR64.iter().any(|r| InsnCx::gpr_field(*r) == Some(f));
    for (pre, tso) in [("sc_push64_stack(ctx, ", false), ("sc_push64(ctx, ", true)] {
        if let Some(v) = l.strip_prefix(pre).and_then(|r| r.strip_suffix(");")) {
            let ok = v == "self" || v.strip_prefix("ctx->").is_some_and(gpr_ok);
            return ok.then(|| (tso, true, v.to_string()));
        }
    }
    let r = l.strip_prefix("ctx->")?;
    let (f, rhs) = r.split_once(" = ")?;
    if !gpr_ok(f) {
        return None;
    }
    match rhs {
        "sc_pop64_stack(ctx);" => Some((false, false, format!("ctx->{f}"))),
        "sc_pop64(ctx);" => Some((true, false, format!("ctx->{f}"))),
        _ => None,
    }
}

/// `push a; push b; ...` / `pop a; pop b; ...` consecutivos (2+) → `sc::push(ctx, a, b)` /
/// `sc::pop(ctx, a, b)` (`sc_typed_rt.h`: mesmas chamadas, na mesma ordem; nenhum operando é `rsp`
/// e os valores empurrados são registradores, que `push` não altera). Devolve (grupos, linhas a menos).
pub fn group_pushpop(v: &mut Vec<String>) -> (usize, usize) {
    let mut out: Vec<String> = Vec::with_capacity(v.len());
    let (mut groups, mut saved) = (0, 0);
    let mut i = 0;
    while i < v.len() {
        let Some((tso, push, op)) = pushpop_line(&v[i]) else {
            out.push(std::mem::take(&mut v[i]));
            i += 1;
            continue;
        };
        let mut ops = vec![op];
        let mut j = i + 1;
        while j < v.len()
            && let Some((t2, p2, o2)) = pushpop_line(&v[j])
            && t2 == tso
            && p2 == push
        {
            ops.push(o2);
            j += 1;
        }
        if ops.len() >= 2 {
            groups += 1;
            saved += ops.len() - 1;
            let name = match (push, tso) {
                (true, false) => "sc::push",
                (true, true) => "sc::push_tso",
                (false, false) => "sc::pop",
                (false, true) => "sc::pop_tso",
            };
            out.push(format!("{name}(ctx, {});", ops.join(", ")));
        } else {
            out.push(std::mem::take(&mut v[i]));
        }
        i = j;
    }
    *v = out;
    (groups, saved)
}

/// Aliases de registradores (`uint64_t &rax = ctx->rax;`): troca `ctx-><gpr>` por `<gpr>` em
/// `lines` (fora de comentários `//`) e devolve os registradores usados, na ordem do `CpuCtx`.
/// Uma referência ao campo do `CpuCtx` é o mesmo objeto: leitura/escrita idênticas.
pub fn alias_regs(lines: &mut [String]) -> Vec<&'static str> {
    let names: Vec<&'static str> = GPR64.iter().map(|r| InsnCx::gpr_field(*r).unwrap()).collect();
    let mut used = vec![false; names.len()];
    for l in lines.iter_mut() {
        if !l.contains("ctx->") {
            continue;
        }
        let (code, cmt) = match l.find("//") {
            Some(k) => l.split_at(k),
            None => (l.as_str(), ""),
        };
        let mut code = code.to_string();
        let mut changed = false;
        for (k, f) in names.iter().enumerate() {
            let spans = ctx_field_spans(&code, f);
            if spans.is_empty() {
                continue;
            }
            used[k] = true;
            changed = true;
            let mut o = String::with_capacity(code.len());
            let mut last = 0;
            for (st, en) in spans {
                o.push_str(&code[last..st]);
                o.push_str(f);
                last = en;
            }
            o.push_str(&code[last..]);
            code = o;
        }
        if changed {
            *l = format!("{code}{cmt}");
        }
    }
    names.iter().zip(used).filter(|x| x.1).map(|x| *x.0).collect()
}

impl<'a> TEm<'a> {
    /// Campos (`rbx`...) que contêm o `this` provado antes da instrução em `a`.
    fn this_fields(&self, a: u64) -> Vec<&'static str> {
        let bits = self.this_bits(a);
        if bits == 0 {
            return vec![];
        }
        GPR64.iter().filter(|r| annotate::reg_bit(**r) & bits != 0).filter_map(|r| InsnCx::gpr_field(*r)).collect()
    }

    /// Expressão (só leitura) de um operando da instrução em `a`, com o `this` provado → `self`.
    fn self_subst(&mut self, a: u64, e: &str) -> String {
        let f = self.this_fields(a);
        if f.is_empty() {
            return e.to_string();
        }
        let mut v = vec![e.to_string()];
        let n = self_subst_lines(&mut v, &f);
        self.st.self_reads += n;
        v.pop().unwrap()
    }

    fn relax(&self) -> (bool, bool) {
        let o = &self.em.opts;
        (o.stack_relax && self.em.safety.relax_rsp(), o.stack_relax && self.em.safety.relax_rbp())
    }

    fn cx(&self, ins: &'a Instruction, emit: u8) -> InsnCx<'a> {
        let (rsp, rbp) = self.relax();
        let mut cx = InsnCx::new(self.prog, ins, emit, rsp, rbp);
        cx.ea_override = self.field_override(ins);
        // `--native-sig`: acesso ao frame (`[rsp+x]`, `[rbp-x]`) → `sp + K` (rsp da entrada)
        if let Some(p) = &self.nat
            && let Some(&k) = p.frame_mem.get(&ins.ip())
        {
            let mut e = native::sp_expr(k);
            let ix = ins.memory_index();
            if ix != Register::None
                && let Some(f) = InsnCx::gpr_field(ix)
            {
                let sc = ins.memory_index_scale();
                e.push_str(&if sc == 1 { format!(" + ctx->{f}") } else { format!(" + ctx->{f} * {sc}u") });
            }
            cx.ea_override = Some(e);
        }
        cx
    }

    fn this_bits(&self, a: u64) -> u32 {
        self.selfi.as_ref().and_then(|s| s.this_at.get(&a).copied()).unwrap_or(0)
    }

    /// Endereço `self + off::campo` quando a base do operando de memória é o `this` provado.
    fn field_override(&self, ins: &Instruction) -> Option<String> {
        let si = self.selfi.as_ref()?;
        if !(0..ins.op_count()).any(|k| ins.op_kind(k) == OpKind::Memory) {
            return None;
        }
        if ins.is_ip_rel_memory_operand() || ins.memory_index() != Register::None || matches!(ins.memory_segment(), Register::FS | Register::GS) {
            return None;
        }
        let base = ins.memory_base();
        if base == Register::None || base.size() != 8 || base == Register::RSP {
            return None;
        }
        if base == Register::RBP && self.relax().1 {
            return None;
        }
        if annotate::reg_bit(base) & si.this_at.get(&ins.ip()).copied().unwrap_or(0) == 0 {
            return None;
        }
        let disp = ins.memory_displacement64();
        if disp > 0xFFFF_FFFF {
            return None;
        }
        Some(match self.tcx.fields.get(si.class).and_then(|m| m.get(&(disp as i64))) {
            Some(n) => format!("self + off::{n}"),
            None if disp == 0 => "self".into(),
            None => format!("self + 0x{disp:x}ull"),
        })
    }

    /// `cmp`/`test`/`ucomis*` em `p` dobrável no `jcc` (cc) seguinte: (verdadeira, negada).
    /// Operandos de `cmp`/`test` em `p` como expressões `uintN_t` legíveis (campos/`self`):
    /// (largura, a, b, imediato truncado, mesmo registrador/mesma expressão).
    fn cmp_operands(&mut self, p: u64) -> Option<(usize, String, String, Option<u64>, bool)> {
        let ins = self.cfg.insns.get(&p)?;
        let mut cx = self.cx(ins, 0);
        let w = cx.width(0);
        if !(w == 1 || w == 2 || w == 4 || w == 8) || ins.op_count() != 2 {
            return None;
        }
        let a = cx.rd(0, w).ok()?;
        let b = cx.rd(1, w).ok()?;
        let a = simplify::cleanup(&simplify::field_sugar(&subst_ea(&cx.out, &a)?).0);
        let b = simplify::cleanup(&simplify::field_sugar(&subst_ea(&cx.out, &b)?).0);
        let imm = match ins.op_kind(1) {
            OpKind::Register | OpKind::Memory => None,
            _ => Some(if w == 8 { ins.immediate(1) } else { ins.immediate(1) & ((1u64 << (w * 8)) - 1) }),
        };
        let a = self.self_subst(p, &a);
        let b = self.self_subst(p, &b);
        let same = (ins.op_kind(0) == OpKind::Register && ins.op_kind(1) == OpKind::Register && ins.op0_register() == ins.op1_register()) || a == b;
        Some((w, a, b, imm, same))
    }

    /// Passo 5.3: flags de `cmp`/`test` (não dobrados) em forma legível, quando só ZF/CF/SF (cmp) ou
    /// ZF/SF/CF/OF (test) estão vivas: `zf = a == b;`, `cf = a < b;`, `zf = (a & b) == 0;`,
    /// `sf = static_cast<intN_t>(a & b) < 0;`, `cf = false;`. Com operando em memória, só uma flag
    /// (a carga não é duplicada). `None` → forma exata `sc_flags_*`.
    fn readable_flags(&mut self, a: u64, flags: liveness::Flags) -> Option<Vec<String>> {
        use liveness::{CF, OF, SF, ZF};
        let ins = &self.cfg.insns[&a];
        let test = match ins.mnemonic() {
            Mnemonic::Cmp => false,
            Mnemonic::Test => true,
            _ => return None,
        };
        if ins.has_lock_prefix() || flags == 0 || self.em.jt_capture.contains_key(&a) {
            return None;
        }
        let allowed = if test { ZF | SF | CF | OF } else { ZF | CF | SF };
        if flags & !allowed != 0 {
            return None;
        }
        let mem = (0..ins.op_count()).any(|k| ins.op_kind(k) == OpKind::Memory);
        if mem && flags.count_ones() > 1 {
            return None;
        }
        let (w, x, y, imm, same) = self.cmp_operands(a)?;
        let st = format!("int{}_t", w * 8);
        let bu = imm.map(|v| ulit(v, w)).unwrap_or_else(|| y.clone());
        let mut v = Vec::new();
        for (b, n) in [(CF, "cf"), (ZF, "zf"), (SF, "sf"), (OF, "of")] {
            if flags & b == 0 {
                continue;
            }
            let e = if test {
                let r = if same { x.clone() } else { format!("({x} & {bu})") };
                match n {
                    "zf" => format!("{r} == 0"),
                    "sf" => format!("{} < 0", simplify::cleanup(&format!("static_cast<{st}>({r})"))),
                    _ => "false".into(),
                }
            } else {
                match n {
                    "zf" if same => "true".into(),
                    "zf" => format!("{x} == {bu}"),
                    "cf" if same || imm == Some(0) => "false".into(),
                    "cf" => format!("{x} < {bu}"),
                    "sf" if imm == Some(0) => format!("{} < 0", simplify::cleanup(&format!("static_cast<{st}>({x})"))),
                    _ => return None,
                }
            };
            v.push(format!("{n} = {e};"));
        }
        self.st.readable_flags += 1;
        self.em.flags_used |= flags;
        Some(v)
    }

    /// `count`: contabiliza em `folded_int`/`folded_fp` (dobramento no `jcc`).
    fn fold_cond(&mut self, p: u64, cc: ConditionCode, count: bool) -> Option<(String, String)> {
        let c = count as usize;
        let ins = self.cfg.insns.get(&p)?;
        let m = ins.mnemonic();
        match m {
            Mnemonic::Cmp | Mnemonic::Test => {
                let (w, a, b, imm, same) = self.cmp_operands(p)?;
                if let Some(r) = int_cond(m == Mnemonic::Test, cc, w, &a, &b, imm, same) {
                    self.st.folded_int += c;
                    return Some(r);
                }
                // predicado exato sobre as flags calculadas como no clássico
                let n = w * 8;
                let t = cty(w);
                let fl = if m == Mnemonic::Test {
                    format!("sc_flags_logic{n}(static_cast<{t}>({a} & {b}))")
                } else {
                    format!("sc_flags_sub{n}({a}, {b})")
                };
                self.st.folded_int += c;
                let e = format!("sc::jcc_{}({fl})", cc_name(cc));
                Some((e.clone(), format!("!{e}")))
            }
            Mnemonic::Ucomiss | Mnemonic::Comiss | Mnemonic::Ucomisd | Mnemonic::Comisd => {
                let mut cx = self.cx(ins, liveness::ALL);
                lemit::emit_data(&mut cx).ok()?;
                let mut fl = None;
                let mut pre = Vec::new();
                for l in &cx.out {
                    if let Some(r) = l.strip_prefix("const uint64_t fl = ").and_then(|r| r.strip_suffix(';')) {
                        fl = Some(r.to_string());
                    } else if fl.is_none() {
                        pre.push(l.clone());
                    }
                }
                let fl = simplify::cleanup(&simplify::field_sugar(&subst_ea(&pre, &fl?)?).0);
                self.st.folded_fp += c;
                let e = format!("sc::jcc_{}({fl})", cc_name(cc));
                Some((e.clone(), format!("!{e}")))
            }
            _ => None,
        }
    }

    fn dest_tgt(&mut self, d: Dest, idx: &BTreeMap<u64, usize>) -> Result<Tgt> {
        Ok(match d {
            Dest::Local(t) => match idx.get(&t) {
                Some(b) => Tgt::Block(*b),
                None => bail!("alvo local {t:#x} não é início de bloco"),
            },
            _ => {
                let mut v = Vec::new();
                self.em.tail_to(d, &mut v)?;
                let v = v.into_iter().map(|l| self.name_tail(l)).collect();
                Tgt::Exit(v)
            }
        })
    }

    /// Nome do chamado em `[[clang::musttail]] return sc_fn_X(ctx);`.
    fn name_tail(&self, l: String) -> String {
        if let Some(r) = l.strip_prefix("[[clang::musttail]] return sc_fn_")
            && let Some(h) = r.strip_suffix("(ctx);")
            && let Ok(f) = u64::from_str_radix(h, 16)
        {
            return format!("{l} // {}", self.callee_name(f));
        }
        l
    }

    fn callee_name(&self, f: u64) -> String {
        let s = self.tcx.ann.as_ref().and_then(|a| a.sigs.get(&f)).map(|s| s.as_str()).unwrap_or_else(|| self.prog.func_name(f));
        if s.is_empty() { format!("0x{f:x}") } else { comment(s) }
    }

    fn vcall_comment(&self, a: u64, disp: u64) -> String {
        match self.tcx.ann.as_ref().and_then(|x| x.vcalls.get(&a)) {
            Some(v) => match &v.resolved_sig {
                Some(s) => comment(s),
                None if !v.candidates.is_empty() => {
                    let mut c: Vec<&str> = Vec::new();
                    for x in &v.candidates {
                        if !c.contains(&x.as_str()) {
                            c.push(x);
                        }
                        if c.len() == 2 {
                            break;
                        }
                    }
                    let n = v.cand_count.max(v.candidates.len());
                    comment(&format!("slot {}: {}{}", v.slot, c.join(" | "), if n > c.len() { format!(" (+{})", n - c.len()) } else { String::new() }))
                }
                None => format!("slot {}", v.slot),
            },
            None => format!("slot +0x{disp:x}"),
        }
    }

    /// Statements de uma instrução de dados (não desvio, não call). `--native-sig`: prólogo/
    /// epílogo e carga de vtable dobrada somem; leituras do valor da entrada → nome do parâmetro;
    /// `ctx->rax` → local `rax`.
    fn data_stmts(&mut self, a: u64) -> Result<Vec<String>> {
        if let Some(p) = &self.nat
            && let Some(&(k, r)) = p.push_store.get(&a)
        {
            let v = vec![format!("sc_store64({}, ctx->{});", native::sp_expr(k), native::NAMES[r])];
            return Ok(self.fin(a, v));
        }
        if let Some(p) = &self.nat
            && (p.frame_ops.contains(&a) || p.vfold_loads.contains(&a) || p.pop_junk.contains_key(&a))
        {
            return Ok(vec![]);
        }
        let v = self.data_stmts_inner(a)?;
        Ok(self.fin(a, v))
    }

    /// `--native-sig`: leituras de registrador com nome de parâmetro ainda com o valor da entrada
    /// (instrução que não o escreve) → nome do parâmetro; `ctx-><gpr>` → local `<gpr>`.
    fn fin(&mut self, a: u64, mut v: Vec<String>) -> Vec<String> {
        let Some(p) = &self.nat else { return v };
        let ein = p.e_in.get(&a).copied().unwrap_or(0);
        let w = p.rw.get(&a).map(|x| x.1).unwrap_or(0);
        let mut left = 0;
        for (&r, name) in &p.pnames {
            if ein & native::bit(r) == 0 {
                continue;
            }
            let f = native::NAMES[r];
            let subst = w & native::bit(r) == 0;
            for l in v.iter_mut() {
                let (code, cmt) = match l.find("//") {
                    Some(k) => l.split_at(k),
                    None => (l.as_str(), ""),
                };
                let spans = ctx_field_spans(code, f);
                if spans.is_empty() {
                    continue;
                }
                let mut o = String::with_capacity(l.len());
                let mut last = 0;
                for (st, en) in spans {
                    o.push_str(&code[last..st]);
                    let wr = span_is_write(code, st, en);
                    if subst && !wr {
                        o.push_str(name);
                    } else {
                        o.push_str(&code[st..en]);
                        if !wr {
                            left |= native::bit(r);
                        }
                    }
                    last = en;
                }
                o.push_str(&code[last..]);
                o.push_str(cmt);
                *l = o;
            }
        }
        self.leftover |= left;
        alias_regs(&mut v);
        self.partial_full(a, &mut v);
        v
    }

    /// `R = (R & ~0xFFull) | E;` → `R = E;` quando as partes de R não escritas estão mortas depois
    /// da instrução (liveness por partes): os bits lidos depois são idênticos.
    fn partial_full(&mut self, a: u64, v: &mut [String]) {
        let Some(p) = &self.nat else { return };
        let lo = p.lout_parts.get(&a).copied().unwrap_or(!0);
        let mut n = 0;
        for k in 0..v.len() {
            let t = v[k].trim_start();
            let ind = v[k].len() - t.len();
            let Some((lhs, rest)) = t.split_once(" = (") else { continue };
            let Some(r) = native::NAMES.iter().position(|x| *x == lhs) else { continue };
            let (mask, wp) = if let Some(e) = rest.strip_prefix(&format!("{lhs} & ~0xFFull) | ")) {
                (e, 0b0001u64)
            } else if let Some(e) = rest.strip_prefix(&format!("{lhs} & ~0xFFFFull) | ")) {
                (e, 0b0011u64)
            } else {
                continue;
            };
            let Some(e) = mask.strip_suffix(';') else { continue };
            if !simplify::is_primary(e) || e.contains('{') {
                continue;
            }
            let rest_parts = (0xFu64 & !wp) << (4 * r);
            if lo & rest_parts != 0 {
                continue;
            }
            if v[k + 1..].iter().any(|l| simplify::tokenize(l).iter().any(|x| matches!(x, simplify::Tok::Ident(q) if q == lhs))) {
                continue;
            }
            v[k] = format!("{}{lhs} = {e};", " ".repeat(ind));
            n += 1;
        }
        self.st.native_partial_full += n;
    }

    fn fin1(&mut self, a: u64, s: String) -> String {
        if self.nat.is_none() {
            return s;
        }
        let mut v = self.fin(a, vec![s]);
        v.pop().unwrap()
    }

    /// Valor atual de `r` lido no ponto `a` (`--native-sig`): parâmetro se ainda é o da entrada.
    fn rval(&self, a: u64, r: usize) -> String {
        let p = self.nat.as_ref().unwrap();
        if p.e_in.get(&a).copied().unwrap_or(0) & native::bit(r) != 0
            && let Some(n) = p.pnames.get(&r)
        {
            return n.clone();
        }
        native::NAMES[r].to_string()
    }

    fn data_stmts_inner(&mut self, a: u64) -> Result<Vec<String>> {
        if self.folded.contains(&a) {
            if self.pending.is_some() {
                return Ok(vec![]);
            }
        }
        let ins = &self.cfg.insns[&a];
        let flags = self.em.emit_flags(a);
        let m = ins.mnemonic();
        // xor/sub r, r (mesmo registrador, 32/64 bits) com flags mortas: zero
        if matches!(m, Mnemonic::Xor | Mnemonic::Sub)
            && flags == 0
            && ins.op_count() == 2
            && ins.op_kind(0) == OpKind::Register
            && ins.op_kind(1) == OpKind::Register
            && ins.op0_register() == ins.op1_register()
            && matches!(ins.op0_register().size(), 4 | 8)
            && let Some(f) = InsnCx::gpr_field(ins.op0_register())
        {
            return Ok(vec![format!("ctx->{f} = 0;")]);
        }
        // mov r64, r64 com a fonte provadamente `this`
        if m == Mnemonic::Mov
            && ins.op_count() == 2
            && ins.op_kind(0) == OpKind::Register
            && ins.op_kind(1) == OpKind::Register
            && ins.op0_register().size() == 8
            && ins.op1_register().size() == 8
            && annotate::reg_bit(ins.op1_register()) & self.this_bits(a) != 0
            && let Some(f) = InsnCx::gpr_field(ins.op0_register())
        {
            return Ok(vec![format!("ctx->{f} = self;")]);
        }
        if let Some(v) = self.readable_flags(a, flags) {
            return Ok(v);
        }
        let mut cx = self.cx(ins, flags);
        let sc = setcc_cmov(ins);
        match sc {
            Some(true) => self.st.cmov_total += 1,
            Some(false) => self.st.setcc_total += 1,
            None => {}
        }
        cx.cond_override = self.cc_pending.remove(&a);
        if let Some(&(site, idx)) = self.em.jt_capture.get(&a) {
            cx.line(format!("jt_idx_{site:x} = ctx->{};", InsnCx::gpr_field(idx).unwrap()));
        }
        lemit::emit_data(&mut cx)?;
        self.em.flags_used |= cx.flags_read | cx.flags_written;
        if sc == Some(false) {
            // `static_cast<uint8_t>(c ? 1u : 0u)` → `static_cast<uint8_t>(c)` (bool → 0/1)
            let c = match &cx.cond_override {
                Some(c) => c.clone(),
                None => InsnCx::new(self.prog, ins, 0, false, false).cond(ins.condition_code())?,
            };
            let (from, to) = (format!("({c} ? 1u : 0u)"), format!("({c})"));
            for l in cx.out.iter_mut() {
                if l.contains(&from) {
                    *l = l.replace(&from, &to);
                }
            }
        }
        let this_f = self.this_fields(a);
        if !this_f.is_empty() {
            self.st.self_reads += self_subst_lines(&mut cx.out, &this_f);
        }
        let mut v = Vec::new();
        for l in simplify::simplify(&cx.out) {
            // `~ x` → `~x` (forma do clang-format; só espaço)
            let l = if l.contains("~ ") { l.replace("~ ", "~") } else { l };
            let (l, g, s) = simplify::field_sugar(&l);
            self.st.field_get += g;
            self.st.field_set += s;
            v.push(l);
        }
        let needs_block = v.iter().any(|l| is_decl(l) || l.contains('{') || l.contains('}') || l.starts_with('#'));
        if needs_block {
            self.st.insn_blocks += 1;
            let mut o = vec![format!("{{ // 0x{a:x} {}", lemit::sanitize(&format_insn(ins)))];
            o.extend(v.into_iter().map(|l| format!("    {l}")));
            o.push("}".into());
            return Ok(o);
        }
        Ok(v)
    }

    fn push_variant(&self) -> &'static str {
        if self.relax().0 { "" } else { "_tso" }
    }

    /// `--native-sig`: `call` com argumentos posicionais (caller-saved escritos desde o último
    /// `call` vão para o `ctx`), resultado em `rax` (se vivo) e recarga dos demais caller-saved
    /// lidos depois.
    fn native_call(&mut self, a: u64) -> Result<Vec<String>> {
        use native::{ARGS, CALLER, NAMES, R10, R11, RAX, bit};
        let ins = &self.cfg.insns[&a];
        let flow = self.cfg.flow[&a].clone();
        let ret = self.prog.image_offset(ins.next_ip());
        let sfx = self.push_variant();
        let p = self.nat.as_ref().unwrap();
        let dirty = p.dirty_in.get(&a).copied().unwrap_or(0) & CALLER;
        let ein = p.e_in.get(&a).copied().unwrap_or(0);
        let live = p.live_out.get(&a).copied().unwrap_or(0);
        let fold = p.vfold.get(&a).copied();
        let filler = |r: usize| -> String {
            if dirty & bit(r) != 0 {
                NAMES[r].to_string()
            } else if ein & p.live_entry & bit(r) != 0 {
                p.pnames.get(&r).cloned().unwrap_or_else(|| NAMES[r].to_string())
            } else {
                format!("ctx->{}", NAMES[r])
            }
        };
        let mut k: Option<usize> = None;
        for (i, r) in ARGS.iter().enumerate() {
            if dirty & bit(*r) != 0 {
                k = Some(i);
            }
        }
        if fold.is_some() && k.is_none() {
            k = Some(0);
        }
        let args: Vec<String> = match k {
            Some(k) => ARGS[..=k].iter().map(|r| filler(*r)).collect(),
            None => vec![],
        };
        let mut v = Vec::new();
        for r in [RAX, R10, R11] {
            if dirty & bit(r) != 0 && !(fold.is_some() && r == RAX) {
                v.push(format!("ctx->{0} = {0};", NAMES[r]));
                self.st.native_syncs += 1;
            }
        }
        self.st.native_call_sites += 1;
        self.st.native_call_args += args.len();
        let argstr: String = args.iter().map(|x| format!(", {x}")).collect();
        let call = match flow {
            Flow::Call { target, .. } => {
                let f = match target {
                    Dest::Func(f) => f,
                    Dest::Stub(s) => match self.em.stub_target(s)? {
                        StubCall::Func(f) => f,
                        StubCall::Addr(e) => match e.strip_suffix(" */").and_then(|x| x.split_once(" /* ")) {
                            Some((img, symb)) if img.starts_with("sc_img(") => {
                                self.st.calls_indirect += 1;
                                let line = format!("sc::icall{sfx}(ctx, {img}, 0x{ret:x}ull{argstr}); // {symb}");
                                return Ok(self.native_call_tail(a, v, line, live, &flow));
                            }
                            _ => bail!("stub sem alvo estático"),
                        },
                    },
                    Dest::Local(_) => bail!("call local"),
                };
                self.em.callees.insert(f);
                self.st.calls_direct += 1;
                format!("sc::call{sfx}(ctx, {}, 0x{ret:x}ull{argstr}); // {}", fn_symbol(f), self.callee_name(f))
            }
            Flow::CallIndirect => {
                if self.em.opts.trace_vcall {
                    bail!("--trace-vcall");
                }
                if let Some((_, o, disp)) = fold {
                    let obj = self.rval(a, o);
                    let obj = if disp == 0 { obj } else { format!("{obj} + 0x{disp:x}ull") };
                    let slot = ins.memory_displacement64();
                    self.st.calls_vcall += 1;
                    self.st.native_vfold += 1;
                    format!("sc::vcall{sfx}(ctx, {obj}, 0x{slot:x}ull, 0x{ret:x}ull{argstr}); // {}", self.vcall_comment(a, slot))
                } else {
                    let mut cx = self.cx(ins, 0);
                    let t = self.em.indirect_target(&mut cx)?;
                    let Some(t) = subst_ea(&cx.out, &t) else { bail!("alvo indireto com temporários") };
                    let (t, g, _) = simplify::field_sugar(&simplify::cleanup(&t));
                    self.st.field_get += g;
                    let vform = ins.op_kind(0) == OpKind::Memory && !ins.is_ip_rel_memory_operand() && ins.memory_index() == Register::None;
                    if let Some((img, symb)) = t.strip_suffix(" */").and_then(|x| x.split_once(" /* "))
                        && img.starts_with("sc_img(")
                    {
                        self.st.calls_indirect += 1;
                        format!("sc::icall{sfx}(ctx, {img}, 0x{ret:x}ull{argstr}); // {symb}")
                    } else {
                        let t = self.fin1(a, t);
                        let cmt = if vform {
                            self.st.calls_vcall += 1;
                            format!(" // {}", self.vcall_comment(a, ins.memory_displacement64()))
                        } else {
                            self.st.calls_indirect += 1;
                            String::new()
                        };
                        format!("sc::icall{sfx}(ctx, {t}, 0x{ret:x}ull{argstr});{cmt}")
                    }
                }
            }
            _ => bail!("native_call em instrução que não é call"),
        };
        Ok(self.native_call_tail(a, v, call, live, &flow))
    }

    fn native_call_tail(&mut self, a: u64, mut v: Vec<String>, call: String, live: native::Regs, flow: &Flow) -> Vec<String> {
        use native::{CALLER, NAMES, RAX, bit};
        v.push(if live & bit(RAX) != 0 { format!("rax = {call}") } else { call });
        for r in native::regs_iter(live & CALLER & !bit(RAX)) {
            v.push(format!("{0} = ctx->{0};", NAMES[r]));
            self.st.native_reloads += 1;
        }
        if matches!(flow, Flow::Call { returns: false, .. }) {
            v.push(format!("sc_trap_noreturn(ctx, 0x{a:x}ull);"));
        }
        v
    }

    /// Statements de um `call` (direto, import, indireto/vcall), com `try`/`catch` D7.
    fn call_stmts(&mut self, a: u64) -> Result<Vec<String>> {
        let ins = &self.cfg.insns[&a];
        let flow = self.cfg.flow[&a].clone();
        let ret = self.prog.image_offset(ins.next_ip());
        let sfx = self.push_variant();
        let mut body: Vec<String> = Vec::new();
        let returns;
        match flow {
            Flow::Call { target, returns: r } => {
                returns = r;
                let sym = match target {
                    Dest::Stub(s) => self.prog.stub_import_symbol(s),
                    _ => None,
                };
                if sym.is_some_and(|n| SETJMP_IMPORTS.contains(&n)) {
                    bail!("setjmp (D6)");
                }
                if sym.is_some_and(|n| LONGJMP_IMPORTS.contains(&n)) {
                    self.em.longjmp_sites += 1;
                    return Ok(vec![lemit::longjmp_line()]);
                }
                match target {
                    Dest::Func(f) => {
                        self.em.callees.insert(f);
                        self.st.calls_direct += 1;
                        body.push(format!("sc::call{sfx}(ctx, {}, 0x{ret:x}ull); // {}", fn_symbol(f), self.callee_name(f)));
                    }
                    Dest::Stub(s) => match self.em.stub_target(s)? {
                        StubCall::Func(f) => {
                            self.em.callees.insert(f);
                            self.st.calls_direct += 1;
                            body.push(format!("sc::call{sfx}(ctx, {}, 0x{ret:x}ull); // {}", fn_symbol(f), self.callee_name(f)));
                        }
                        StubCall::Addr(e) => {
                            self.st.calls_indirect += 1;
                            match e.strip_suffix(" */").and_then(|x| x.split_once(" /* ")) {
                                Some((img, symb)) if img.starts_with("sc_img(") => {
                                    body.push(format!("sc::icall{sfx}(ctx, {img}, 0x{ret:x}ull); // {symb}"));
                                }
                                _ => {
                                    // slot lido em tempo de execução: mesma ordem do clássico (push, depois carga)
                                    let st = if sfx.is_empty() { "_stack" } else { "" };
                                    body.push(format!("sc_push64{st}(ctx, sc_img(ctx, 0x{ret:x}ull));"));
                                    body.push(format!("sc_dispatch(ctx, {e});"));
                                }
                            }
                        }
                    },
                    Dest::Local(_) => bail!("call local"),
                }
            }
            Flow::CallIndirect => {
                if lemit::slot_import(self.prog, ins).is_some_and(|n| LONGJMP_IMPORTS.contains(&n)) {
                    self.em.longjmp_sites += 1;
                    return Ok(vec![lemit::longjmp_line()]);
                }
                if lemit::slot_import(self.prog, ins).is_some_and(|n| SETJMP_IMPORTS.contains(&n)) {
                    bail!("call [slot de setjmp] (D6)");
                }
                let mut cx = self.cx(ins, 0);
                let ovr = cx.ea_override.is_some();
                let t = self.em.indirect_target(&mut cx)?;
                let Some(t) = subst_ea(&cx.out, &t) else { bail!("alvo indireto com temporários") };
                let (t, g, _) = simplify::field_sugar(&simplify::cleanup(&t));
                self.st.field_get += g;
                let mut pre = Vec::new();
                if self.em.opts.trace_vcall
                    && let Some(l) = lemit::trace_vcall_line(self.prog, ins)
                {
                    self.em.vcall_traces += 1;
                    pre.push("#ifdef SC_TRACE_VCALL".to_string());
                    pre.push(l);
                    pre.push("#endif".to_string());
                }
                let base = ins.memory_base();
                let vcall_form = ins.op_kind(0) == OpKind::Memory
                    && !ins.is_ip_rel_memory_operand()
                    && !ovr
                    && !cx.mem_is_stack()
                    && ins.memory_index() == Register::None
                    && base != Register::None
                    && base.size() == 8
                    && base != Register::RSP
                    && !matches!(ins.memory_segment(), Register::FS | Register::GS);
                if let Some((img, symb)) = t.strip_suffix(" */").and_then(|x| x.split_once(" /* "))
                    && img.starts_with("sc_img(")
                {
                    self.st.calls_indirect += 1;
                    body.push(format!("sc::icall{sfx}(ctx, {img}, 0x{ret:x}ull); // {symb}"));
                } else if vcall_form {
                    let disp = ins.memory_displacement64();
                    let f = InsnCx::gpr_field(base).unwrap();
                    self.st.calls_vcall += 1;
                    body.push(format!("sc::vcall{sfx}(ctx, ctx->{f}, 0x{disp:x}ull, 0x{ret:x}ull); // {}", self.vcall_comment(a, disp)));
                } else {
                    self.st.calls_indirect += 1;
                    body.push(format!("sc::icall{sfx}(ctx, {t}, 0x{ret:x}ull);"));
                }
                let mut v = pre;
                v.extend(self.em.wrap_eh(a, body));
                return Ok(v);
            }
            _ => bail!("call_stmts em instrução que não é call"),
        }
        let mut v = self.em.wrap_eh(a, body);
        if !returns {
            v.push(format!("sc_trap_noreturn(ctx, 0x{a:x}ull);"));
        }
        Ok(v)
    }

    fn insn_stmts(&mut self, a: u64) -> Result<Vec<String>> {
        match self.cfg.flow[&a] {
            Flow::Call { .. } | Flow::CallIndirect if self.nat.is_some() => self.native_call(a),
            Flow::Call { .. } | Flow::CallIndirect => self.call_stmts(a),
            _ => self.data_stmts(a),
        }
    }

    /// Dobramentos: `cmp`/`test`/`ucomis*` imediatamente antes do `jcc` que termina o bloco,
    /// com as flags mortas depois do salto e alvos distintos.
    fn compute_folds(&mut self) {
        for b in &self.cfg.blocks {
            let n = b.insns.len();
            if n < 2 {
                continue;
            }
            let last = b.insns[n - 1];
            let Flow::Jcc { target, .. } = self.cfg.flow[&last] else { continue };
            if self.cfg.fall.get(&last) == Some(&target) {
                continue;
            }
            let p = b.insns[n - 2];
            if self.cfg.flow[&p] != Flow::Next || self.em.jt_capture.contains_key(&p) {
                continue;
            }
            let ins = &self.cfg.insns[&p];
            if ins.has_lock_prefix() || !matches!(ins.mnemonic(), Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Ucomiss | Mnemonic::Comiss | Mnemonic::Ucomisd | Mnemonic::Comisd) {
                continue;
            }
            let live_after = self.em.live.live_out.get(&last).copied().unwrap_or(liveness::ALL);
            if live_after & liveness::insn_flags(ins).modified != 0 {
                continue;
            }
            self.folded.insert(p);
        }
        // Passo 5.3: `cmp`/`test`/`ucomis*` imediatamente antes de `setcc`/`cmovcc`, com as flags
        // que ele modifica mortas depois do consumidor (liveness D2).
        for b in &self.cfg.blocks {
            for w in b.insns.windows(2) {
                let (p, q) = (w[0], w[1]);
                if self.folded.contains(&p) || self.cfg.flow[&p] != Flow::Next || self.cfg.flow[&q] != Flow::Next {
                    continue;
                }
                if self.em.jt_capture.contains_key(&p) || self.em.jt_capture.contains_key(&q) {
                    continue;
                }
                let (pi, qi) = (&self.cfg.insns[&p], &self.cfg.insns[&q]);
                let Some(cmov) = setcc_cmov(qi) else { continue };
                if pi.has_lock_prefix() || !matches!(pi.mnemonic(), Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Ucomiss | Mnemonic::Comiss | Mnemonic::Ucomisd | Mnemonic::Comisd) {
                    continue;
                }
                // duas cargas (cmp [m1] + cmov r, [m2]) trocariam de ordem (D5): não dobra
                let mem = |i: &Instruction| (0..i.op_count()).any(|k| i.op_kind(k) == OpKind::Memory);
                if cmov && mem(pi) && mem(qi) {
                    continue;
                }
                let pf = liveness::insn_flags(pi);
                let live_after = self.em.live.live_out.get(&q).copied().unwrap_or(liveness::ALL);
                if live_after & (pf.modified | pf.undefined) != 0 {
                    continue;
                }
                self.cc_fold.insert(p, q);
            }
        }
    }

    fn build_graph(&mut self) -> Result<Graph> {
        let cfg = self.cfg;
        let idx: BTreeMap<u64, usize> = cfg.blocks.iter().enumerate().map(|(i, b)| (b.start, i)).collect();
        let mut blocks = Vec::with_capacity(cfg.blocks.len());
        for b in &cfg.blocks {
            let mut stmts = Vec::new();
            // linhas por instrução (ordem do bloco), para os dobramentos de várias instruções
            let mut per: Vec<(u64, Vec<String>)> = Vec::with_capacity(b.insns.len());
            let mut exit = Vec::new();
            let mut eh_succs = Vec::new();
            let mut has_call = false;
            let n = b.insns.len();
            let mut term = Term::Exit;
            self.pending = None;
            for (k, &a) in b.insns.iter().enumerate() {
                let flow = cfg.flow[&a].clone();
                if matches!(flow, Flow::Call { .. } | Flow::CallIndirect) {
                    has_call = true;
                    if let Some(e) = cfg.eh_calls.get(&a) {
                        match idx.get(&e.landing_pad) {
                            Some(&lp) => eh_succs.push(lp),
                            None => bail!("landing pad {:#x} fora dos blocos", e.landing_pad),
                        }
                    }
                }
                // Passo 5.3: cmp/test dobrado no setcc/cmovcc seguinte (instrução omitida)
                if let Some(&q) = self.cc_fold.get(&a) {
                    let qi = &cfg.insns[&q];
                    if let Some((t, _)) = self.fold_cond(a, qi.condition_code(), false) {
                        if setcc_cmov(qi) == Some(true) {
                            self.st.folded_cmov += 1;
                        } else {
                            self.st.folded_setcc += 1;
                        }
                        let t = self.fin1(a, t);
                        self.cc_pending.insert(q, t);
                        per.push((a, vec![]));
                        continue;
                    }
                }
                // cmp/test dobrado: condição calculada aqui, instrução omitida
                if self.folded.contains(&a)
                    && let Some(&next) = b.insns.get(k + 1)
                    && let Flow::Jcc { cc, .. } = cfg.flow[&next]
                {
                    self.pending = self.fold_cond(a, cc, true).map(|(t, f)| (self.fin1(a, t), self.fin1(a, f)));
                    if self.pending.is_none() {
                        self.folded.remove(&a);
                    }
                }
                let last = k + 1 == n;
                if !last {
                    let s = self.insn_stmts(a)?;
                    per.push((a, s));
                    continue;
                }
                let ins = &cfg.insns[&a];
                term = match flow {
                    Flow::Jcc { cc, target } => {
                        let (t, f) = match self.pending.take() {
                            Some(x) => x,
                            None => {
                                let mut cx = InsnCx::new(self.prog, ins, 0, false, false);
                                let c = cx.cond(cc)?;
                                // Passo 5.3: negação pelo código de condição inverso (De Morgan já
                                // aplicado: `!(zf || sf != of)` → `!zf && sf == of`), mesmas flags
                                let nf = cx.cond(inverse_cc(cc))?;
                                self.em.flags_used |= cx.flags_read;
                                (self.fin1(a, c), self.fin1(a, nf))
                            }
                        };
                        let taken = self.dest_tgt(target, &idx)?;
                        let Some(&fd) = cfg.fall.get(&a) else { bail!("jcc sem queda em {a:#x}") };
                        let fall = self.dest_tgt(fd, &idx)?;
                        Term::Cond { t, f, taken, fall }
                    }
                    Flow::Jmp { target } => Term::Goto(self.dest_tgt(target, &idx)?),
                    Flow::Switch => self.switch_term(a, &idx)?,
                    Flow::Ret if self.nat.is_some() => {
                        let p = self.nat.as_ref().unwrap();
                        let (extra, rr) = (p.ret_sync.get(&a).copied().unwrap_or(0), p.returns_rax);
                        for r in native::regs_iter(extra) {
                            exit.push(format!("ctx->{} = {};", native::NAMES[r], self.rval(a, r)));
                        }
                        let (ty, _) = native::ret_ty(p);
                        let rv = self.rval(a, native::RAX);
                        exit.push(if !rr {
                            "return;".to_string()
                        } else if ty == "uint64_t" {
                            format!("return {rv};")
                        } else {
                            format!("return static_cast<{ty}>({rv});")
                        });
                        Term::Exit
                    }
                    Flow::Ret => {
                        let extra = if ins.op_count() == 1 { ins.immediate(0) as u16 as u64 } else { 0 };
                        exit.push(if extra == 0 { "return sc::ret(ctx);".to_string() } else { format!("return sc::ret(ctx, {});", 8 + extra) });
                        Term::Exit
                    }
                    Flow::JmpIndirect => {
                        if lemit::slot_import(self.prog, ins).is_some_and(|n| LONGJMP_IMPORTS.contains(&n)) {
                            self.em.longjmp_sites += 1;
                            exit.push(lemit::longjmp_line());
                        } else {
                            let mut cx = self.cx(ins, 0);
                            let t = self.em.indirect_target(&mut cx)?;
                            let Some(t) = subst_ea(&cx.out, &t) else { bail!("alvo de tail call indireta com temporários") };
                            let (t, g, _) = simplify::field_sugar(&simplify::cleanup(&t));
                            self.st.field_get += g;
                            exit.push(format!("[[clang::musttail]] return sc_dispatch_resolve(ctx, {t})(ctx);"));
                        }
                        Term::Exit
                    }
                    Flow::Trap => {
                        match ins.mnemonic() {
                            Mnemonic::Ud2 => exit.push(format!("sc_trap_ud2(ctx, 0x{a:x}ull);")),
                            Mnemonic::Int3 => exit.push(format!("sc_trap_int3(ctx, 0x{a:x}ull);")),
                            _ => bail!("armadilha não suportada em {a:#x}"),
                        }
                        Term::Exit
                    }
                    Flow::Next | Flow::Call { .. } | Flow::CallIndirect => {
                        let s = self.insn_stmts(a)?;
                        per.push((a, s));
                        // mesma queda do clássico (que a escreve depois da instrução, se houver)
                        match cfg.fall.get(&a) {
                            Some(&d) => Term::Goto(self.dest_tgt(d, &idx)?),
                            None => Term::Exit,
                        }
                    }
                };
            }
            self.fold_magic(&mut per);
            for (_, v) in per {
                stmts.extend(v);
            }
            // Bloco de saída nunca continua no texto estruturado: a última linha precisa sair da
            // função (return / musttail / [[noreturn]]); senão o clássico cairia no bloco seguinte.
            if matches!(term, Term::Exit) {
                let last = exit.last().or(stmts.last()).map(|l| l.trim_start()).unwrap_or("");
                let ok = ["return", "[[clang::musttail]] return ", "sc_trap_", "sc_longjmp_exec("].iter().any(|p| last.starts_with(p));
                if !ok {
                    bail!("bloco {:#x} sem saída explícita", b.start);
                }
            }
            let (g, sv) = group_pushpop(&mut stmts);
            self.st.pushpop_groups += g;
            self.st.pushpop_lines_saved += sv;
            if self.nat.is_some() {
                self.st.native_inlined_args += native::inline_call_args(&mut stmts);
            }
            blocks.push(BlockInfo { start: b.start, stmts, exit, term, ninsns: n, has_call, eh_succs });
        }
        let landing_pads = cfg.landing_pads.iter().filter_map(|lp| idx.get(lp).copied()).collect();
        Ok(Graph { blocks, entry: idx[&cfg.entry], landing_pads })
    }

    /// Acabamento visual: `self->campo` ([`view`]). Reescreve as linhas da função (todas ou nada) e
    /// registra os campos usados (`via_view`); devolve o nome da struct da visão.
    fn apply_views(&mut self, lines: &mut [String], offsets: &mut Offsets) -> Option<String> {
        if !self.tcx.field_views {
            return None;
        }
        let si = self.selfi.as_ref()?;
        let ann = self.tcx.ann.as_ref()?;
        let class = &ann.classes[si.class];
        let names = &self.tcx.fields[si.class];
        let widths: BTreeMap<String, u32> = names
            .iter()
            .map(|(o, n)| {
                let w = class.fields.get(o).map(|f| f.width).unwrap_or(if n == "vptr" { 8 } else { 0 });
                (n.clone(), w)
            })
            .collect();
        if widths.contains_key("raw_") || !lines.iter().any(|l| l.contains("off::")) {
            return None;
        }
        let mut cand: Vec<String> = lines.to_vec();
        let Some(u) = view::rewrite(&mut cand, &widths) else {
            self.st.view_kept_off = 1;
            return None;
        };
        if u.fields.is_empty() {
            return None;
        }
        lines.clone_from_slice(&cand);
        let ns = self.tcx.ns[si.class].clone();
        let by_name: BTreeMap<&str, i64> = names.iter().map(|(o, n)| (n.as_str(), *o)).collect();
        let e = offsets.entry(ns.clone()).or_insert_with(|| (class.name.clone(), BTreeMap::new()));
        for f in &u.fields {
            let off = by_name[f.as_str()];
            let x = e.1.entry(f.clone()).or_insert(FieldUse { off, width: widths[f], via_off: false, via_view: false });
            x.via_view = true;
            if !f.starts_with("m_0x") {
                self.st.field_off_named += 1;
            } else {
                self.st.field_off_m0x += 1;
            }
        }
        self.st.view_fns = 1;
        self.st.view_reads = u.reads;
        self.st.view_writes = u.writes;
        self.st.view_addrs = u.addrs;
        Some(view::struct_name(&ns))
    }

    /// Campos ainda usados como `off::campo` (forma sem visão) → `namespace off = sc_off::<ns>`.
    fn collect_off(&mut self, toks: &[simplify::Tok], offsets: &mut Offsets) -> Result<Option<String>> {
        let Some(si) = self.selfi.as_ref() else { return Ok(None) };
        let ann = self.tcx.ann.as_ref().unwrap();
        let class = &ann.classes[si.class];
        let names: BTreeMap<&str, i64> = self.tcx.fields[si.class].iter().map(|(o, n)| (n.as_str(), *o)).collect();
        let ns = self.tcx.ns[si.class].clone();
        let mut any = false;
        for k in toks {
            if let simplify::Tok::Ident(n) = k
                && let Some(f) = n.strip_prefix("off::")
            {
                let Some(&o) = names.get(f) else { bail!("off::{f} sem campo") };
                let w = class.fields.get(&o).map(|x| x.width).unwrap_or(0);
                let e = offsets.entry(ns.clone()).or_insert_with(|| (class.name.clone(), BTreeMap::new()));
                e.1.entry(f.to_string()).or_insert(FieldUse { off: o, width: w, via_off: false, via_view: false }).via_off = true;
                any = true;
                if !f.starts_with("m_0x") {
                    self.st.field_off_named += 1;
                } else {
                    self.st.field_off_m0x += 1;
                }
            }
        }
        Ok(any.then_some(ns))
    }

    /// Acabamento visual: divisão inteira por constante (idioma mágico do clang) → `x / D`, só com
    /// identidade exata em todo o domínio ([`magic`]). Janela = instruções consecutivas do bloco,
    /// cada uma com exatamente a linha do idioma e flags mortas; operando com extensão provada pela
    /// última escrita no bloco. Auxiliares (bit de sinal, `mulhi`) mantêm o valor do original, salvo
    /// mortos pela liveness por partes do `--native-sig`.
    fn fold_magic(&mut self, per: &mut [(u64, Vec<String>)]) {
        if !self.tcx.magic_div || !per.iter().any(|(_, v)| v.iter().any(|l| l.contains("sc_imul_trunc<uint64_t>("))) {
            return;
        }
        let native = self.nat.is_some();
        let fac = std::cell::RefCell::new(iced_x86::InstructionInfoFactory::new());
        let single = |v: &[String]| -> Option<String> { if v.len() == 1 && !v[0].contains("//") { Some(v[0].clone()) } else { None } };
        let mut i = 0;
        while i < per.len() {
            let ok = |a: u64| self.cfg.flow[&a] == Flow::Next && self.em.emit_flags(a) == 0 && !self.em.jt_capture.contains_key(&a);
            let mut w: Vec<String> = Vec::new();
            for (a, v) in per.iter().skip(i).take(8) {
                match single(v) {
                    Some(l) if ok(*a) => w.push(l),
                    _ => break,
                }
            }
            if w.first().is_none_or(|l| !l.contains("sc_imul_trunc<uint64_t>(")) {
                i += 1;
                continue;
            }
            let prev = if i > 0 { single(&per[i - 1].1) } else { None };
            let cfg = self.cfg;
            let ext = |r: usize| -> Option<magic::Ext> {
                for (a, _) in per[..i].iter().rev() {
                    if matches!(cfg.flow[a], Flow::Call { .. } | Flow::CallIndirect) {
                        // `--native-sig`: callee-saved é local C++ que a chamada não toca (o próprio
                        // corpo nativo já depende disso); no --typed o registrador é o ctx: sem prova
                        if native && native::CALLER & native::bit(r) == 0 {
                            continue;
                        }
                        return None;
                    }
                    if let Some(e) = magic::write_ext(&mut fac.borrow_mut(), &cfg.insns[a], r) {
                        return e;
                    }
                }
                None
            };
            let name = |r: usize| if native { native::NAMES[r].to_string() } else { format!("ctx->{}", native::NAMES[r]) };
            let wr: Vec<&str> = w.iter().map(String::as_str).collect();
            let Some(f) = magic::match_window(&wr, prev.as_deref(), &ext, &name) else {
                i += 1;
                continue;
            };
            let last_a = per[i + f.len - 1].0;
            let lout = self.nat.as_ref().map(|p| p.lout_parts.get(&last_a).copied().unwrap_or(!0));
            let mut lines = Vec::new();
            for (r, l, result) in f.lines {
                let dead = lout.is_some_and(|lo| lo & (0xFu64 << (4 * r)) == 0);
                if dead && !result {
                    self.st.magic_aux_dead += 1;
                    continue;
                }
                lines.push(l);
            }
            per[i].1 = lines;
            for x in per.iter_mut().skip(i + 1).take(f.len - 1) {
                x.1.clear();
            }
            if f.rem {
                self.st.magic_urem += 1;
            } else if f.signed {
                self.st.magic_sdiv += 1;
            } else {
                self.st.magic_udiv += 1;
            }
            i += f.len;
        }
    }

    fn switch_term(&mut self, a: u64, idx: &BTreeMap<u64, usize>) -> Result<Term> {
        let jt = &self.prog.jump_tables[&a];
        let dests = self.cfg.switches[&a].clone();
        let mut prelude = Vec::new();
        let (sel, cases): (String, Vec<(u64, Dest)>) = match self.em.jt_sel.get(&a).copied().flatten() {
            Some(JtSelector::Reg(r)) => (format!("ctx->{}", InsnCx::gpr_field(r).unwrap()), dests.iter().enumerate().map(|(i, d)| (i as u64, *d)).collect()),
            Some(JtSelector::Captured { .. }) => (format!("jt_idx_{a:x}"), dests.iter().enumerate().map(|(i, d)| (i as u64, *d)).collect()),
            None => {
                let ins = &self.cfg.insns[&a];
                let mut cx = self.cx(ins, 0);
                let t = cx.rd(0, 8)?;
                let Some(t) = subst_ea(&cx.out, &t) else { bail!("jump table com temporários") };
                self.jt_tgt.insert(a);
                prelude.push(format!("jt_tgt_{a:x} = {t} - static_cast<uint64_t>(reinterpret_cast<uintptr_t>(ctx->image_base_host));"));
                let mut seen = BTreeMap::new();
                for (&t, d) in jt.targets.iter().zip(&dests) {
                    seen.entry(self.prog.image_offset(t)).or_insert(*d);
                }
                (format!("jt_tgt_{a:x}"), seen.into_iter().collect())
            }
        };
        let mut cs = Vec::with_capacity(cases.len());
        for (k, d) in cases {
            cs.push((k, self.dest_tgt(d, idx)?));
        }
        let sel = self.fin1(a, sel);
        let prelude = self.fin(a, prelude);
        let default = format!("sc_trap_invalid_switch(ctx, 0x{a:x}ull, {sel});");
        Ok(Term::Switch { prelude, sel, cases: cs, default })
    }
}

fn typed_cfg(prog: &Program, cfg: &FuncCfg, opts: &LiftOptions, tcx: &TypedCtx, native_mode: bool) -> Result<(LiftedFn, TypedStats, Offsets)> {
    let (em, has_setjmp) = lemit::setup_emitter(prog, cfg, opts)?;
    if has_setjmp {
        bail!("setjmp (D6)");
    }
    let mut t = TEm {
        em,
        prog,
        cfg,
        tcx,
        selfi: None,
        folded: BTreeSet::new(),
        pending: None,
        cc_fold: BTreeMap::new(),
        cc_pending: BTreeMap::new(),
        jt_tgt: BTreeSet::new(),
        st: TypedStats::default(),
        nat: None,
        leftover: 0,
    };
    if let Some(ann) = &tcx.ann
        && let Some(m) = ann.methods.get(&cfg.entry)
        && (m.kind == "certain" || m.kind == "inferred")
        && m.class < tcx.fields.len()
    {
        let reg = if m.sret { Register::RSI } else { Register::RDI };
        t.selfi = Some(SelfInfo { class: m.class, reg, this_at: annotate::this_regs(cfg, reg) });
    }
    if native_mode {
        let self_reg = t.selfi.as_ref().and_then(|s| native::idx(s.reg));
        let pnames = native::param_names(tcx.ann.as_deref(), cfg.entry, self_reg);
        let dflt = native::NativeGlobal::default();
        let glob = tcx.native.as_deref().unwrap_or(&dflt);
        let em = &t.em;
        let plan = native::plan(prog, cfg, &|a| em.emit_flags(a), glob, pnames)?;
        t.nat = Some(plan);
    }
    t.compute_folds();
    let graph = t.build_graph()?;
    let ast = structure::structure(&graph)?;
    let label = |b: usize| format!("L_{:x}", graph.blocks[b].start);
    let (mut lines, sst) = structure::Renderer::new(&graph, &label).render(&ast);
    t.st.st = sst;
    // Passo 5.3: snapshot D7 `sc_eh_rsp = ctx->rsp; ...` (7 statements numa linha) → `sc::EhSnap`
    let eh_save = lemit::EH_REGS.iter().map(|r| format!("sc_eh_{r} = ctx->{r};")).collect::<Vec<_>>().join(" ");
    let eh_restore = lemit::EH_REGS.iter().map(|r| format!("ctx->{r} = sc_eh_{r};")).collect::<Vec<_>>().join(" ");
    let mut eh_struct = false;
    for l in lines.iter_mut() {
        let t = l.trim_start();
        let rep = if t == eh_save {
            "sc_eh.save(ctx);"
        } else if t == eh_restore {
            "sc_eh.restore(ctx);"
        } else {
            continue;
        };
        let ind = l.len() - t.len();
        *l = format!("{}{rep}", " ".repeat(ind));
        eh_struct = true;
    }
    if eh_struct && lines.iter().any(|l| lemit::EH_REGS.iter().any(|r| l.contains(&format!("sc_eh_{r}")))) {
        bail!("snapshot D7 sc_eh_* fora do formato esperado");
    }
    if t.nat.is_some() {
        return native_finish(t, lines, eh_struct);
    }
    // Passo 5.3: `ctx->rax` → `rax` (referência `uint64_t &rax = ctx->rax;` declarada no topo)
    let mut regs: Vec<&'static str> = if tcx.alias_regs { alias_regs(&mut lines) } else { vec![] };
    let mut body = String::with_capacity(lines.iter().map(|l| l.len() + 1).sum());
    for l in &lines {
        body.push_str(l);
        body.push('\n');
    }

    // Declarações extras: alvos de jump table, offsets e `self` (só se usados).
    let mut extra = Vec::new();
    for s in &t.jt_tgt {
        extra.push(format!("uint64_t jt_tgt_{s:x} = 0; // alvo (offset de imagem) da jump table em 0x{s:x}"));
    }
    let mut offsets = Offsets::new();
    let view = t.apply_views(&mut lines, &mut offsets);
    if view.is_some() {
        body.clear();
        for l in &lines {
            body.push_str(l);
            body.push('\n');
        }
    }
    let toks = simplify::tokenize(&body);
    let uses_self = toks.iter().any(|k| matches!(k, simplify::Tok::Ident(n) if n == "self"));
    if let Some(ns) = t.collect_off(&toks, &mut offsets)? {
        extra.push(format!("namespace off = sc_off::{ns};"));
    }
    if let Some(si) = &t.selfi {
        let ann = tcx.ann.as_ref().unwrap();
        let class = &ann.classes[si.class];
        if uses_self {
            t.st.self_fns = 1;
            let f = InsnCx::gpr_field(si.reg).unwrap();
            match &view {
                Some(sn) => extra.push(format!("const {sn} self{{ctx->{f}}}; // this: {}*", comment(&class.name))),
                None => extra.push(format!("const uint64_t self = ctx->{f}; // this: {}*", comment(&class.name))),
            }
        }
    } else if uses_self {
        bail!("self sem this provado");
    }
    if tcx.alias_regs {
        for r in alias_regs(&mut extra) {
            if !regs.contains(&r) {
                regs.push(r);
            }
        }
        if !regs.is_empty() {
            let order: Vec<&str> = GPR64.iter().map(|r| InsnCx::gpr_field(*r).unwrap()).collect();
            regs.sort_by_key(|r| order.iter().position(|x| x == r));
            t.st.alias_fns = 1;
            t.st.alias_regs = regs.len();
            let d: Vec<String> = regs.iter().map(|r| format!("&{r} = ctx->{r}")).collect();
            extra.insert(0, format!("uint64_t {}; // registradores guest (aliases de ctx->)", d.join(", ")));
        }
    }
    let (mut code, entry_live) = lemit::render_fn(&t.em, false, &extra, &body)?;
    if eh_struct {
        let decl = format!("    uint64_t {}; // D7: snapshot do call site\n", lemit::EH_REGS.iter().map(|r| format!("sc_eh_{r} = 0")).collect::<Vec<_>>().join(", "));
        if !code.contains(&decl) {
            bail!("declaração do snapshot D7 fora do formato esperado");
        }
        code = code.replacen(&decl, "    sc::EhSnap sc_eh; // D7: snapshot do call site (rsp, rbp, rbx, r12-r15)\n", 1);
    }
    let s = &t.st;
    let mut head = String::new();
    let _ = writeln!(
        head,
        "// [5.2] --typed: {} if ({} else, {} early return), {} for, {} while, {} do-while, {} switch, {} goto | {} cmp/test + {} ucomis dobrados{} | campos: {} get, {} set",
        s.st.ifs,
        s.st.elses,
        s.st.early_returns,
        s.st.fors,
        s.st.whiles,
        s.st.do_whiles,
        s.st.switches,
        s.st.gotos,
        s.folded_int,
        s.folded_fp,
        if s.folded_setcc + s.folded_cmov > 0 { format!(" (+{} setcc, {} cmov)", s.folded_setcc, s.folded_cmov) } else { String::new() },
        s.field_get,
        s.field_set
    );
    if let Some(sig) = tcx.ann.as_ref().and_then(|a| a.sigs.get(&cfg.entry)) {
        let _ = writeln!(head, "// [5.1] assinatura: {}", comment(sig));
    }
    let code = head + &code;
    let st = t.st;
    let lifted = lemit::finish(t.em, code, entry_live);
    Ok((lifted, st, offsets))
}

/// Passo 5.2b: montagem da função nativa (`static`) + adaptador `extern "C" sc_fn_<hex>`.
fn native_finish(mut t: TEm, mut lines: Vec<String>, eh_struct: bool) -> Result<(LiftedFn, TypedStats, Offsets)> {
    use native::{NAMES, PARAM_ORDER, RSP, bit};
    if eh_struct {
        bail!("D7 (snapshot)");
    }
    let tcx = t.tcx;
    let cfg = t.cfg;
    let p = t.nat.take().unwrap();
    let gpr: Vec<&str> = NAMES.iter().copied().filter(|n| *n != "rsp").collect();
    t.st.native_ret_fwd += native::forward_returns(&mut lines);
    let removed = native::dse(&mut lines, &gpr);
    t.st.native_dse += removed.len();
    t.st.native_self_cmp += native::fold_self_compare(&mut lines);
    // `ctx->xmm[N]` → `xmmN` (referência ao mesmo campo do `CpuCtx`)
    let mut xmm = BTreeSet::new();
    for l in lines.iter_mut() {
        if !l.contains("ctx->xmm[") {
            continue;
        }
        let (code, cmt) = match l.find("//") {
            Some(k) => l.split_at(k),
            None => (l.as_str(), ""),
        };
        let mut o = String::with_capacity(code.len());
        let mut rest = code;
        while let Some(k) = rest.find("ctx->xmm[") {
            let after = &rest[k + 9..];
            let n: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !n.is_empty() && after[n.len()..].starts_with(']') {
                o.push_str(&rest[..k]);
                o.push_str(&format!("xmm{n}"));
                xmm.insert(n.parse::<u32>().unwrap_or(0));
                rest = &after[n.len() + 1..];
            } else {
                o.push_str(&rest[..k + 9]);
                rest = after;
            }
        }
        o.push_str(rest);
        o.push_str(cmt);
        *l = o;
    }
    let mut offsets = Offsets::new();
    // `self->campo`: o parâmetro `self` vira `pThis` e `self` a visão (`const ScView_<ns> self{pThis};`)
    let pthis_taken = lines.iter().any(|l| simplify::tokenize(l).iter().any(|k| matches!(k, simplify::Tok::Ident(x) if x == "pThis")))
        || p.pnames.values().any(|n| n == "pThis");
    let view = if pthis_taken { None } else { t.apply_views(&mut lines, &mut offsets) };
    let mut body = String::with_capacity(lines.iter().map(|l| l.len() + 1).sum());
    for l in &lines {
        body.push_str(l);
        body.push('\n');
    }
    let toks = simplify::tokenize(&body);
    let has = |n: &str| toks.iter().any(|k| matches!(k, simplify::Tok::Ident(x) if x == n));
    // N1: guarda explícita (tail call `musttail` nunca dentro de corpo nativo → fica no --typed)
    if let Some(bad) = native::forbidden_in_native(&lines) {
        bail!("sobrou {bad} no corpo nativo");
    }
    if has("rsp") || (p.fp && has("rbp")) {
        bail!("sobrou rsp/rbp no corpo nativo");
    }
    let self_reg = t.selfi.as_ref().and_then(|s| native::idx(s.reg));
    if has("self") && self_reg.is_none() {
        bail!("self sem this provado");
    }
    let need_init_set = (p.mixed | t.leftover) & p.live_entry;
    let mut params: Vec<(usize, String)> = Vec::new();
    let mut zero: Vec<&str> = Vec::new();
    let mut init: Vec<String> = Vec::new();
    for &r in PARAM_ORDER.iter() {
        let n = NAMES[r];
        let local_used = has(n);
        let live = p.live_entry & bit(r) != 0;
        match p.pnames.get(&r) {
            Some(pn) => {
                let need_init = live && local_used && need_init_set & bit(r) != 0;
                if has(pn) || need_init {
                    params.push((r, pn.clone()));
                }
                if local_used {
                    if need_init {
                        init.push(format!("uint64_t {n} = {pn}; // {n} começa com o valor do parâmetro"));
                        t.st.native_mixed += 1;
                    } else {
                        zero.push(n);
                    }
                }
            }
            None => {
                if local_used {
                    if live {
                        params.push((r, n.to_string()));
                    } else {
                        zero.push(n);
                    }
                }
            }
        }
    }
    if has("rbp") && !params.iter().any(|x| x.0 == native::RBP) && !zero.contains(&"rbp") {
        zero.push("rbp");
    }
    let _ = RSP;
    // Declarações: jump tables, offsets, xmm, locais.
    let mut extra = Vec::new();
    for s in &t.jt_tgt {
        extra.push(format!("uint64_t jt_tgt_{s:x} = 0; // alvo (offset de imagem) da jump table em 0x{s:x}"));
    }
    if let Some(ns) = t.collect_off(&toks, &mut offsets)? {
        extra.push(format!("namespace off = sc_off::{ns};"));
    }
    if let Some(si) = &t.selfi {
        let ann = tcx.ann.as_ref().unwrap();
        let class = &ann.classes[si.class];
        if has("self") {
            t.st.self_fns = 1;
            if let Some(sn) = &view {
                extra.push(format!("const {sn} self{{pThis}}; // this: {}*", comment(&class.name)));
            }
        }
    }
    for n in &xmm {
        extra.push(format!("ScXmm &xmm{n} = ctx->xmm[{n}];"));
    }
    if !zero.is_empty() {
        let d: Vec<String> = zero.iter().map(|r| format!("{r} = 0")).collect();
        extra.push(format!("uint64_t {}; // registradores guest como locais C++", d.join(", ")));
    }
    extra.extend(init);
    let (code, entry_live) = lemit::render_fn(&t.em, false, &extra, &body)?;
    let sym = fn_symbol(cfg.entry);
    let sig_old = format!("extern \"C\" void {sym}(CpuCtx *ctx) {{\n");
    let Some(k) = code.find(&sig_old) else { bail!("assinatura clássica fora do formato") };
    let after = &code[k + sig_old.len()..];
    let uses_ctx = simplify::tokenize(after).iter().any(|x| matches!(x, simplify::Tok::Ident(n) if n == "ctx"));
    let name = tcx.native.as_ref().and_then(|g| g.names.get(&cfg.entry).cloned()).unwrap_or_else(|| format!("fn_{:x}", cfg.entry));
    let (ret_ty, ret_mask) = native::ret_ty(&p);
    let uses_sp = simplify::tokenize(after).iter().any(|x| matches!(x, simplify::Tok::Ident(n) if n == "sp"));
    let mut ps: Vec<String> = Vec::new();
    let mut args: Vec<String> = Vec::new();
    if uses_ctx {
        ps.push("CpuCtx *ctx".into());
        args.push("ctx".into());
    }
    if uses_sp {
        ps.push("uint64_t sp".into());
        args.push("sp".into());
    }
    for (r, n) in &params {
        let n = if view.is_some() && n == "self" { "pThis" } else { n.as_str() };
        ps.push(format!("uint64_t {n}"));
        args.push(format!("ctx->{}", NAMES[*r]));
    }
    let sig_new = format!("static {ret_ty} {name}({}) {{\n", ps.join(", "));
    let mut out = String::with_capacity(code.len() + 256);
    out.push_str(&code[..k]);
    // Passo 5.4b: renomeio alfa dos locais/parâmetros de registrador (só a função `static`; o
    // adaptador abaixo continua lendo `ctx->reg`).
    let mut local_note = String::new();
    match tcx.local_renames.as_ref().and_then(|lr| lr.by_fn.get(&cfg.entry)) {
        Some(map) => {
            let (txt, ap) = local_renames::apply(&format!("{sig_new}{after}"), map);
            out.push_str(&txt);
            if !ap.renamed.is_empty() {
                t.st.local_fns = 1;
                t.st.local_vars = ap.renamed.len();
                let r: Vec<String> = ap.renamed.iter().map(|(a, b)| format!("{a}→{b}")).collect();
                local_note = format!("// [5.4b] locais nomeados (metadata/local_renames.toml): {}\n", r.join(", "));
            }
            t.st.local_refused = ap.refused.len();
        }
        None => {
            out.push_str(&sig_new);
            out.push_str(after);
        }
    }
    // adaptador de borda (mesmo símbolo do clássico)
    let call = format!("{name}({})", args.join(", "));
    let _ = writeln!(out, "extern \"C\" void {sym}(CpuCtx *ctx) {{");
    let d = if p.has_calls { p.depth } else { 0 };
    if uses_sp {
        out.push_str("    const uint64_t sp = ctx->rsp; // rsp da entrada (frame: sp - K; endereço de retorno em sp)\n");
    }
    if d != 0 {
        let _ = writeln!(out, "    ctx->rsp -= 0x{d:x}; // frame do original (prólogo eliminado): os chamados veem o mesmo rsp");
    }
    if p.returns_rax && ret_mask != !0 {
        let keep = !ret_mask;
        if ret_ty == "uint64_t" {
            let _ = writeln!(out, "    ctx->rax = (ctx->rax & 0x{keep:x}ull) | ({call} & 0x{ret_mask:x}ull); // demais bits de rax: os da entrada");
        } else {
            let _ = writeln!(out, "    ctx->rax = (ctx->rax & ~0x{ret_mask:X}ull) | {call}; // demais bits de rax: os da entrada");
        }
    } else if p.returns_rax {
        let _ = writeln!(out, "    ctx->rax = {call};");
    } else {
        let _ = writeln!(out, "    {call};");
    }
    if d != 0 {
        let _ = writeln!(out, "    ctx->rsp += 0x{:x}; // frame + ret", d + 8);
    } else {
        out.push_str("    ctx->rsp += 8; // ret\n");
    }
    out.push_str("}\n");

    // estatísticas
    let s = &mut t.st;
    if p.has_calls {
        s.native_calls = 1;
    } else if uses_ctx {
        s.native_leaf_ctx = 1;
    } else {
        s.native_leaf_noctx = 1;
    }
    s.native_void = usize::from(!p.returns_rax);
    s.native_params = params.len();
    s.native_named_params = params.iter().filter(|(r, n)| n != NAMES[*r]).count();
    let rets = cfg.flow.iter().filter(|(a, f)| matches!(f, Flow::Ret) && p.frame_ops.contains(a)).count();
    s.native_frame_ops = p.frame_ops.len() - rets;
    s.native_pushpop = p.pushes + p.pop_restore.len() + p.pop_junk.len();
    let synced: native::Regs = p.ret_sync.values().fold(0, |a, x| a | x);
    s.native_ret_extra = usize::from(synced != 0);
    s.native_lines = out.lines().count();
    s.native_frame_mem = usize::from(uses_sp);
    s.native_ret_narrow = usize::from(p.returns_rax && ret_mask != !0);
    let kind = if p.has_calls {
        format!("com chamadas (frame 0x{d:x} no adaptador)")
    } else if uses_ctx {
        "folha (CpuCtx só para imagem/xmm/flags)".to_string()
    } else {
        "folha sem CpuCtx".to_string()
    };
    let mut head = String::new();
    let _ = writeln!(
        head,
        "// [5.2b] --native-sig: {kind} | {} parâmetro(s) | prólogo/epílogo eliminados: {} instruções ({} push/pop) | retorno: {}{}",
        params.len(),
        s.native_frame_ops,
        s.native_pushpop,
        if p.returns_rax { if ret_mask == !0 { "rax".to_string() } else { format!("{ret_ty} em rax (resto preservado)") } } else { "void".to_string() },
        if synced != 0 { format!(" + ctx->{}", native::names_of(synced)) } else { String::new() }
    );
    let _ = writeln!(
        head,
        "// [5.2] --typed: {} if ({} else, {} early return), {} for, {} while, {} do-while, {} switch, {} goto | {} cmp/test + {} ucomis dobrados{} | campos: {} get, {} set",
        s.st.ifs,
        s.st.elses,
        s.st.early_returns,
        s.st.fors,
        s.st.whiles,
        s.st.do_whiles,
        s.st.switches,
        s.st.gotos,
        s.folded_int,
        s.folded_fp,
        if s.folded_setcc + s.folded_cmov > 0 { format!(" (+{} setcc, {} cmov)", s.folded_setcc, s.folded_cmov) } else { String::new() },
        s.field_get,
        s.field_set
    );
    if let Some(sig) = tcx.ann.as_ref().and_then(|a| a.sigs.get(&cfg.entry)) {
        let _ = writeln!(head, "// [5.1] assinatura: {}", comment(sig));
    }
    head.push_str(&local_note);
    let code = head + &out;
    let st = t.st;
    let lifted = lemit::finish(t.em, code, entry_live);
    Ok((lifted, st, offsets))
}

/// Bloco de `namespace sc_off::<ns> { constexpr uint32_t campo = 0x..; }` de um arquivo.
pub fn render_offsets(o: &mut String, offs: &Offsets) {
    let with_off: Vec<_> = offs.iter().filter(|(_, (_, f))| f.values().any(|u| u.via_off)).collect();
    if !with_off.is_empty() {
        o.push_str("// Offsets de campos por classe (classes.json + metadata/renames.toml), so os usados neste arquivo.\n");
        for (ns, (class, fields)) in with_off {
            let _ = writeln!(o, "namespace sc_off::{ns} {{ // {}", comment(class));
            let mut by_off: Vec<(&i64, &String)> = fields.iter().filter(|(_, u)| u.via_off).map(|(n, u)| (&u.off, n)).collect();
            by_off.sort();
            for (off, n) in by_off {
                let _ = writeln!(o, "    constexpr uint32_t {n} = 0x{off:x};");
            }
            o.push_str("}\n");
        }
        o.push('\n');
    }
    let with_view: Vec<_> = offs.iter().filter(|(_, (_, f))| f.values().any(|u| u.via_view)).collect();
    if !with_view.is_empty() {
        o.push_str("// Visoes de objeto por classe (self->campo: mesma carga/armazenamento TSO de field_get/field_set), so os campos usados neste arquivo.\n");
        o.push_str("namespace {\n");
        for (ns, (class, fields)) in with_view {
            let f: BTreeMap<String, (i64, u32)> = fields.iter().filter(|(_, u)| u.via_view).map(|(n, u)| (n.clone(), (u.off, u.width))).collect();
            view::render_struct(o, ns, class, &f);
        }
        o.push_str("} // namespace\n\n");
    }
}

/// Chave de agregação de um motivo de fallback (endereços → `#`, truncado).
pub fn reason_key(why: &str) -> String {
    let mut o = String::new();
    let mut it = why.chars().peekable();
    while let Some(c) = it.next() {
        if c == '0' && it.peek() == Some(&'x') {
            it.next();
            while it.peek().is_some_and(|x| x.is_ascii_hexdigit()) {
                it.next();
            }
            o.push('#');
        } else if c.is_ascii_digit() {
            while it.peek().is_some_and(|x| x.is_ascii_digit()) {
                it.next();
            }
            o.push('N');
        } else {
            o.push(c);
        }
    }
    let o = o.lines().next().unwrap_or("").to_string();
    o.chars().take(90).collect()
}

/// Une os offsets de várias funções.
pub fn merge_offsets(dst: &mut Offsets, src: &Offsets) {
    for (ns, (class, f)) in src {
        let e = dst.entry(ns.clone()).or_insert_with(|| (class.clone(), BTreeMap::new()));
        for (n, u) in f {
            let x = e.1.entry(n.clone()).or_insert(*u);
            x.via_off |= u.via_off;
            x.via_view |= u.via_view;
        }
    }
}
