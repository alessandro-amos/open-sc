//! Acabamento visual — sintaxe de membro `self->campo` sobre o `this` guest provado.
//!
//! O `--typed` escreve os acessos a campos como `sc::field_get<T>(self, off::campo)`,
//! `sc::field_set<T>(self, off::campo, v);` e `self + off::campo`. Este passo (texto final da
//! função) troca por:
//!
//! | antes                                          | depois                               |
//! |------------------------------------------------|--------------------------------------|
//! | `sc::field_get<T>(self, off::f)` (T = largura) | `self->f`                            |
//! | `sc::field_get<U>(self, off::f)` (U ≠ largura) | `self->f.get<U>()`                   |
//! | `sc::field_set<T>(self, off::f, v);`           | `self->f = v;` / `self->f.set<U>(v);` |
//! | `self + off::f`                                | `self->f.addr()`                     |
//!
//! `self` passa a ser `const ScView_<Classe> self{pThis};` — uma struct por classe (namespace
//! anônimo do `.cpp`, só os campos usados no arquivo) com um `sc::FieldAt<T, Off>`/`sc::AddrAt<Off>`
//! por campo (`runtime/include/sc_typed_rt.h`). Cada acesso expande para exatamente o mesmo
//! `sc::field_get/field_set` de antes (mesma carga/armazenamento TSO), então a semântica não muda.
//! Numa linha com `?:` a leitura sai como `self->f.get()` (dois `FieldAt` distintos não têm tipo
//! comum no operador condicional). Se sobrar qualquer `off::` (forma não coberta), a função
//! inteira fica como estava.

use std::collections::{BTreeMap, BTreeSet};

/// Tipo C++ sem sinal de uma largura em bytes.
pub fn uty(w: u32) -> Option<&'static str> {
    match w {
        1 => Some("uint8_t"),
        2 => Some("uint16_t"),
        4 => Some("uint32_t"),
        8 => Some("uint64_t"),
        _ => None,
    }
}

fn width_of(t: &str) -> Option<u32> {
    match t {
        "uint8_t" => Some(1),
        "uint16_t" => Some(2),
        "uint32_t" => Some(4),
        "uint64_t" => Some(8),
        _ => None,
    }
}

fn ident_len(s: &str) -> usize {
    s.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'_').count()
}

/// Contagens de uma função reescrita.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewUse {
    pub reads: usize,
    pub writes: usize,
    pub addrs: usize,
    pub fields: BTreeSet<String>,
}

/// Reescreve uma linha (só a parte de código; o comentário `//` fica intacto).
fn rewrite_line(l: &str, widths: &BTreeMap<String, u32>, u: &mut ViewUse) -> Option<String> {
    let (code, cmt) = match l.find("//") {
        Some(k) => l.split_at(k),
        None => (l, ""),
    };
    if !code.contains("off::") {
        return Some(l.to_string());
    }
    let ind = code.len() - code.trim_start().len();
    let mut c = code[ind..].to_string();
    // 1. `sc::field_set<T>(self, off::f, v);` (statement inteiro)
    if let Some(rest) = c.strip_prefix("sc::field_set<")
        && let Some((t, r)) = rest.split_once(">(self, off::")
        && let Some(w) = width_of(t)
    {
        let n = ident_len(r);
        let f = &r[..n];
        let open = "sc::field_set<".len() + t.len() + 1;
        let vstart = open + "(self, off::".len() + n + ", ".len();
        if let Some(close) = super::simplify::matching_paren(&c, open)
            && c[close + 1..].trim_end() == ";"
            && r[n..].starts_with(", ")
            && vstart <= close
            && let Some(&fw) = widths.get(f)
        {
            let v = &c[vstart..close];
            let s = if fw == w { format!("self->{f} = {v};") } else { format!("self->{f}.set<{t}>({v});") };
            u.writes += 1;
            u.fields.insert(f.to_string());
            c = s;
        }
    }
    // 2. leituras `sc::field_get<T>(self, off::f)`
    let ternary = c.contains('?');
    let mut from = 0;
    loop {
        let Some(k) = c[from..].find("sc::field_get<").map(|x| x + from) else { break };
        let rest = &c[k + "sc::field_get<".len()..];
        // `sc::field_get<T>(self, <índice>)` (elemento de array, sem campo nomeado) fica como está
        let t: String = rest.chars().take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_').collect();
        let Some(r) = rest[t.len()..].strip_prefix(">(self, off::") else {
            from = k + 1;
            continue;
        };
        let t = t.as_str();
        let w = width_of(t)?;
        let n = ident_len(r);
        let f = r[..n].to_string();
        if !r[n..].starts_with(')') {
            return None;
        }
        let fw = *widths.get(&f)?;
        let end = k + "sc::field_get<".len() + t.len() + ">(self, off::".len() + n + 1;
        let rep = if fw == w && !ternary {
            format!("self->{f}")
        } else if fw == w {
            format!("self->{f}.get()")
        } else {
            format!("self->{f}.get<{t}>()")
        };
        c = format!("{}{rep}{}", &c[..k], &c[end..]);
        from = k;
        u.reads += 1;
        u.fields.insert(f);
    }
    // 3. endereços `self + off::f`
    loop {
        let Some(k) = c.find("self + off::") else { break };
        if k > 0 && c.as_bytes()[k - 1].is_ascii_alphanumeric() | (c.as_bytes()[k - 1] == b'_') {
            return None;
        }
        let r = &c[k + "self + off::".len()..];
        let n = ident_len(r);
        let f = r[..n].to_string();
        widths.get(&f)?;
        let end = k + "self + off::".len() + n;
        c = format!("{}self->{f}.addr(){}", &c[..k], &c[end..]);
        u.addrs += 1;
        u.fields.insert(f);
    }
    if c.contains("off::") {
        return None;
    }
    Some(format!("{}{c}{cmt}", &code[..ind]))
}

/// Reescreve todas as linhas; `None` se alguma forma com `off::` não é coberta (nada muda).
/// `widths`: nome do campo → largura em bytes (0 = sem largura escalar → `sc::AddrAt`).
pub fn rewrite(lines: &mut [String], widths: &BTreeMap<String, u32>) -> Option<ViewUse> {
    let mut u = ViewUse::default();
    let mut out = Vec::with_capacity(lines.len());
    for l in lines.iter() {
        out.push(rewrite_line(l, widths, &mut u)?);
    }
    for (d, s) in lines.iter_mut().zip(out) {
        *d = s;
    }
    Some(u)
}

/// Nome da struct de visão de uma classe (namespace `sc_off::<ns>` → `ScView_<ns>`).
pub fn struct_name(ns: &str) -> String {
    format!("ScView_{ns}")
}

/// Definição da struct de visão (`fields`: nome → (offset, largura)), membros em ordem de offset.
pub fn render_struct(o: &mut String, ns: &str, class: &str, fields: &BTreeMap<String, (i64, u32)>) {
    use std::fmt::Write as _;
    let sn = struct_name(ns);
    let mut by_off: Vec<(&i64, &u32, &String)> = fields.iter().map(|(n, (off, w))| (off, w, n)).collect();
    by_off.sort();
    let _ = writeln!(o, "struct {sn} {{ // {}", super::comment(class));
    o.push_str("    uint64_t raw_;\n");
    for (off, w, n) in &by_off {
        match uty(**w) {
            Some(t) => {
                let _ = writeln!(o, "    sc::FieldAt<{t}, 0x{off:x}> {n};");
            }
            None => {
                let _ = writeln!(o, "    sc::AddrAt<0x{off:x}> {n};");
            }
        }
    }
    let init: Vec<String> = by_off.iter().map(|(_, _, n)| format!("{n}(p)")).collect();
    let _ = writeln!(o, "    SC_ALWAYS_INLINE explicit {sn}(uint64_t p) : raw_(p), {} {{}}", init.join(", "));
    let _ = writeln!(o, "    SC_ALWAYS_INLINE const {sn} *operator->() const {{ return this; }}");
    o.push_str("    SC_ALWAYS_INLINE operator uint64_t() const { return raw_; }\n");
    o.push_str("};\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w() -> BTreeMap<String, u32> {
        [("mpEcoGame", 8), ("mnUnitTypeId", 4), ("mbIsRunning", 1), ("mSlotRef", 8), ("mTransform", 0)].iter().map(|(n, w)| (n.to_string(), *w)).collect()
    }

    fn rw(v: &[&str]) -> Option<(Vec<String>, ViewUse)> {
        let mut l: Vec<String> = v.iter().map(|s| s.to_string()).collect();
        let u = rewrite(&mut l, &w())?;
        Some((l, u))
    }

    #[test]
    fn formas_basicas() {
        let (l, u) = rw(&[
            "rdi = sc::field_get<uint64_t>(self, off::mpEcoGame);",
            "    sc::field_set<uint32_t>(self, off::mnUnitTypeId, 0x0u);",
            "sc::field_set<uint8_t>(self, off::mbIsRunning, static_cast<uint8_t>(static_cast<int32_t>(rax) >= 0));",
            "sc::vcall(ctx, rdi, 0xf8ull, 0x9204cbull, rdi, self + off::mSlotRef); // GB::cEcoGame::DestroyUnit(GB::cSlotRef const&)",
            "if (sc::field_get<uint32_t>(self, off::mSlotRef) != 0u) {",
            "sc::field_set<uint32_t>(self, off::mSlotRef, sc::field_get<uint32_t>(self, off::mnUnitTypeId));",
            "rax = c ? sc::field_get<uint64_t>(self, off::mpEcoGame) : rax;",
            "rax = sc::vcall(ctx, rdi, 0xf0ull, 0x9204a4ull, rdi, static_cast<uint32_t>(r15), self + off::mTransform, 0);",
            "rcx = sc::field_get<uint32_t>(self, off::mTransform);",
        ])
        .unwrap();
        assert_eq!(l[0], "rdi = self->mpEcoGame;");
        assert_eq!(l[1], "    self->mnUnitTypeId = 0x0u;");
        assert_eq!(l[2], "self->mbIsRunning = static_cast<uint8_t>(static_cast<int32_t>(rax) >= 0);");
        assert_eq!(l[3], "sc::vcall(ctx, rdi, 0xf8ull, 0x9204cbull, rdi, self->mSlotRef.addr()); // GB::cEcoGame::DestroyUnit(GB::cSlotRef const&)");
        assert_eq!(l[4], "if (self->mSlotRef.get<uint32_t>() != 0u) {");
        assert_eq!(l[5], "self->mSlotRef.set<uint32_t>(self->mnUnitTypeId);");
        assert_eq!(l[6], "rax = c ? self->mpEcoGame.get() : rax;");
        assert_eq!(l[7], "rax = sc::vcall(ctx, rdi, 0xf0ull, 0x9204a4ull, rdi, static_cast<uint32_t>(r15), self->mTransform.addr(), 0);");
        assert_eq!(l[8], "rcx = self->mTransform.get<uint32_t>();");
        // acesso indexado (sem campo) antes do campo nomeado na mesma linha
        let (l2, _) = rw(&["rax = sc::call(ctx, f, 0x1ull, sc::field_get<uint64_t>(self, rax * 8u), sc::field_get<uint32_t>(self, off::mnUnitTypeId), self + off::mSlotRef);"]).unwrap();
        assert_eq!(l2[0], "rax = sc::call(ctx, f, 0x1ull, sc::field_get<uint64_t>(self, rax * 8u), self->mnUnitTypeId, self->mSlotRef.addr());");
        assert_eq!((u.reads, u.writes, u.addrs), (5, 3, 2));
        assert_eq!(u.fields.len(), 5);
        assert!(l.iter().all(|x| !x.contains("off::") && !x.contains("sc::field_")));
    }

    #[test]
    fn forma_nao_coberta_nao_muda_nada() {
        // `off::` fora das três formas (ex.: offset somado a índice sem `self +` imediato)
        let v = ["rdi = sc::field_get<uint64_t>(self, off::mpEcoGame);", "rax = rbx + off::mSlotRef;"];
        let mut l: Vec<String> = v.iter().map(|s| s.to_string()).collect();
        assert!(rewrite(&mut l, &w()).is_none());
        assert_eq!(l[0], v[0], "nada reescrito");
        // campo desconhecido
        assert!(rw(&["rax = sc::field_get<uint64_t>(self, off::mOutro);"]).is_none());
        // comentário com off:: fica intacto
        let (l, _) = rw(&["rax = rbx; // off::x"]).unwrap();
        assert_eq!(l[0], "rax = rbx; // off::x");
    }

    #[test]
    fn struct_da_visao() {
        let f: BTreeMap<String, (i64, u32)> = [("mpEcoGame", (0x60, 8)), ("mbIsRunning", (0x20, 1)), ("mTransform", (0x28, 12))].iter().map(|(n, x)| (n.to_string(), *x)).collect();
        let mut o = String::new();
        render_struct(&mut o, "GB_cEcoGameEffect", "GB::cEcoGameEffect", &f);
        assert_eq!(
            o,
            "struct ScView_GB_cEcoGameEffect { // GB::cEcoGameEffect\n    uint64_t raw_;\n    sc::FieldAt<uint8_t, 0x20> mbIsRunning;\n    sc::AddrAt<0x28> mTransform;\n    sc::FieldAt<uint64_t, 0x60> mpEcoGame;\n    SC_ALWAYS_INLINE explicit ScView_GB_cEcoGameEffect(uint64_t p) : raw_(p), mbIsRunning(p), mTransform(p), mpEcoGame(p) {}\n    SC_ALWAYS_INLINE const ScView_GB_cEcoGameEffect *operator->() const { return this; }\n    SC_ALWAYS_INLINE operator uint64_t() const { return raw_; }\n};\n"
        );
    }
}
