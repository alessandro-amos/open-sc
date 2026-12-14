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

    let _ = writeln!(p, "\n## Lifted code\n```cpp\n{}\n```", f.code);
    let _ = write!(p, "\nReturn the JSON object for function 0x{:x}.", f.addr);
    p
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
