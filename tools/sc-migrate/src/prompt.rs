//! Montagem dos prompts (enxutos e factuais) e das requisições no formato da Message Batches API.

use crate::extract::{LiftedFile, LiftedFn};
use crate::factual::{Annotations, Classes};
use crate::models::ModelInfo;
use crate::schema::{custom_id, json_schema, Mode};
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::path::Path;

pub const SYSTEM_COMMON: &str = "\
You are assisting a deterministic static recompilation of the 2013 SimCity Mac binary (x86-64 Mach-O, \
EA/Maxis C++). Each function was lifted 1:1 from x86-64 into C++20 by a tool: guest registers live in \
`CpuCtx *ctx` (ctx->rax, ctx->rdi, ctx->xmm0, ...), guest memory is accessed only through runtime helpers \
(sc_load8/16/32/64, sc_store8/16/32/64, sc_img(ctx, off) = image address), each original instruction is a \
block whose comment shows the x86 instruction. Arguments follow the SysV x86-64 ABI (rdi, rsi, rdx, rcx, r8, \
r9; xmm0-7), `this` is rdi. \
You are given only facts: the demangled signature, the class layout extracted from the binary (when \
available), vtable-slot/FNV-hash annotations, and the lifted code. Never invent facts that are not supported \
by this input; when unsure, omit. EA/Maxis naming style: members `m` + Hungarian prefix (mp pointer, mb bool, \
mn count/int, mf float, ms string), constants `k` + CamelCase. Reply with a single JSON object matching the \
requested schema and nothing else (no prose, no markdown fences).";

pub const SYSTEM_COMMANDS: &str = "\
Task mode: haiku-commands. Output ONLY deterministic, structured commands; never rewrite logic. \
- `renames`: rename a class member. `from` is the current member name exactly as in the layout/header \
(unnamed members are `m_0x<hex offset>` such as `m_0x60` in generated headers; `field_60` is accepted as the same \
member), `scope` is the fully qualified class (`GB::cEcoGameEffect`), `to` is the new identifier. Only for members \
this function actually accesses. \
- `const_names`: name an integer literal that appears in this function's code with a clear meaning; \
`value` as written (hex `0x7` or decimal), `scope` the class it belongs to. \
- `field_types`: set the type of a member at `offset` (hex) in `class`, e.g. `GB::cEcoGame*`, only when the code \
proves it (pointer passed as `this` to a known method, vtable of a known class, constructor parameter type). \
Keep the size: pointers replace 8-byte fields only. \
- `local_renames`: rename named locals/parameters of `function`; leave empty for raw lifted code. \
- `evidence`: one short factual phrase each (e.g. `store of rsi (cEcoGameDescription*) at [rdi+0x18] in ctor`). \
- `notes`: at most two sentences, Portuguese. \
- `addr`: the function address in hex, as given. Empty arrays are a correct answer.";

pub const SYSTEM_MIGRATE: &str = "\
Task mode: migrate-cpp. Produce clean, readable C++20 that has exactly the same observable behavior as the \
lifted function, for `src/manual/`. Requirements: \
- Define `extern \"C\" void sc_fn_<addr>(CpuCtx *ctx)` (same name as the lifted function): read SysV arguments \
from ctx, call your clean implementation, write the return value to ctx->rax / ctx->xmm0 exactly as the \
original, and emulate `ret` with `ctx->rsp += 8;`. Callee-saved registers (rbx, rbp, r12-r15) must hold their \
entry values on return. \
- Guest memory only through `sc_load*`/`sc_store*` (or memcpy on guest addresses); compute image addresses with \
`sc_img(ctx, off)`. Use the factual class layout offsets; do not assume host struct layout. \
- Calls to other guest functions keep the lifted calling sequence (set ctx registers, `sc_push64_stack(ctx, \
<return address>)`, call `sc_fn_<target>(ctx)`); indirect calls keep their dispatch helper. Keep exception \
behavior (try/catch blocks and landing pads) equivalent. \
- No undefined behavior: unsigned arithmetic, masked shifts, no strict-aliasing violations, no floating-point \
contraction changes. Must compile with `clang++ -std=c++20 -O2 -Wall -Wextra -Werror -fno-strict-aliasing -fwrapv \
-ffp-contract=off` including `sc_runtime.h` and `sc_lift_rt.h`. \
- Compile hygiene (hard rules, the file is compiled alone with -Werror): (1) ALWAYS declare every guest function \
you call with `extern \"C\" void sc_fn_<hex>(CpuCtx *ctx);` right after the #include lines; (2) do NOT declare \
unused variables such as `saved_rbp`/`saved_rbx`: save a callee-saved register only if your code really overwrites \
it in ctx, and restore it before returning; every local variable, parameter and static helper you write must be \
used; (3) never `goto` across the initialization of a local variable (declare locals before the first goto or use \
structured control flow); (4) use only runtime helpers that already appear in the lifted code or are listed above \
(sc_load*/sc_store*/sc_img/sc_push64_stack/sc_pop64_stack/sc_call_guest and the sc_* helpers used in the lifted \
body) and never invent new helper names; for float<->bits use std::memcpy or std::bit_cast. \
- `field_names`: names you used for members (class, hex offset, name, C++ type). `const_names`: named literals. \
- `notes`: at most three sentences, Portuguese, listing any doubt. `addr`: the function address in hex.";

pub fn system_prompt(mode: Mode) -> String {
    let m = match mode {
        Mode::HaikuCommands => SYSTEM_COMMANDS,
        Mode::MigrateCpp => SYSTEM_MIGRATE,
    };
    format!("{SYSTEM_COMMON}\n\n{m}")
}

pub struct FactualCtx<'a> {
    pub classes: Option<&'a Classes>,
    pub annotations: Option<&'a Annotations>,
    pub headers_dir: Option<&'a Path>,
    /// Envia a listagem x86 (dos comentários do levantado) em vez do C++ levantado: mesmos fatos,
    /// ~5–10× menos tokens. Pensado para `haiku-commands` em massa.
    pub asm_only: bool,
}

/// Listagem x86 de uma função levantada: cabeçalho `//` + uma linha `0x…: instr` por bloco +
/// rótulos `L_…:`. Determinística; descarta só a tradução C++ (redundante com a instrução).
pub fn asm_listing(code: &str) -> String {
    use regex::Regex;
    use std::sync::OnceLock;
    static INSN: OnceLock<Regex> = OnceLock::new();
    static LABEL: OnceLock<Regex> = OnceLock::new();
    let insn = INSN.get_or_init(|| Regex::new(r"^\s*\{ // (0x[0-9a-f]+: .*)$").unwrap());
    let label = LABEL.get_or_init(|| Regex::new(r"^(L_[0-9a-f]+):\s*$").unwrap());
    let mut out = String::new();
    let mut in_header = true;
    for l in code.lines() {
        if in_header {
            if l.starts_with("//") {
                out.push_str(l);
                out.push('\n');
                continue;
            }
            in_header = false;
        }
        if let Some(c) = insn.captures(l) {
            out.push_str("  ");
            out.push_str(&c[1]);
            out.push('\n');
        } else if let Some(c) = label.captures(l) {
            out.push_str(&c[1]);
            out.push_str(":\n");
        }
    }
    out
}

/// Mensagem do usuário para uma função: metadados, layout, anotações, chamadas diretas, código.
pub fn user_prompt(f: &LiftedFn, file: &LiftedFile, recomp_path: &str, ctx: &FactualCtx) -> String {
    let mut p = String::new();
    let _ = writeln!(p, "## Function");
    let _ = writeln!(p, "- address: 0x{:x}", f.addr);
    let _ = writeln!(p, "- size: 0x{:x} bytes", f.size);
    let _ = writeln!(p, "- symbol: {}", f.symbol);
    let _ = writeln!(p, "- demangled: {}", f.demangled);
    if let Some(m) = &file.module {
        let _ = writeln!(p, "- module: {m}");
    }
    let _ = writeln!(p, "- lifted file: {recomp_path}");
    if let Some(o) = &f.owner {
        let _ = writeln!(p, "- owner class/namespace: {o}");
    }

    let _ = writeln!(p, "\n## Factual class layout");
    if ctx.asm_only {
        compact_layout(&mut p, f, ctx);
    } else {
        full_layout(&mut p, f, ctx);
    }
    annotations_and_code(&mut p, f, file, ctx);
    p
}

/// Deslocamentos `[reg+0x..]` / `[reg]` usados pela função (listagem x86).
pub fn displacements(asm: &str) -> std::collections::BTreeSet<u64> {
    use regex::Regex;
    use std::sync::OnceLock;
    static D: OnceLock<Regex> = OnceLock::new();
    static Z: OnceLock<Regex> = OnceLock::new();
    let d = D.get_or_init(|| Regex::new(r"\[[a-z0-9]+(?:\s*\+\s*[a-z0-9]+\*\d)?\s*\+\s*0x([0-9a-f]+)\]").unwrap());
    let z = Z.get_or_init(|| Regex::new(r"\[[a-z][a-z0-9]*\]").unwrap());
    let mut out: std::collections::BTreeSet<u64> = d.captures_iter(asm).filter_map(|c| u64::from_str_radix(&c[1], 16).ok()).collect();
    if z.is_match(asm) {
        out.insert(0);
    }
    out
}

/// Layout enxuto (modo --asm-only): só membros cujo offset a função usa como deslocamento.
fn compact_layout(p: &mut String, f: &LiftedFn, ctx: &FactualCtx) {
    use regex::Regex;
    let offs = displacements(&asm_listing(&f.code));
    let Some(owner) = &f.owner else {
        let _ = writeln!(p, "(free function)");
        return;
    };
    let module = ctx.classes.and_then(|c| c.get(owner)).and_then(|c| c.get("module")).and_then(|m| m.as_str()).map(str::to_string);
    let header = ctx.headers_dir.and_then(|d| crate::factual::find_header_in(d, module.as_deref(), owner)).and_then(|h| std::fs::read_to_string(h).ok());
    let mut bases = Vec::new();
    if let Some(cls) = ctx.classes {
        for (i, (name, _)) in cls.with_bases(owner).into_iter().enumerate() {
            if i > 0 {
                bases.push(name);
            }
        }
    }
    let member = Regex::new(r"//\s*\+0x([0-9a-f]+)\b").unwrap();
    let mut shown = 0usize;
    let mut total = 0usize;
    if let Some(h) = header {
        let _ = writeln!(p, "### {owner} (generated header, only members at offsets this function dereferences; unnamed members are `m_0x<hex>`)");
        if !bases.is_empty() {
            let _ = writeln!(p, "bases: {}", bases.join(", "));
        }
        let _ = writeln!(p, "```cpp");
        for l in h.lines() {
            let t = l.trim_start();
            if t.starts_with("// sizeof") || t.starts_with("// Base:") || t.starts_with("struct ") || t == "};" {
                let _ = writeln!(p, "{l}");
                continue;
            }
            if t.starts_with("//") || t.starts_with("static_assert") || t.starts_with("#") || t.starts_with("namespace") || t.starts_with("}") || t.is_empty() {
                continue;
            }
            if let Some(c) = member.captures(l) {
                total += 1;
                if u64::from_str_radix(&c[1], 16).is_ok_and(|o| offs.contains(&o)) {
                    shown += 1;
                    let _ = writeln!(p, "{l}");
                }
            }
        }
        let _ = writeln!(p, "```\n({shown} of {total} members shown)");
    } else if let Some(c) = ctx.classes.and_then(|c| c.get(owner)) {
        let _ = writeln!(p, "### {owner} (classes.json, only fields at offsets this function dereferences; unnamed members are `m_0x<hex>`)");
        if !bases.is_empty() {
            let _ = writeln!(p, "bases: {}", bases.join(", "));
        }
        if let Some(sz) = c.get("sizeof") {
            let _ = writeln!(p, "sizeof: {sz}");
        }
        for fl in c.get("fields").and_then(|x| x.as_array()).into_iter().flatten() {
            let off = fl.get("offset").and_then(|x| x.as_str()).and_then(|x| u64::from_str_radix(x.trim_start_matches("0x"), 16).ok());
            if off.is_some_and(|o| offs.contains(&o)) {
                let ty = fl.get("type").and_then(|x| x.as_str()).unwrap_or("?");
                let _ = writeln!(p, "- +0x{:x} m_0x{:x} width={} raw={} type={ty}", off.unwrap(), off.unwrap(), fl.get("width").cloned().unwrap_or_default(), fl.get("raw").and_then(|x| x.as_str()).unwrap_or("?"));
            }
        }
    } else {
        let _ = writeln!(p, "(not available for this class; infer only from offsets used in the code; unnamed members are `m_0x<hex>`)");
    }
}

fn full_layout(p: &mut String, f: &LiftedFn, ctx: &FactualCtx) {
    let mut any_layout = false;
    // Header gerado (layout em C++) primeiro; com ele, o classes.json entra sem `fields` (só vtables,
    // bases, sizeof), para não repetir o layout.
    let module = match (ctx.classes, &f.owner) {
        (Some(cls), Some(owner)) => cls.get(owner).and_then(|c| c.get("module")).and_then(|m| m.as_str()).map(str::to_string),
        _ => None,
    };
    let mut header_txt = None;
    if let (Some(dir), Some(owner)) = (ctx.headers_dir, &f.owner) {
        if let Some(h) = crate::factual::find_header_in(dir, module.as_deref(), owner) {
            if let Ok(txt) = std::fs::read_to_string(&h) {
                header_txt = Some((h.file_name().unwrap().to_string_lossy().to_string(), txt));
            }
        }
    }
    if let (Some(cls), Some(owner)) = (ctx.classes, &f.owner) {
        for (i, (name, v)) in cls.with_bases(owner).into_iter().enumerate() {
            any_layout = true;
            let mut c = crate::factual::compact_class(v);
            if let Some(o) = c.as_object_mut() {
                o.remove("source");
                if i == 0 && header_txt.is_some() {
                    o.remove("fields");
                }
            }
            let _ = writeln!(p, "### {name} (classes.json)\n```json\n{}\n```", serde_json::to_string(&c).unwrap_or_default());
        }
    }
    if let Some((name, txt)) = header_txt {
        any_layout = true;
        let _ = writeln!(p, "### {name} (generated header)\n```cpp\n{}\n```", txt.trim_end());
    }
    if !any_layout {
        let _ = writeln!(p, "(not available for this class; infer only from offsets used in the code; unnamed members are `m_0x<hex>`)");
    }
}

fn annotations_and_code(p: &mut String, f: &LiftedFn, file: &LiftedFile, ctx: &FactualCtx) {

    let _ = writeln!(p, "\n## vtable / FNV annotations for this function");
    let ann = ctx.annotations.map(|a| a.for_function(f.addr, f.size)).unwrap_or_default();
    if ann.is_empty() {
        let _ = writeln!(p, "(none)");
    } else {
        for a in ann {
            let _ = writeln!(p, "- {}", serde_json::to_string(a).unwrap_or_default());
        }
    }

    if !f.direct_calls.is_empty() {
        let _ = writeln!(p, "\n## Direct calls");
        for t in &f.direct_calls {
            match file.names.get(t) {
                Some(n) => {
                    let _ = writeln!(p, "- 0x{t:x}: {n}");
                }
                None => {
                    let _ = writeln!(p, "- 0x{t:x}: (other translation unit)");
                }
            }
        }
    }

    if ctx.asm_only {
        let _ = writeln!(p, "\n## Original x86-64 instructions (from the lifted code; `[rdi+0x60]` = this+0x60 at entry)\n```asm\n{}```", asm_listing(&f.code));
    } else {
        let _ = writeln!(p, "\n## Lifted code\n```cpp\n{}\n```", f.code);
    }
    let _ = write!(p, "\nReturn the JSON object for function 0x{:x}.", f.addr);
}

pub struct ReqOpts {
    pub mode: Mode,
    pub max_tokens: u32,
    pub effort: Option<String>,
    pub structured: bool,
}

/// Uma linha JSONL da Batches API: `{"custom_id", "params": {...}}`.
pub fn batch_request(model_id: &str, mi: &ModelInfo, addr: u64, system: &str, user: &str, o: &ReqOpts) -> Value {
    let mut params = json!({
        "model": model_id,
        "max_tokens": o.max_tokens,
        "system": system,
        "messages": [{"role": "user", "content": user}],
    });
    let mut oc = serde_json::Map::new();
    if o.structured && mi.structured_outputs {
        oc.insert("format".into(), json!({"type": "json_schema", "schema": json_schema(o.mode)}));
    }
    if let Some(e) = &o.effort {
        oc.insert("effort".into(), json!(e));
    }
    if !oc.is_empty() {
        params["output_config"] = Value::Object(oc);
    }
    json!({"custom_id": custom_id(o.mode, addr), "params": params})
}
