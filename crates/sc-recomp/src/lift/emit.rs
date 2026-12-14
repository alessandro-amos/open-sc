//! Emissão de C++20 por função (D2/D4/D5/D6) e por instrução isolada (harness da Etapa 3).
//!
//! Função levantada:
//! ```text
//! extern "C" void sc_fn_<hex>(CpuCtx *ctx) {
//!     [[maybe_unused]] bool cf = false, ...;   // flags vivas em fronteira de bloco: locais
//!     { // 0x...: instrução
//!         ...
//!     }
//! L_<hex>:
//!     ...
//! }
//! ```
//! - `call` direto: `sc_push64(ctx, sc_img(ctx, next_off)); sc_fn_<hex>(ctx);` (stub de import:
//!   `sc_dispatch(ctx, sc_img(ctx, synth_off))`); indireto: alvo lido antes do push, depois
//!   `sc_dispatch(ctx, alvo)`.
//! - `ret`: `ctx->rsp += 8; return;` (D6).
//! - tail call: `[[clang::musttail]] return sc_fn_<hex>(ctx);` ou
//!   `[[clang::musttail]] return sc_dispatch_resolve(ctx, alvo)(ctx);` (mesma assinatura
//!   `void(CpuCtx*)` dos dois lados).
//! - jump table: `switch (idx) { case 0: goto L_...; ... default: sc_trap_invalid_switch(...); }`.
//! - exceções (D7): `call` coberto por call site com landing pad → snapshot de
//!   `rsp`/`rbp`/`rbx`/`r12`–`r15` em locais `sc_eh_*` (antes do push do endereço de retorno) e
//!   `try { push; call } catch (const ScGuestExceptionHandle &sc_ex) { seleção pela cadeia de
//!   action (tabela `sc_eh_<fn>_<action>`); restaura; rax = &e; rdx = seletor; goto L_<lp>; }`.
//!   Sem landing pad, a exceção C++ simplesmente atravessa o frame.
//! - `setjmp`/`longjmp` (D6): `call _setjmp` → `setjmp` host inline no frame da função (tabela
//!   lateral `sc_setjmp_prepare`); `call/jmp _longjmp` → `sc_longjmp_exec` (noreturn). Funções com
//!   `setjmp` declaram `sc_eh_*` como `volatile` e não capturam índice de jump table em local.

use super::cfg::{self, Dest, Flow, FuncCfg};
use super::eh::{EhFilter, FuncEh};
use super::liveness::{self, ALL, Flags};
use super::operands::{InsnCx, UNSUPPORTED, format_insn};
use super::program::{Program, SlotTarget};
use super::stack_safety::{self, StackSafety};
use super::{ops_int, ops_mmx, ops_sse, ops_x87};
use anyhow::{Result, bail};
use iced_x86::{FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

#[derive(Debug, Clone, Copy)]
pub struct LiftOptions {
    /// Grava em `ctx->rflags` todas as flags definidas por cada instrução (harness por instrução
    /// da Etapa 3); sem liveness. Em função inteira, sincroniza `ctx->rflags` nas saídas e em
    /// volta de cada `call`.
    pub emit_all_defined_flags: bool,
    /// Relaxação segura de pilha (D5). Desligada → todo acesso TSO.
    pub stack_relax: bool,
    /// Instrução não suportada vira `sc_trap_unsupported(...)` em vez de erro.
    pub allow_unsupported: bool,
    /// Fase 5 (Passo 5.1): antes de cada `call` indireto não-import, emite
    /// `#ifdef SC_TRACE_VCALL` + `sc_trace_vcall[_vptr](ctx, site, ...)` (`sc_vptr_trace.h`).
    /// Só texto atrás de `#ifdef`: sem `-DSC_TRACE_VCALL` o código compilado é o mesmo.
    pub trace_vcall: bool,
}

impl Default for LiftOptions {
    fn default() -> Self {
        LiftOptions { emit_all_defined_flags: false, stack_relax: true, allow_unsupported: false, trace_vcall: false }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LiftedFn {
    pub addr: u64,
    pub symbol: String,
    pub name: String,
    /// Definição C++ completa.
    pub code: String,
    /// Funções guest chamadas/tail-chamadas diretamente (para `--transitive` e declarações).
    pub callees: BTreeSet<u64>,
    pub insns: usize,
    pub blocks: usize,
    pub safety: StackSafety,
    pub entry_live: Flags,
    /// Instruções emitidas como `sc_trap_unsupported` (só com `allow_unsupported`).
    pub unsupported: Vec<String>,
    /// D7: `call` envolvidos em `try`/`catch` (call site com landing pad).
    pub eh_calls: usize,
    /// D6: sites de `setjmp`/`longjmp` intrínsecos.
    pub setjmp_sites: usize,
    pub longjmp_sites: usize,
    /// Fase 5: `call` indiretos instrumentados (`trace_vcall`).
    pub vcall_traces: usize,
}

pub fn fn_symbol(addr: u64) -> String {
    crate::emit::fn_symbol(addr)
}

/// Imports `setjmp` (intrínseco inline, D6).
pub const SETJMP_IMPORTS: &[&str] = &["_setjmp", "__setjmp", "_sigsetjmp"];
/// Imports `longjmp` (intrínseco `sc_longjmp_exec`, D6).
pub const LONGJMP_IMPORTS: &[&str] = &["_longjmp", "__longjmp", "_siglongjmp"];

/// Registradores do snapshot de exceção (D7), na ordem de `sc_eh_*`.
pub(crate) const EH_REGS: [&str; 7] = ["rsp", "rbp", "rbx", "r12", "r13", "r14", "r15"];

pub(crate) fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_graphic() || c == ' ' { c } else { '?' }).collect()
}

fn flags_store() -> &'static str {
    "ctx->rflags = sc_flags_merge(ctx->rflags, sc_flags_pack(cf, pf, af, zf, sf, of));"
}
fn flags_load_lines() -> Vec<String> {
    liveness::FLAG_NAMES.iter().map(|(_, n, c)| format!("{n} = (ctx->rflags & {c}) != 0;")).collect()
}

/// Emite a semântica de dados (sem desvio) de uma instrução; `Ok(false)` = não suportada.
pub(crate) fn emit_data(cx: &mut InsnCx) -> Result<()> {
    if ops_int::emit(cx)? {
        return Ok(());
    }
    if ops_mmx::emit(cx)? {
        return Ok(());
    }
    if ops_x87::emit(cx)? {
        return Ok(());
    }
    if ops_sse::emit(cx)? {
        return Ok(());
    }
    bail!("{UNSUPPORTED} mnemônico {:?}: {:?} ({})", cx.ins.mnemonic(), cx.ins.code(), cx.text())
}

/// Seletor do `switch` de uma jump table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JtSelector {
    /// `jmp [T + idx*8]`: o índice está no registrador no próprio `jmp`.
    Reg(Register),
    /// `movsxd r, [base + idx*4]` (ou `mov r, [T + idx*8]`) no bloco do `jmp`, com o alvo fluindo
    /// por `add`/`mov` até o registrador do `jmp`: o índice é capturado num local C++
    /// (`jt_idx_<site>`) imediatamente antes da carga (a carga costuma sobrescrevê-lo).
    Captured { load: u64, idx: Register },
}

fn writes_reg(fac: &mut InstructionInfoFactory, ins: &Instruction, r: Register) -> bool {
    fac.info(ins).used_registers().iter().any(|u| {
        u.register().full_register() == r
            && matches!(u.access(), OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite)
    })
}

/// Reconhece o índice de uma jump table para emitir `switch (idx)`; `None` → o `switch` é feito
/// sobre o alvo calculado pelo próprio código guest (offset de imagem).
pub fn jump_table_selector(cfg: &FuncCfg, site: u64, absolute: bool) -> Option<JtSelector> {
    let jmp = cfg.insns.get(&site)?;
    let mut fac = InstructionInfoFactory::new();
    if jmp.op_kind(0) == OpKind::Memory {
        let idx = jmp.memory_index();
        return (idx != Register::None && idx.size() == 8 && jmp.memory_index_scale() == 8 && jmp.memory_base() == Register::None)
            .then_some(JtSelector::Reg(idx));
    }
    if jmp.op_kind(0) != OpKind::Register || jmp.op0_register().size() != 8 {
        return None;
    }
    let block = cfg.block_of(site)?;
    let pos = block.insns.iter().position(|&a| a == site)?;
    let scale = if absolute { 8 } else { 4 };
    // Registradores que contribuem para o alvo do jmp.
    let mut set: Vec<Register> = vec![jmp.op0_register()];
    for k in (0..pos).rev() {
        let a = block.insns[k];
        let ins = &cfg.insns[&a];
        let m = ins.mnemonic();
        let dest = (ins.op_count() >= 1 && ins.op_kind(0) == OpKind::Register).then(|| ins.op0_register().full_register());
        let in_set = dest.is_some_and(|d| set.contains(&d));
        let is_load = matches!(m, Mnemonic::Movsxd | Mnemonic::Mov)
            && ins.op_count() == 2
            && ins.op_kind(1) == OpKind::Memory
            && ins.memory_index() != Register::None
            && ins.memory_index().size() == 8
            && ins.memory_index_scale() == scale
            && ins.memory_size().size() == if absolute { 8 } else { 4 };
        if in_set && is_load {
            let base = ins.memory_base();
            let base_ok = absolute || (base != Register::None && set.contains(&base.full_register()));
            return base_ok.then_some(JtSelector::Captured { load: a, idx: ins.memory_index() });
        }
        if in_set {
            let d = dest.unwrap();
            match m {
                Mnemonic::Add if ins.op_kind(1) == OpKind::Register => {
                    let r = ins.op1_register().full_register();
                    if !set.contains(&r) {
                        set.push(r);
                    }
                }
                Mnemonic::Mov if ins.op_kind(1) == OpKind::Register && ins.op1_register().size() == 8 => {
                    set.retain(|x| *x != d);
                    set.push(ins.op1_register().full_register());
                }
                _ => return None,
            }
            continue;
        }
        if set.iter().any(|&r| writes_reg(&mut fac, ins, r)) {
            return None;
        }
    }
    None
}

pub(crate) struct FnEmitter<'a> {
    pub(crate) prog: &'a Program,
    pub(crate) cfg: &'a FuncCfg,
    pub(crate) opts: LiftOptions,
    pub(crate) safety: StackSafety,
    pub(crate) live: liveness::Liveness,
    pub(crate) labels: BTreeSet<u64>,
    pub(crate) callees: BTreeSet<u64>,
    pub(crate) flags_used: Flags,
    pub(crate) unsupported: Vec<String>,
    /// site → seletor do switch; carga da tabela → (site, índice) para capturar o índice.
    pub(crate) jt_sel: BTreeMap<u64, Option<JtSelector>>,
    pub(crate) jt_capture: BTreeMap<u64, (u64, Register)>,
    /// LSDA da função (D7) e cadeias de action efetivamente usadas por algum `call` em `try`.
    pub(crate) eh: Option<&'a FuncEh>,
    pub(crate) eh_actions: BTreeSet<u64>,
    pub(crate) eh_wrapped: usize,
    /// Sites de `call _setjmp` (D6) e de `longjmp` intrínseco.
    pub(crate) setjmp_sites: usize,
    pub(crate) longjmp_sites: usize,
    /// `call` indiretos com linha de trace de `vptr` (`trace_vcall`).
    pub(crate) vcall_traces: usize,
}

/// Símbolo do import de um slot de `call/jmp [rip+slot]`.
pub(crate) fn slot_import<'p>(prog: &'p Program, ins: &Instruction) -> Option<&'p str> {
    if ins.op_kind(0) == OpKind::Memory
        && ins.is_ip_rel_memory_operand()
        && let Some(SlotTarget::Import(id)) = prog.slots.get(&ins.ip_rel_memory_address())
    {
        return prog.import(*id).map(|i| i.symbol.as_str());
    }
    None
}

/// A função chama `setjmp` (call direto via stub)?
pub fn calls_setjmp(prog: &Program, cfg: &FuncCfg) -> bool {
    cfg.flow.values().any(|f| match f {
        Flow::Call { target: Dest::Stub(s), .. } => prog.stub_import_symbol(*s).is_some_and(|n| SETJMP_IMPORTS.contains(&n)),
        _ => false,
    })
}

pub(crate) fn longjmp_line() -> String {
    "sc_longjmp_exec(ctx, ctx->rdi, static_cast<int32_t>(static_cast<uint32_t>(ctx->rsi)));".into()
}

/// Linha de trace de `vptr` (Fase 5, Passo 5.1) de um `call` indireto, ou `None` se o alvo é um
/// slot de import (`call [rip+slot]`) — não é chamada virtual.
/// - `call [reg + disp]` (base GPR ≠ `rsp`, sem índice): o `vptr` é o próprio `reg` (carregado de
///   `[obj]`), lido sem tocar memória → `sc_trace_vcall_vptr(ctx, site, ctx->reg)`;
/// - demais (`call reg`, `call [mem]` com índice, RIP-relativo local): receptor `this` em `rdi` →
///   `sc_trace_vcall(ctx, site)` (lê `[rdi]` com validação no runtime).
pub fn trace_vcall_line(prog: &Program, ins: &Instruction) -> Option<String> {
    let site = ins.ip();
    if ins.op_kind(0) == OpKind::Memory {
        if ins.is_ip_rel_memory_operand() {
            if prog.slots.contains_key(&ins.ip_rel_memory_address()) {
                return None;
            }
            return Some(format!("sc_trace_vcall(ctx, 0x{site:x}ull);"));
        }
        let b = ins.memory_base();
        if b != Register::None && b.size() == 8 && b.full_register() != Register::RSP && ins.memory_index() == Register::None
            && let Some(f) = InsnCx::gpr_field(b)
        {
            return Some(format!("sc_trace_vcall_vptr(ctx, 0x{site:x}ull, ctx->{f});"));
        }
    }
    Some(format!("sc_trace_vcall(ctx, 0x{site:x}ull);"))
}

/// Nome C++ da tabela da cadeia de action `action` da função `func`.
fn eh_chain_name(func: u64, action: u64) -> String {
    format!("sc_eh_{func:x}_a{action:x}")
}

impl<'a> FnEmitter<'a> {
    pub(crate) fn emit_flags(&self, a: u64) -> Flags {
        if self.opts.emit_all_defined_flags {
            liveness::insn_flags(&self.cfg.insns[&a]).modified
        } else {
            self.live.emit(self.cfg, a)
        }
    }

    fn sync_before_exit_call(&self, cx: &mut InsnCx) {
        if self.opts.emit_all_defined_flags {
            cx.line(flags_store());
        }
    }

    fn sync_before_exit(&self, out: &mut Vec<String>) {
        if self.opts.emit_all_defined_flags {
            out.push(flags_store().into());
        }
    }

    /// Expressão do endereço (host) de um stub resolvido, ou None se for função local.
    pub(crate) fn stub_target(&self, stub: u64) -> Result<StubCall> {
        let Some(s) = self.prog.stubs.get(&stub) else { bail!("stub {stub:#x} desconhecido") };
        Ok(match s.target {
            Some(SlotTarget::Import(id)) => {
                let imp = self.prog.import(id).unwrap();
                let off = imp.synth_offset.unwrap();
                StubCall::Addr(format!("sc_img(ctx, 0x{off:x}ull) /* {} */", sanitize(&imp.symbol)))
            }
            Some(SlotTarget::Local(f)) => StubCall::Func(f),
            None => StubCall::Addr(format!("sc_load64(sc_img(ctx, 0x{:x}ull))", self.prog.image_offset(s.slot))),
        })
    }

    pub(crate) fn tail_to(&mut self, d: Dest, out: &mut Vec<String>) -> Result<()> {
        match d {
            Dest::Local(t) => {
                self.labels.insert(t);
                out.push(format!("goto L_{t:x};"));
            }
            Dest::Func(f) => {
                self.callees.insert(f);
                self.sync_before_exit(out);
                out.push(format!("[[clang::musttail]] return {}(ctx);", fn_symbol(f)));
            }
            Dest::Stub(s) => {
                self.sync_before_exit(out);
                if let Some(sym) = self.prog.stub_import_symbol(s) {
                    if LONGJMP_IMPORTS.contains(&sym) {
                        self.longjmp_sites += 1;
                        out.push(longjmp_line());
                        return Ok(());
                    }
                    if SETJMP_IMPORTS.contains(&sym) {
                        bail!("tail call para {sym} (setjmp precisa do frame do chamador, D6)");
                    }
                }
                match self.stub_target(s)? {
                    StubCall::Func(f) => {
                        self.callees.insert(f);
                        out.push(format!("[[clang::musttail]] return {}(ctx);", fn_symbol(f)));
                    }
                    StubCall::Addr(e) => out.push(format!("[[clang::musttail]] return sc_dispatch_resolve(ctx, {e})(ctx);")),
                }
            }
        }
        Ok(())
    }

    /// Valor de 64 bits do operando 0 de um call/jmp indireto (com resolução estática de slot
    /// de import em `__got`/`__la_symbol_ptr`).
    pub(crate) fn indirect_target(&mut self, cx: &mut InsnCx) -> Result<String> {
        let ins = cx.ins;
        if ins.op_kind(0) == OpKind::Memory
            && ins.is_ip_rel_memory_operand()
            && let Some(SlotTarget::Import(id)) = self.prog.slots.get(&ins.ip_rel_memory_address())
        {
            let imp = self.prog.import(*id).unwrap();
            return Ok(format!("sc_img(ctx, 0x{:x}ull) /* {} */", imp.synth_offset.unwrap(), sanitize(&imp.symbol)));
        }
        cx.rd(0, 8)
    }

    /// Envolve `body` (push do endereço de retorno + chamada) no `try`/`catch` do call site de
    /// `a`, se houver landing pad (D7).
    pub(crate) fn wrap_eh(&mut self, a: u64, body: Vec<String>) -> Vec<String> {
        let Some(e) = self.cfg.eh_calls.get(&a).copied() else { return body };
        self.eh_wrapped += 1;
        self.labels.insert(e.landing_pad);
        let mut v = Vec::new();
        v.push(EH_REGS.iter().map(|r| format!("sc_eh_{r} = ctx->{r};")).collect::<Vec<_>>().join(" "));
        v.push("try {".into());
        v.extend(body.into_iter().map(|l| format!("    {l}")));
        v.push("} catch (const ScGuestExceptionHandle &sc_ex) {".into());
        let chain = if e.action == 0 { None } else { self.eh.and_then(|f| f.chains.get(&e.action)) };
        match chain {
            Some(c) => {
                self.eh_actions.insert(e.action);
                v.push("    int32_t sc_sel = 0;".into());
                v.push(format!(
                    "    if (!sc_eh_select(sc_ex, {}, {}u, ctx->image_base_host, &sc_sel)) throw;",
                    eh_chain_name(self.cfg.entry, e.action),
                    c.len()
                ));
            }
            None => v.push("    // cleanup puro (action 0): sempre entra no landing pad com seletor 0".into()),
        }
        v.push(format!("    {}", EH_REGS.iter().map(|r| format!("ctx->{r} = sc_eh_{r};")).collect::<Vec<_>>().join(" ")));
        v.push("    ctx->rax = sc_ex.control_ptr();".into());
        if chain.is_some() {
            v.push("    ctx->rdx = static_cast<uint64_t>(static_cast<int64_t>(sc_sel));".into());
        } else {
            v.push("    ctx->rdx = 0;".into());
        }
        v.push(format!("    goto L_{:x};", e.landing_pad));
        v.push("}".into());
        v
    }

    fn push_ret(&self, cx: &InsnCx, out: &mut Vec<String>) {
        let next = self.prog.image_offset(cx.ins.next_ip());
        let stack = if self.safety.relax_rsp() && self.opts.stack_relax { "_stack" } else { "" };
        out.push(format!("sc_push64{stack}(ctx, sc_img(ctx, 0x{next:x}ull));"));
    }

    fn emit_insn(&mut self, a: u64, out: &mut String, next_block: Option<u64>, last_in_block: bool) -> Result<()> {
        let ins = self.cfg.insns[&a];
        let relax_rsp = self.opts.stack_relax && self.safety.relax_rsp();
        let relax_rbp = self.opts.stack_relax && self.safety.relax_rbp();
        let mut cx = InsnCx::new(self.prog, &ins, self.emit_flags(a), relax_rsp, relax_rbp);
        let mut body: Vec<String> = Vec::new();
        let flow = self.cfg.flow[&a].clone();
        if let Some(&(site, idx)) = self.jt_capture.get(&a) {
            cx.line(format!("jt_idx_{site:x} = ctx->{};", InsnCx::gpr_field(idx).unwrap()));
        }
        let res: Result<()> = (|| {
            match &flow {
                Flow::Next => emit_data(&mut cx)?,
                Flow::Jcc { cc, target } => {
                    let c = cx.cond(*cc)?;
                    let mut t = Vec::new();
                    self.tail_to(*target, &mut t)?;
                    if t.len() == 1 && matches!(target, Dest::Local(_)) {
                        cx.line(format!("if ({c}) {}", t[0]));
                    } else {
                        cx.line(format!("if ({c}) {{"));
                        for l in t {
                            cx.line(format!("    {l}"));
                        }
                        cx.line("}");
                    }
                }
                Flow::Jmp { target } => {
                    let mut t = Vec::new();
                    self.tail_to(*target, &mut t)?;
                    t.into_iter().for_each(|l| cx.line(l));
                }
                Flow::Call { target, returns } => {
                    let sym = match target {
                        Dest::Stub(s) => self.prog.stub_import_symbol(*s),
                        _ => None,
                    };
                    if sym.is_some_and(|n| SETJMP_IMPORTS.contains(&n)) {
                        // D6: setjmp host no próprio frame; ctx->rsp não muda (nada é empurrado).
                        self.setjmp_sites += 1;
                        let mut v = Vec::new();
                        if self.opts.emit_all_defined_flags {
                            v.push(flags_store().to_string());
                        }
                        v.push(format!("ScJmpEntry *const sc_je = sc_setjmp_prepare(ctx, ctx->rdi); // {}", sym.unwrap()));
                        v.push("if (setjmp(sc_je->host_buf) == 0) {".into());
                        v.push("    ctx->rax = 0;".into());
                        v.push("} else {".into());
                        v.push("    sc_setjmp_landed(ctx, sc_je);".into());
                        v.push("}".into());
                        if self.opts.emit_all_defined_flags {
                            v.extend(flags_load_lines());
                        }
                        v.into_iter().for_each(|l| cx.line(l));
                        return Ok(());
                    }
                    if sym.is_some_and(|n| LONGJMP_IMPORTS.contains(&n)) {
                        self.longjmp_sites += 1;
                        self.sync_before_exit_call(&mut cx);
                        cx.line(longjmp_line());
                        return Ok(());
                    }
                    let mut v = Vec::new();
                    if self.opts.emit_all_defined_flags {
                        v.push(flags_store().to_string());
                    }
                    let mut call = Vec::new();
                    self.push_ret(&cx, &mut call);
                    match target {
                        Dest::Func(f) => {
                            self.callees.insert(*f);
                            call.push(format!("{}(ctx);", fn_symbol(*f)));
                        }
                        Dest::Stub(s) => match self.stub_target(*s)? {
                            StubCall::Func(f) => {
                                self.callees.insert(f);
                                call.push(format!("{}(ctx);", fn_symbol(f)));
                            }
                            StubCall::Addr(e) => call.push(format!("sc_dispatch(ctx, {e});")),
                        },
                        Dest::Local(_) => bail!("call local"),
                    }
                    v.extend(self.wrap_eh(a, call));
                    if self.opts.emit_all_defined_flags {
                        v.extend(flags_load_lines());
                    }
                    if !returns {
                        v.push(format!("sc_trap_noreturn(ctx, {});", cx.guest()));
                    }
                    v.into_iter().for_each(|l| cx.line(l));
                }
                Flow::CallIndirect => {
                    if slot_import(self.prog, &ins).is_some_and(|n| LONGJMP_IMPORTS.contains(&n)) {
                        self.longjmp_sites += 1;
                        self.sync_before_exit_call(&mut cx);
                        cx.line(longjmp_line());
                        return Ok(());
                    }
                    if slot_import(self.prog, &ins).is_some_and(|n| SETJMP_IMPORTS.contains(&n)) {
                        bail!("call [slot de setjmp] em {a:#x}: só call direto via stub é intrínseco (D6)");
                    }
                    let t = self.indirect_target(&mut cx)?;
                    cx.line(format!("const uint64_t target = {t};"));
                    if self.opts.trace_vcall
                        && let Some(l) = trace_vcall_line(self.prog, &ins)
                    {
                        self.vcall_traces += 1;
                        cx.line("#ifdef SC_TRACE_VCALL");
                        cx.line(l);
                        cx.line("#endif");
                    }
                    let mut v = Vec::new();
                    if self.opts.emit_all_defined_flags {
                        v.push(flags_store().to_string());
                    }
                    let mut call = Vec::new();
                    self.push_ret(&cx, &mut call);
                    call.push("sc_dispatch(ctx, target);".into());
                    v.extend(self.wrap_eh(a, call));
                    if self.opts.emit_all_defined_flags {
                        v.extend(flags_load_lines());
                    }
                    v.into_iter().for_each(|l| cx.line(l));
                }
                Flow::JmpIndirect => {
                    if slot_import(self.prog, &ins).is_some_and(|n| LONGJMP_IMPORTS.contains(&n)) {
                        self.longjmp_sites += 1;
                        self.sync_before_exit_call(&mut cx);
                        cx.line(longjmp_line());
                        return Ok(());
                    }
                    let t = self.indirect_target(&mut cx)?;
                    cx.line(format!("const uint64_t target = {t};"));
                    let mut v = Vec::new();
                    self.sync_before_exit(&mut v);
                    v.push("[[clang::musttail]] return sc_dispatch_resolve(ctx, target)(ctx);".into());
                    v.into_iter().for_each(|l| cx.line(l));
                }
                Flow::Switch => {
                    let jt = &self.prog.jump_tables[&a];
                    let dests = self.cfg.switches[&a].clone();
                    let g = cx.guest();
                    let (sel, cases): (String, Vec<(u64, Dest)>) = match self.jt_sel.get(&a).copied().flatten() {
                        Some(JtSelector::Reg(r)) => (
                            format!("ctx->{}", InsnCx::gpr_field(r).unwrap()),
                            dests.iter().enumerate().map(|(i, d)| (i as u64, *d)).collect(),
                        ),
                        Some(JtSelector::Captured { .. }) => {
                            (format!("jt_idx_{a:x}"), dests.iter().enumerate().map(|(i, d)| (i as u64, *d)).collect())
                        }
                        None => {
                            // Sem índice reconhecível: seleciona pelo alvo calculado pelo próprio código guest.
                            let t = cx.rd(0, 8)?;
                            cx.line(format!(
                                "const uint64_t target = {t} - static_cast<uint64_t>(reinterpret_cast<uintptr_t>(ctx->image_base_host));"
                            ));
                            let mut seen = BTreeMap::new();
                            for (&t, d) in jt.targets.iter().zip(&dests) {
                                seen.entry(self.prog.image_offset(t)).or_insert(*d);
                            }
                            ("target".to_string(), seen.into_iter().collect())
                        }
                    };
                    cx.line(format!("switch ({sel}) {{ // jump table em 0x{:x}, {} entradas", jt.table, jt.entries));
                    for (k, d) in cases {
                        let mut t = Vec::new();
                        self.tail_to(d, &mut t)?;
                        if t.len() == 1 && matches!(d, Dest::Local(_)) {
                            cx.line(format!("case 0x{k:x}: {}", t[0]));
                        } else {
                            cx.line(format!("case 0x{k:x}: {{"));
                            for l in t {
                                cx.line(format!("    {l}"));
                            }
                            cx.line("}");
                        }
                    }
                    cx.line(format!("default: sc_trap_invalid_switch(ctx, {g}, {sel});"));
                    cx.line("}");
                }
                Flow::Ret => {
                    let extra = if ins.op_count() == 1 { ins.immediate(0) as u16 as u64 } else { 0 };
                    let mut v = Vec::new();
                    self.sync_before_exit(&mut v);
                    v.push(format!("ctx->rsp += {};", 8 + extra));
                    v.push("return;".into());
                    v.into_iter().for_each(|l| cx.line(l));
                }
                Flow::Trap => {
                    let g = cx.guest();
                    match ins.mnemonic() {
                        Mnemonic::Ud2 => cx.line(format!("sc_trap_ud2(ctx, {g});")),
                        Mnemonic::Int3 => cx.line(format!("sc_trap_int3(ctx, {g});")),
                        _ => bail!("{UNSUPPORTED} armadilha {:?} ({})", ins.code(), cx.text()),
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = res {
            let msg = e.to_string();
            if self.opts.allow_unsupported && msg.starts_with(UNSUPPORTED) {
                self.unsupported.push(format!("0x{a:x}: {}", format_insn(&ins)));
                cx = InsnCx::new(self.prog, &ins, 0, false, false);
                cx.line(format!("sc_trap_unsupported(ctx, 0x{a:x}ull, {});", crate::emit::c_string(&format_insn(&ins))));
            } else {
                bail!("função {:#x}, instrução {a:#x} ({}): {msg}", self.cfg.entry, format_insn(&ins));
            }
        }
        self.flags_used |= cx.flags_read | cx.flags_written;
        body.append(&mut cx.out);

        let _ = writeln!(out, "    {{ // 0x{a:x}: {}", sanitize(&format_insn(&ins)));
        for l in body {
            let _ = writeln!(out, "        {l}");
        }
        out.push_str("    }\n");

        // Fallthrough no fim do bloco.
        if last_in_block
            && let Some(d) = self.cfg.fall.get(&a).copied()
            && !matches!(flow, Flow::Trap)
        {
            match d {
                Dest::Local(n) if next_block == Some(n) => {}
                _ => {
                    let mut t = Vec::new();
                    self.tail_to(d, &mut t)?;
                    for l in t {
                        let _ = writeln!(out, "    {l}");
                    }
                }
            }
        }
        Ok(())
    }
}

pub(crate) enum StubCall {
    Func(u64),
    Addr(String),
}

/// Levanta a função que começa em `addr`.
pub fn lift_function(prog: &Program, addr: u64, opts: &LiftOptions) -> Result<LiftedFn> {
    let cfg = cfg::build(prog, addr)?;
    lift_cfg(prog, &cfg, opts)
}

pub fn lift_cfg(prog: &Program, cfg: &FuncCfg, opts: &LiftOptions) -> Result<LiftedFn> {
    let (mut em, has_setjmp) = setup_emitter(prog, cfg, opts)?;
    let mut blocks_code: Vec<(u64, String)> = Vec::new();
    for (bi, b) in cfg.blocks.iter().enumerate() {
        let next_block = cfg.blocks.get(bi + 1).map(|x| x.start);
        let mut s = String::new();
        for (k, &a) in b.insns.iter().enumerate() {
            em.emit_insn(a, &mut s, next_block, k + 1 == b.insns.len())?;
        }
        blocks_code.push((b.start, s));
    }
    let mut body = String::new();
    for (start, s) in &blocks_code {
        if em.labels.contains(start) {
            let _ = writeln!(body, "L_{start:x}:");
        }
        body.push_str(s);
    }
    let (code, entry_live) = render_fn(&em, has_setjmp, &[], &body)?;
    Ok(finish(em, code, entry_live))
}

/// Prepara o emissor da função (D5 pilha segura, D2 liveness, D6 `setjmp`, D4 seletores de
/// jump table). Devolve também se a função chama `setjmp`.
pub(crate) fn setup_emitter<'a>(prog: &'a Program, cfg: &'a FuncCfg, opts: &LiftOptions) -> Result<(FnEmitter<'a>, bool)> {
    let addr = cfg.entry;
    let safety = if opts.stack_relax { stack_safety::analyze(cfg) } else { StackSafety::none() };
    let live = if opts.emit_all_defined_flags { liveness::Liveness::default() } else { liveness::analyze(cfg) };
    let mut em = FnEmitter {
        prog,
        cfg,
        opts: *opts,
        safety,
        live,
        labels: BTreeSet::new(),
        callees: BTreeSet::new(),
        flags_used: 0,
        unsupported: Vec::new(),
        jt_sel: BTreeMap::new(),
        jt_capture: BTreeMap::new(),
        eh: prog.eh.get(&addr),
        eh_actions: BTreeSet::new(),
        eh_wrapped: 0,
        setjmp_sites: 0,
        longjmp_sites: 0,
        vcall_traces: 0,
    };
    // D6: em função com setjmp nenhum estado guest atravessa o setjmp em local C++ não-volatile.
    // Flags: o `call` mata todas (liveness), então nenhuma está viva no setjmp; índice de jump
    // table: não é capturado em local (switch pelo alvo calculado); `sc_eh_*`: volatile.
    let has_setjmp = calls_setjmp(prog, cfg);
    if has_setjmp {
        for (&a, f) in &cfg.flow {
            let is_setjmp = matches!(f, Flow::Call { target: Dest::Stub(s), .. }
                if prog.stub_import_symbol(*s).is_some_and(|n| SETJMP_IMPORTS.contains(&n)));
            if is_setjmp && !opts.emit_all_defined_flags && em.live.live_out.get(&a).copied().unwrap_or(0) != 0 {
                bail!("função {addr:#x}: flag lida depois do setjmp em {a:#x} sem ser redefinida (D6)");
            }
        }
    }
    for (&site, f) in &cfg.flow {
        if *f == Flow::Switch {
            let mut sel = jump_table_selector(cfg, site, prog.jump_tables[&site].absolute);
            if has_setjmp && matches!(sel, Some(JtSelector::Captured { .. })) {
                sel = None;
            }
            if let Some(JtSelector::Captured { load, idx }) = sel {
                em.jt_capture.insert(load, (site, idx));
            }
            em.jt_sel.insert(site, sel);
        }
    }
    Ok((em, has_setjmp))
}

/// Texto completo da função: comentários (nome, D5, D2, D7 + tabelas de action, D6), assinatura,
/// declarações locais (snapshot D7, índices de jump table, flags) + `extra_decls` (modo `--typed`)
/// e `body` (rótulos e instruções já formatados). Devolve também as flags vivas na entrada.
pub(crate) fn render_fn(em: &FnEmitter, has_setjmp: bool, extra_decls: &[String], body: &str) -> Result<(String, Flags)> {
    let prog = em.prog;
    let cfg = em.cfg;
    let opts = &em.opts;
    let safety = &em.safety;
    let addr = cfg.entry;
    let entry_live = if opts.emit_all_defined_flags { ALL } else { em.live.entry_live(cfg) };
    let flags_decl = if opts.emit_all_defined_flags { ALL } else { em.flags_used | entry_live };

    let symbol = fn_symbol(addr);
    let name = prog.func_name(addr).to_string();
    let mut code = String::new();
    let relax = |b: bool| if b { "pilha segura" } else { "TSO" };
    let _ = writeln!(
        code,
        "// {} (guest 0x{addr:x}) — {} instruções, {} blocos",
        if name.is_empty() { "?".into() } else { sanitize(&name) },
        cfg.insns.len(),
        cfg.blocks.len()
    );
    let _ = writeln!(
        code,
        "// D5: [rsp] {} | [rbp] {} | frame pointer {}{} | {}",
        relax(opts.stack_relax && safety.relax_rsp()),
        relax(opts.stack_relax && safety.relax_rbp()),
        if safety.fp_proven { "provado" } else { "não provado" },
        safety.fp_reason.as_ref().map(|r| format!(" ({})", sanitize(r))).unwrap_or_default(),
        match &safety.escape_reason {
            Some(r) => format!("frame escapa: {}", sanitize(r)),
            None => "frame não escapa".into(),
        }
    );
    let _ = writeln!(
        code,
        "// D2: flags {} | vivas na entrada: {}",
        if opts.emit_all_defined_flags { "todas definidas → ctx->rflags" } else { "por liveness" },
        liveness::names(entry_live)
    );
    if let Some(fe) = em.eh {
        let _ = writeln!(
            code,
            "// D7: LSDA em 0x{:x} | {} call sites, {} landing pads | {} calls em try",
            fe.lsda,
            fe.call_sites.len(),
            cfg.landing_pads.len(),
            em.eh_wrapped
        );
        for &act in &em.eh_actions {
            let chain = &fe.chains[&act];
            let mut items = Vec::new();
            for (k, f) in chain.iter().enumerate() {
                items.push(match f {
                    EhFilter::Catch { filter, type_info } => {
                        let off = if *type_info == 0 { 0 } else { type_info.wrapping_sub(prog.image_base) };
                        format!("{{{filter}, 0u, 0x{off:x}ull, nullptr}}")
                    }
                    EhFilter::Cleanup => "{0, 0u, 0x0ull, nullptr}".into(),
                    EhFilter::Spec { filter, types } => {
                        if types.is_empty() {
                            format!("{{{filter}, 0u, 0x0ull, nullptr}}")
                        } else {
                            let name = format!("{}_s{k}", eh_chain_name(addr, act));
                            let list: Vec<String> = types
                                .iter()
                                .map(|t| format!("0x{:x}ull", if *t == 0 { 0 } else { t.wrapping_sub(prog.image_base) }))
                                .collect();
                            let _ = writeln!(code, "static const uint64_t {name}[] = {{{}}};", list.join(", "));
                            format!("{{{filter}, {}u, 0x0ull, {name}}}", types.len())
                        }
                    }
                });
            }
            let _ = writeln!(code, "static const ScEhFilter {}[] = {{{}}};", eh_chain_name(addr, act), items.join(", "));
        }
    } else if prog.funcs.get(&addr).is_some_and(|f| f.has_lsda) {
        bail!("função {addr:#x}: has_lsda em symbols.sqlite, mas sem LSDA decodificada");
    }
    if has_setjmp || em.longjmp_sites > 0 {
        let _ = writeln!(code, "// D6: {} setjmp intrínseco(s), {} longjmp intrínseco(s)", em.setjmp_sites, em.longjmp_sites);
    }
    let _ = writeln!(code, "extern \"C\" void {symbol}(CpuCtx *ctx) {{");
    if em.eh_wrapped > 0 {
        let vol = if has_setjmp { "volatile " } else { "" };
        let decl: Vec<String> = EH_REGS.iter().map(|r| format!("sc_eh_{r} = 0")).collect();
        let _ = writeln!(code, "    {vol}uint64_t {}; // D7: snapshot do call site", decl.join(", "));
    }
    for &(site, _) in em.jt_capture.values() {
        let _ = writeln!(code, "    uint64_t jt_idx_{site:x} = 0; // índice da jump table em 0x{site:x}");
    }
    for (b, n, c) in liveness::FLAG_NAMES {
        if flags_decl & b == 0 {
            continue;
        }
        if entry_live & b != 0 {
            let _ = writeln!(code, "    [[maybe_unused]] bool {n} = (ctx->rflags & {c}) != 0;");
        } else {
            let _ = writeln!(code, "    [[maybe_unused]] bool {n} = false;");
        }
    }
    for l in extra_decls {
        let _ = writeln!(code, "    {l}");
    }
    code.push_str(body);
    code.push_str("}\n");
    Ok((code, entry_live))
}

/// [`LiftedFn`] a partir do emissor e do texto final.
pub(crate) fn finish(em: FnEmitter, code: String, entry_live: Flags) -> LiftedFn {
    let addr = em.cfg.entry;
    LiftedFn {
        addr,
        symbol: fn_symbol(addr),
        name: em.prog.func_name(addr).to_string(),
        code,
        callees: em.callees,
        insns: em.cfg.insns.len(),
        blocks: em.cfg.blocks.len(),
        safety: em.safety,
        entry_live,
        unsupported: em.unsupported,
        eh_calls: em.eh_wrapped,
        setjmp_sites: em.setjmp_sites,
        longjmp_sites: em.longjmp_sites,
        vcall_traces: em.vcall_traces,
    }
}

/// Levanta uma instrução isolada (modo `emit_all_defined_flags`, sem relaxação de pilha) como
/// `extern "C" void <symbol>(CpuCtx*)`: flags definidas gravadas em `ctx->rflags` e `ctx->rip` =
/// endereço host da próxima instrução (ou do alvo, em desvios; `call` empurra o retorno e põe o
/// alvo em `rip` sem chamar).
pub fn lift_isolated(prog: &Program, ins: &Instruction, symbol: &str) -> Result<LiftedFn> {
    let mut cx = InsnCx::new(prog, ins, liveness::insn_flags(ins).modified, false, false);
    let off = |a: u64| prog.image_offset(a);
    let next = off(ins.next_ip());
    let mut rip = format!("ctx->rip = sc_img(ctx, 0x{next:x}ull);");
    match ins.flow_control() {
        FlowControl::Next => emit_data(&mut cx)?,
        FlowControl::ConditionalBranch => {
            if !ins.is_jcc_short_or_near() {
                bail!("{UNSUPPORTED} desvio condicional {:?} ({})", ins.code(), cx.text());
            }
            let c = cx.cond(ins.condition_code())?;
            rip = format!("ctx->rip = {c} ? sc_img(ctx, 0x{:x}ull) : sc_img(ctx, 0x{next:x}ull);", off(ins.near_branch_target()));
        }
        FlowControl::UnconditionalBranch => {
            rip = format!("ctx->rip = sc_img(ctx, 0x{:x}ull);", off(ins.near_branch_target()));
        }
        FlowControl::IndirectBranch => {
            let t = cx.rd(0, 8)?;
            cx.line(format!("const uint64_t target = {t};"));
            rip = "ctx->rip = target;".into();
        }
        FlowControl::Call => {
            cx.line(format!("sc_push64(ctx, sc_img(ctx, 0x{next:x}ull));"));
            rip = format!("ctx->rip = sc_img(ctx, 0x{:x}ull);", off(ins.near_branch_target()));
        }
        FlowControl::IndirectCall => {
            let t = cx.rd(0, 8)?;
            cx.line(format!("const uint64_t target = {t};"));
            cx.line(format!("sc_push64(ctx, sc_img(ctx, 0x{next:x}ull));"));
            rip = "ctx->rip = target;".into();
        }
        FlowControl::Return => {
            cx.line("const uint64_t target = sc_pop64(ctx);");
            if ins.op_count() == 1 {
                cx.line(format!("ctx->rsp += {};", ins.immediate(0) as u16));
            }
            rip = "ctx->rip = target;".into();
        }
        FlowControl::Exception if ins.mnemonic() == Mnemonic::Ud2 => {
            cx.line(format!("sc_trap_ud2(ctx, {});", cx.guest()));
        }
        FlowControl::Interrupt if ins.mnemonic() == Mnemonic::Int3 => {
            cx.line(format!("sc_trap_int3(ctx, {});", cx.guest()));
        }
        _ => bail!("{UNSUPPORTED} controle {:?} ({})", ins.code(), cx.text()),
    }
    let mut code = String::new();
    let _ = writeln!(code, "// guest 0x{:x}: {} [{:?}]", ins.ip(), sanitize(&format_insn(ins)), ins.code());
    let _ = writeln!(code, "extern \"C\" void {symbol}(CpuCtx *ctx) {{");
    for (_, n, c) in liveness::FLAG_NAMES {
        let _ = writeln!(code, "    [[maybe_unused]] bool {n} = (ctx->rflags & {c}) != 0;");
    }
    code.push_str("    {\n");
    for l in &cx.out {
        let _ = writeln!(code, "        {l}");
    }
    let _ = writeln!(code, "        {rip}");
    code.push_str("    }\n");
    let _ = writeln!(code, "    {}", flags_store());
    code.push_str("}\n");
    Ok(LiftedFn { addr: ins.ip(), symbol: symbol.to_string(), code, insns: 1, blocks: 1, entry_live: ALL, ..Default::default() })
}

/// Tabela auxiliar da unidade (`sc-recomp lift --table <nome>`), para registrar no dispatch (D4)
/// as funções levantadas sem depender do esqueleto da Fase 1:
/// ```text
/// extern "C" const ScLiftedFnEntry <nome>[] = { {offset_de_imagem, sc_fn_<hex>, "símbolo"}, ... };
/// extern "C" const uint32_t <nome>_count = N;
/// ```
/// Em ordem de endereço (D1). `nome` precisa ser identificador C.
pub fn render_table(fns: &[LiftedFn], name: &str, image_base: u64) -> Result<String> {
    let ident = !name.is_empty()
        && !name.as_bytes()[0].is_ascii_digit()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !ident {
        bail!("--table {name:?}: não é identificador C");
    }
    let mut sorted: Vec<&LiftedFn> = fns.iter().collect();
    sorted.sort_by_key(|f| (f.addr, f.symbol.clone()));
    sorted.dedup_by_key(|f| f.addr);
    let mut o = String::new();
    let _ = writeln!(o, "// Tabela auxiliar (--table {name}): {} funções levantadas nesta unidade.", sorted.len());
    let _ = writeln!(o, "extern \"C\" const ScLiftedFnEntry {name}[];");
    let _ = writeln!(o, "extern \"C\" const uint32_t {name}_count;");
    let _ = writeln!(o, "extern \"C\" const ScLiftedFnEntry {name}[] = {{");
    for f in &sorted {
        let _ = writeln!(
            o,
            "    {{0x{:x}ull, {}, {}}},",
            f.addr.wrapping_sub(image_base),
            f.symbol,
            crate::emit::c_string(&f.name)
        );
    }
    o.push_str("};\n");
    let _ = writeln!(o, "extern \"C\" const uint32_t {name}_count = {};", sorted.len());
    Ok(o)
}

/// Unidade de tradução: banner, `#include "sc_lift_rt.h"`, declarações de todos os
/// `sc_fn_<hex>` referenciados e as definições em ordem de endereço.
pub fn render_unit(fns: &[LiftedFn], what: &str) -> String {
    let mut o = String::new();
    o.push_str("// Gerado por `sc-recomp lift` (Fase 2) a partir de SimCitysub + symbols.sqlite + fixups.bin.\n");
    o.push_str("// NAO EDITAR. Compilar com: -std=c++20 -O3 -fno-strict-aliasing -fwrapv -ffp-contract=off\n");
    o.push_str("//   (-DSC_TSO=0|1, padrão 1; nunca -ffast-math), -Wall -Wextra -Wpedantic -Werror.\n");
    let _ = writeln!(o, "// {}", sanitize(what));
    o.push_str("#include \"sc_lift_rt.h\"\n\n");
    let mut decl: BTreeSet<String> = BTreeSet::new();
    let defined: BTreeSet<&str> = fns.iter().map(|f| f.symbol.as_str()).collect();
    for f in fns {
        for &c in &f.callees {
            decl.insert(fn_symbol(c));
        }
    }
    let mut sorted: Vec<&LiftedFn> = fns.iter().collect();
    sorted.sort_by_key(|f| (f.addr, f.symbol.clone()));
    for f in &sorted {
        decl.insert(f.symbol.clone());
    }
    for d in &decl {
        let tag = if defined.contains(d.as_str()) { "" } else { " // definida fora desta unidade" };
        let _ = writeln!(o, "extern \"C\" void {d}(CpuCtx *ctx);{tag}");
    }
    o.push('\n');
    for f in sorted {
        o.push_str(&f.code);
        o.push('\n');
    }
    o
}
