//! Fase 5, Passo 5.1 — anotador determinístico (`sc-recomp emit|lift --annotate --classes`).
//!
//! Lê `vcall_annotations.json` e `classes.json` de `sc-analyze types` e insere **só
//! comentários** no C++ levantado (nenhuma instrução muda; [`strip`] desfaz exatamente o que
//! [`annotate_fn`] insere e o `emit` confere isso por função):
//!
//! 1. banner por função (antes do comentário `// <nome> (guest 0x...)`):
//!    `// [5.1] assinatura: ...`, `// [5.1] modulo: ...` e, em método de classe conhecida,
//!    `// [5.1] classe <Nome> (sizeof=0x...) | campos provados acessados: +0x60 T*, ...`;
//! 2. em cada `call` indireto anotado, na primeira linha do bloco da instrução:
//!    `// vcall slot <N>: <assinatura resolvida> [<confiança>]` (ou os 3 primeiros candidatos);
//! 3. em cada acesso `[this + 0xNN]` a campo conhecido, no fim da linha `{ // 0x...:`:
//!    `/* this+0x60: GB::cEcoGame* */` (tipo C++ provado) ou `/* this+0x18: [int/4] */` (só a
//!    forma bruta). `this` = `rdi` na entrada (`rsi` com `sret`), propagado por cópias
//!    `mov r64, r64` num fluxo de dados de interseção sobre o CFG; `call` mata os voláteis;
//! 4. em cada site de constante FNV recuperada: `/* FNV-1 "loadgame" = 0xf8b1a2af */`.
//! 5. com `--renames metadata/renames.toml` (entradas `[[rename]]` aprovadas `scope`/`from = "m_0xNN"`/`to`),
//!    o campo ganha o nome legível: `/* this->mpEcoGame (+0x60): GB::cEcoGame* */` e, no banner,
//!    `campos: mpDescription (+0x18: GB::cEcoGameDescription*), mbIsRunning (+0x20: uint8_t)`. Sem a
//!    flag a saída é idêntica byte a byte à de antes.
//!
//! Determinismo (D1): entrada em `BTreeMap`, nenhuma dependência de ordem de threads; o texto de
//! uma função depende só dela e dos dois JSON. O parser JSON é próprio (sem `serde_json` no
//! workspace) e só aceita JSON válido.

use crate::lift::cfg::{self, Flow, FuncCfg};
use crate::lift::{LiftedFn, Program};
use anyhow::{Context, Result, bail, ensure};
use iced_x86::{Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

// ---------------------------------------------------------------------------------------------
// JSON mínimo

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// Texto do número como no arquivo (os JSON de `sc-analyze` usam inteiros).
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    /// Pares na ordem do arquivo.
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, k: &str) -> Option<&Json> {
        match self {
            Json::Obj(v) => v.iter().find(|(n, _)| n == k).map(|(_, x)| x),
            _ => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn arr(&self) -> &[Json] {
        match self {
            Json::Arr(v) => v,
            _ => &[],
        }
    }
    pub fn obj(&self) -> &[(String, Json)] {
        match self {
            Json::Obj(v) => v,
            _ => &[],
        }
    }
    pub fn u64(&self) -> Option<u64> {
        match self {
            Json::Num(n) => n.parse().ok(),
            Json::Str(s) => parse_hex(s),
            _ => None,
        }
    }
    pub fn bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

/// `"0x1f"` / `"-0x10"` (formato `hx`/`hxi` de `sc-analyze`).
fn parse_hex(s: &str) -> Option<u64> {
    u64::from_str_radix(s.strip_prefix("0x")?, 16).ok()
}
fn parse_hex_i(s: &str) -> Option<i64> {
    match s.strip_prefix('-') {
        Some(r) => parse_hex(r).map(|v| -(v as i64)),
        None => parse_hex(s).map(|v| v as i64),
    }
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }
    fn err<T>(&self, what: &str) -> Result<T> {
        bail!("JSON inválido no byte {}: {what}", self.i)
    }
    fn lit(&mut self, s: &str, v: Json) -> Result<Json> {
        if self.b[self.i..].starts_with(s.as_bytes()) {
            self.i += s.len();
            Ok(v)
        } else {
            self.err("literal")
        }
    }
    fn value(&mut self, depth: usize) -> Result<Json> {
        if depth > 64 {
            return self.err("aninhamento > 64");
        }
        self.ws();
        let Some(&c) = self.b.get(self.i) else { return self.err("fim inesperado") };
        match c {
            b'{' => {
                self.i += 1;
                let mut v = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Json::Obj(v));
                }
                loop {
                    self.ws();
                    if self.b.get(self.i) != Some(&b'"') {
                        return self.err("chave sem aspas");
                    }
                    let k = self.string()?;
                    self.ws();
                    if self.b.get(self.i) != Some(&b':') {
                        return self.err("esperado ':'");
                    }
                    self.i += 1;
                    let x = self.value(depth + 1)?;
                    v.push((k, x));
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Json::Obj(v));
                        }
                        _ => return self.err("esperado ',' ou '}'"),
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut v = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Json::Arr(v));
                }
                loop {
                    v.push(self.value(depth + 1)?);
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Json::Arr(v));
                        }
                        _ => return self.err("esperado ',' ou ']'"),
                    }
                }
            }
            b'"' => Ok(Json::Str(self.string()?)),
            b't' => self.lit("true", Json::Bool(true)),
            b'f' => self.lit("false", Json::Bool(false)),
            b'n' => self.lit("null", Json::Null),
            b'-' | b'0'..=b'9' => {
                let s = self.i;
                self.i += 1;
                while self.i < self.b.len() && matches!(self.b[self.i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                    self.i += 1;
                }
                Ok(Json::Num(String::from_utf8_lossy(&self.b[s..self.i]).into_owned()))
            }
            _ => self.err("valor inesperado"),
        }
    }
    fn string(&mut self) -> Result<String> {
        self.i += 1; // "
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(&c) = self.b.get(self.i) else { return self.err("string sem fim") };
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let Some(&e) = self.b.get(self.i) else { return self.err("escape sem fim") };
                    self.i += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let h = self.b.get(self.i..self.i + 4).context("\\u truncado")?;
                            let cp = u32::from_str_radix(std::str::from_utf8(h)?, 16)?;
                            self.i += 4;
                            let ch = char::from_u32(cp).unwrap_or('?');
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return self.err("escape inválido"),
                    }
                }
                c if c < 0x20 => return self.err("caractere de controle em string"),
                c => out.push(c),
            }
        }
        Ok(String::from_utf8(out)?)
    }
}

pub fn parse_json(text: &str) -> Result<Json> {
    let mut p = Parser { b: text.as_bytes(), i: 0 };
    let v = p.value(0)?;
    p.ws();
    ensure!(p.i == p.b.len(), "JSON com lixo depois do valor (byte {})", p.i);
    Ok(v)
}

// ---------------------------------------------------------------------------------------------
// Modelo das anotações

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcallAnn {
    pub slot: u32,
    pub confidence: String,
    pub resolved_sig: Option<String>,
    pub receiver_type: Option<String>,
    pub candidates: Vec<String>,
    pub cand_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstAnn {
    pub hash: u32,
    pub name: String,
    pub algo: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldAnn {
    pub width: u32,
    pub raw: String,
    /// Tipo C++ provado (`"type"` não nulo em `classes.json`).
    pub ty: Option<String>,
    /// Nome legível aprovado em `metadata/renames.toml` (`--renames`).
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassAnn {
    pub name: String,
    pub sizeof: Option<u64>,
    pub has_vtable: bool,
    pub fields: BTreeMap<i64, FieldAnn>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodAnn {
    /// Índice em [`Annotations::classes`].
    pub class: usize,
    pub sig: String,
    /// `certain` / `inferred` / `ambiguous`.
    pub kind: String,
    pub sret: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Annotations {
    pub vcalls: BTreeMap<u64, VcallAnn>,
    pub consts: BTreeMap<u64, ConstAnn>,
    pub classes: Vec<ClassAnn>,
    /// Endereço da função → método (o primeiro `certain`, senão o primeiro, por nome de classe).
    pub methods: BTreeMap<u64, MethodAnn>,
    /// Endereço → assinatura demangled (métodos e alvos de slots de vtable).
    pub sigs: BTreeMap<u64, String>,
}

impl Annotations {
    /// Lê os dois JSON (qualquer um pode faltar: `None`).
    pub fn load(vcalls: Option<&Path>, classes: Option<&Path>) -> Result<Annotations> {
        let mut a = Annotations::default();
        if let Some(p) = vcalls {
            let t = std::fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
            a.add_vcalls(&parse_json(&t).with_context(|| p.display().to_string())?)?;
        }
        if let Some(p) = classes {
            let t = std::fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
            a.add_classes(&parse_json(&t).with_context(|| p.display().to_string())?)?;
        }
        Ok(a)
    }

    pub fn add_vcalls(&mut self, j: &Json) -> Result<()> {
        ensure!(j.get("format").and_then(Json::str) == Some("sc-analyze types v1"), "vcall_annotations.json: formato desconhecido");
        for (k, v) in j.get("vcalls").map(Json::obj).unwrap_or(&[]) {
            let site = parse_hex(k).with_context(|| format!("vcall: site {k:?}"))?;
            let ann = VcallAnn {
                slot: v.get("slot_idx").and_then(Json::u64).context("slot_idx")? as u32,
                confidence: v.get("confidence").and_then(Json::str).unwrap_or("none").to_string(),
                resolved_sig: v.get("resolved_sig").and_then(Json::str).map(str::to_string),
                receiver_type: v.get("receiver_type").and_then(Json::str).map(str::to_string),
                candidates: v.get("candidates").map(Json::arr).unwrap_or(&[]).iter().filter_map(Json::str).map(str::to_string).collect(),
                cand_count: v.get("cand_count").and_then(Json::u64).unwrap_or(0) as usize,
            };
            self.vcalls.insert(site, ann);
        }
        for (k, v) in j.get("consts").map(Json::obj).unwrap_or(&[]) {
            let site = parse_hex(k).with_context(|| format!("const: site {k:?}"))?;
            let hash = v.get("hash_hex").and_then(Json::str).and_then(parse_hex).context("hash_hex")? as u32;
            let ann = ConstAnn {
                hash,
                name: v.get("fnv_name").and_then(Json::str).context("fnv_name")?.to_string(),
                algo: v.get("algo").and_then(Json::str).unwrap_or("fnv1").to_string(),
            };
            self.consts.insert(site, ann);
        }
        Ok(())
    }

    pub fn add_classes(&mut self, j: &Json) -> Result<()> {
        ensure!(j.get("format").and_then(Json::str) == Some("sc-analyze types v1"), "classes.json: formato desconhecido");
        let mut cand: BTreeMap<u64, Vec<MethodAnn>> = BTreeMap::new();
        for c in j.get("classes").map(Json::arr).unwrap_or(&[]) {
            let name = c.get("name").and_then(Json::str).context("classe sem name")?.to_string();
            let idx = self.classes.len();
            let mut fields = BTreeMap::new();
            for f in c.get("fields").map(Json::arr).unwrap_or(&[]) {
                let off = f.get("offset").and_then(Json::str).and_then(parse_hex_i).context("campo sem offset")?;
                fields.insert(
                    off,
                    FieldAnn {
                        width: f.get("width").and_then(Json::u64).unwrap_or(0) as u32,
                        raw: f.get("raw").and_then(Json::str).unwrap_or("?").to_string(),
                        ty: f.get("type").and_then(Json::str).map(str::to_string),
                        name: None,
                    },
                );
            }
            let vts = c.get("vtables").map(Json::arr).unwrap_or(&[]);
            for vt in vts {
                for sl in vt.get("slots").map(Json::arr).unwrap_or(&[]) {
                    let s = sl.arr();
                    if s.get(1).and_then(Json::str) == Some("func")
                        && let (Some(t), Some(sig)) = (s.get(2).and_then(Json::u64), s.get(3).and_then(Json::str))
                    {
                        self.sigs.entry(t).or_insert_with(|| sig.to_string());
                    }
                }
            }
            for m in c.get("methods").map(Json::arr).unwrap_or(&[]) {
                let m = m.arr();
                let (Some(a), Some(sig)) = (m.first().and_then(Json::u64), m.get(1).and_then(Json::str)) else { continue };
                cand.entry(a).or_default().push(MethodAnn {
                    class: idx,
                    sig: sig.to_string(),
                    kind: m.get(2).and_then(Json::str).unwrap_or("ambiguous").to_string(),
                    sret: m.get(3).and_then(Json::bool).unwrap_or(false),
                });
            }
            self.classes.push(ClassAnn {
                name,
                sizeof: c.get("sizeof").and_then(|s| s.get("value")).and_then(Json::u64),
                has_vtable: !vts.is_empty(),
                fields,
            });
        }
        for (a, v) in cand {
            let pick = v.iter().find(|m| m.kind == "certain").unwrap_or(&v[0]).clone();
            self.sigs.insert(a, pick.sig.clone());
            self.methods.insert(a, pick);
        }
        Ok(())
    }

    /// Aplica os `[[rename]]` aprovados de um `renames.toml` (formato de `metadata/renames.toml`):
    /// `status` ausente ou `"approved"`, `from = "m_0x<hex>"` (ou `field_<hex>`), `to` identificador C++.
    /// Entradas de classes/offsets que não estão em `classes.json` são só contadas. Precisa das classes
    /// já carregadas. Devolve (aplicados, ignorados por não-aprovados, sem classe/campo).
    pub fn add_renames(&mut self, text: &str) -> Result<(usize, usize, usize)> {
        let t: toml::Table = toml::from_str(text).context("interpretando renames.toml")?;
        let by_name: BTreeMap<String, usize> = self.classes.iter().enumerate().map(|(i, c)| (c.name.clone(), i)).collect();
        let (mut ok, mut skipped, mut missing) = (0, 0, 0);
        let empty = Vec::new();
        let list = t.get("rename").and_then(toml::Value::as_array).unwrap_or(&empty);
        for (i, r) in list.iter().enumerate() {
            let g = |k: &str| r.get(k).and_then(toml::Value::as_str);
            if g("status").is_some_and(|st| st != "approved") {
                skipped += 1;
                continue;
            }
            let (Some(scope), Some(from), Some(to)) = (g("scope"), g("from"), g("to")) else {
                bail!("renames.toml: [[rename]] #{} sem scope/from/to", i + 1);
            };
            ensure!(is_ident(to), "renames.toml: {scope}::{from} → {to:?} não é identificador C++ seguro");
            let hex = from.strip_prefix("m_0x").or_else(|| from.strip_prefix("field_"));
            let Some(off) = hex.and_then(|h| i64::from_str_radix(h, 16).ok()) else {
                missing += 1;
                continue;
            };
            match by_name.get(scope).and_then(|&ci| self.classes[ci].fields.get_mut(&off)) {
                Some(f) => {
                    f.name = Some(to.to_string());
                    ok += 1;
                }
                None => missing += 1,
            }
        }
        Ok((ok, skipped, missing))
    }

    pub fn is_empty(&self) -> bool {
        self.vcalls.is_empty() && self.consts.is_empty() && self.classes.is_empty()
    }
}

// ---------------------------------------------------------------------------------------------
// Anotação de uma função

/// Contagens de anotações inseridas (somáveis).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnnStats {
    /// Funções com banner `[5.1]` (alguma assinatura/classe conhecida).
    pub banners: usize,
    pub class_banners: usize,
    /// `// vcall slot`: com assinatura resolvida / com candidatos (top-3) / sem candidato.
    pub vcall_resolved: usize,
    pub vcall_candidates: usize,
    pub vcall_none: usize,
    /// `/* this+0x..: T */`: tipo C++ provado / só forma bruta.
    pub field_typed: usize,
    pub field_raw: usize,
    /// Dos `this+0x..`, quantos saíram com nome legível (`this->nome (+0x..)`, `--renames`).
    pub field_named: usize,
    pub fnv: usize,
}

impl AnnStats {
    pub fn add(&mut self, o: &AnnStats) {
        self.banners += o.banners;
        self.class_banners += o.class_banners;
        self.vcall_resolved += o.vcall_resolved;
        self.vcall_candidates += o.vcall_candidates;
        self.vcall_none += o.vcall_none;
        self.field_typed += o.field_typed;
        self.field_raw += o.field_raw;
        self.field_named += o.field_named;
        self.fnv += o.fnv;
    }
    pub fn vcalls(&self) -> usize {
        self.vcall_resolved + self.vcall_candidates + self.vcall_none
    }
    pub fn fields(&self) -> usize {
        self.field_typed + self.field_raw
    }
    pub fn total(&self) -> usize {
        self.banners + self.vcalls() + self.fields() + self.fnv
    }
}

/// Prefixo das linhas do banner.
pub const BANNER: &str = "// [5.1] ";
const VCALL: &str = "// vcall slot ";
/// Início das linhas de instrução do lifter (`    { // 0x<hex>: ...`).
const INSN_LINE: &str = "    { // 0x";

/// Texto de anotação seguro dentro de comentário: ASCII imprimível, sem `\` (nunca continua
/// linha) e sem `sc_fn_` (a verificação do `emit` procura usos em linhas de código).
pub(crate) fn clean(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_ascii_graphic() && c != '\\' || c == ' ' { c } else { '?' }).collect();
    t.replace("sc_fn_", "sc_fn?")
}

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_') && s.len() <= 64
}

/// Forma bruta como tipo C (banner com nomes): `int/1` → `uint8_t`, `ptr/8` → `void*`, ...
fn raw_ctype(f: &FieldAnn) -> String {
    match (f.raw.as_str(), f.width) {
        ("int", 1) => "uint8_t".into(),
        ("int", 2) => "uint16_t".into(),
        ("int", 4) => "uint32_t".into(),
        ("int", 8) => "uint64_t".into(),
        ("ptr", 8) => "void*".into(),
        ("float", 4) => "float".into(),
        ("float" | "double", 8) => "double".into(),
        (r, w) => format!("[{}/{w}]", clean(r)),
    }
}

fn hexi(v: i64) -> String {
    if v < 0 { format!("-0x{:x}", v.unsigned_abs()) } else { format!("0x{v:x}") }
}

fn field_text(f: &FieldAnn, off: i64, c: &ClassAnn) -> (String, bool) {
    match &f.ty {
        Some(t) => (clean(t), true),
        None if off == 0 && c.has_vtable && f.width == 8 => ("vptr".into(), false),
        None => (format!("[{}/{}]", clean(&f.raw), f.width), false),
    }
}

pub(crate) fn reg_bit(r: Register) -> u32 {
    match r.full_register() {
        Register::RAX => 1 << 0,
        Register::RCX => 1 << 1,
        Register::RDX => 1 << 2,
        Register::RBX => 1 << 3,
        Register::RSP => 1 << 4,
        Register::RBP => 1 << 5,
        Register::RSI => 1 << 6,
        Register::RDI => 1 << 7,
        Register::R8 => 1 << 8,
        Register::R9 => 1 << 9,
        Register::R10 => 1 << 10,
        Register::R11 => 1 << 11,
        Register::R12 => 1 << 12,
        Register::R13 => 1 << 13,
        Register::R14 => 1 << 14,
        Register::R15 => 1 << 15,
        _ => 0,
    }
}

/// Voláteis da SysV (mortos por `call`): rax, rcx, rdx, rsi, rdi, r8–r11.
const CALLER_SAVED: u32 = 0b0000_1111_1100_0111;
const ALL_REGS: u32 = 0xFFFF;

fn transfer(fac: &mut InstructionInfoFactory, ins: &Instruction, flow: &Flow, inp: u32) -> u32 {
    let mut s = inp;
    if ins.mnemonic() == Mnemonic::Mov
        && ins.op_count() == 2
        && ins.op_kind(0) == OpKind::Register
        && ins.op_kind(1) == OpKind::Register
        && ins.op0_register().size() == 8
        && ins.op1_register().size() == 8
    {
        let d = reg_bit(ins.op0_register());
        let src = reg_bit(ins.op1_register());
        return if s & src != 0 { s | d } else { s & !d };
    }
    for u in fac.info(ins).used_registers() {
        if matches!(u.access(), OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite) {
            s &= !reg_bit(u.register());
        }
    }
    if matches!(flow, Flow::Call { .. } | Flow::CallIndirect) {
        s &= !CALLER_SAVED;
    }
    s
}

/// Registradores que contêm o `this` de entrada antes de cada instrução (interseção sobre os
/// predecessores; ponto fixo).
pub fn this_regs(cfg: &FuncCfg, this_reg: Register) -> BTreeMap<u64, u32> {
    let mut fac = InstructionInfoFactory::new();
    let mut preds: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for &a in cfg.insns.keys() {
        for s in cfg.local_succs(a) {
            if cfg.insns.contains_key(&s) {
                preds.entry(s).or_default().push(a);
            }
        }
    }
    let mut inn: BTreeMap<u64, u32> = cfg.insns.keys().map(|&a| (a, ALL_REGS)).collect();
    let mut out: BTreeMap<u64, u32> = cfg.insns.keys().map(|&a| (a, ALL_REGS)).collect();
    let entry_bits = reg_bit(this_reg);
    let mut changed = true;
    let mut rounds = 0;
    while changed && rounds < 1000 {
        changed = false;
        rounds += 1;
        for (&a, ins) in &cfg.insns {
            let mut i = if a == cfg.entry { entry_bits } else { ALL_REGS };
            let ps = preds.get(&a);
            if a != cfg.entry && ps.is_none_or(|p| p.is_empty()) {
                // Sem predecessor local (landing pad sem aresta, alvo só de jump table externa): nada.
                i = 0;
            }
            for p in ps.into_iter().flatten() {
                i &= out[p];
            }
            let o = transfer(&mut fac, ins, &cfg.flow[&a], i);
            if inn[&a] != i || out[&a] != o {
                inn.insert(a, i);
                out.insert(a, o);
                changed = true;
            }
        }
    }
    if changed {
        // Sem ponto fixo (não deveria acontecer: reticulado finito e monótono): nada é `this`.
        inn.values_mut().for_each(|v| *v = 0);
    }
    inn
}

/// Acesso `[this + d]` de uma instrução (operando de memória sem índice cuja base é `this`).
fn this_access(ins: &Instruction, this: u32) -> Option<i64> {
    if matches!(ins.mnemonic(), Mnemonic::Lea | Mnemonic::Nop) || this == 0 {
        return None;
    }
    for k in 0..ins.op_count() {
        if ins.op_kind(k) == OpKind::Memory {
            let b = ins.memory_base();
            if b == Register::None || ins.is_ip_rel_memory_operand() || ins.memory_index() != Register::None || b.size() != 8 {
                return None;
            }
            if reg_bit(b) & this != 0 {
                return Some(ins.memory_displacement64() as i64);
            }
            return None;
        }
    }
    None
}

fn vcall_line(v: &VcallAnn) -> (String, u8) {
    let slot = format!("{VCALL}{} (+0x{:x})", v.slot, v.slot as u64 * 8);
    if let Some(s) = &v.resolved_sig {
        let recv = v.receiver_type.as_deref().map(|r| format!(" | receptor {}", clean(r))).unwrap_or_default();
        return (format!("{slot}: {}{recv} [{}]", clean(s), clean(&v.confidence)), 0);
    }
    if v.candidates.is_empty() {
        return (format!("{slot}: sem candidato [{}]", clean(&v.confidence)), 2);
    }
    let mut seen: Vec<&str> = Vec::new();
    for c in &v.candidates {
        if !seen.contains(&c.as_str()) {
            seen.push(c);
        }
        if seen.len() == 3 {
            break;
        }
    }
    let top: Vec<String> = seen.iter().map(|c| clean(c)).collect();
    let n = v.cand_count.max(v.candidates.len());
    let more = if n > top.len() { format!(" (+{} de {n})", n - top.len()) } else { String::new() };
    (format!("{slot}: candidatos {}{more} [{}]", top.join(" | "), clean(&v.confidence)), 1)
}

fn fnv_text(c: &ConstAnn) -> String {
    let algo = match c.algo.as_str() {
        "fnv1" => "FNV-1",
        "fnv1a" => "FNV-1a",
        a => a,
    };
    // Aspas como em C; o nome nunca termina a linha (segue ` = 0x...`).
    format!("{algo} \"{}\" = 0x{:08x}", clean(&c.name).replace('"', "'"), c.hash)
}

/// Anota `f` (código já levantado de `cfg`) com `ann`. `module`: módulo da função (banner).
/// Devolve as contagens; `f.code` passa a ter só comentários a mais ([`strip`] o devolve).
pub fn annotate_fn(cfg: &FuncCfg, f: &mut LiftedFn, ann: &Annotations, module: Option<&str>) -> AnnStats {
    let mut st = AnnStats::default();
    let method = ann.methods.get(&f.addr);
    let class = method.map(|m| &ann.classes[m.class]);
    let this_at: BTreeMap<u64, u32> = match method {
        Some(m) if m.kind == "certain" || m.kind == "inferred" => this_regs(cfg, if m.sret { Register::RSI } else { Register::RDI }),
        _ => BTreeMap::new(),
    };

    // Comentários por instrução.
    let mut inline: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    let mut extra: BTreeMap<u64, String> = BTreeMap::new();
    let mut accessed: BTreeSet<i64> = BTreeSet::new();
    let mut named: BTreeSet<i64> = BTreeSet::new();
    for (&a, ins) in &cfg.insns {
        if let Some(c) = class
            && let Some(d) = this_access(ins, this_at.get(&a).copied().unwrap_or(0))
            && let Some(fa) = c.fields.get(&d)
        {
            let (t, typed) = field_text(fa, d, c);
            match &fa.name {
                Some(n) if t != "vptr" => {
                    inline.entry(a).or_default().push(format!("this->{} (+{}): {t}", clean(n), hexi(d)));
                    st.field_named += 1;
                    named.insert(d);
                }
                _ => inline.entry(a).or_default().push(format!("this+{}: {t}", hexi(d))),
            }
            if typed {
                st.field_typed += 1;
                accessed.insert(d);
            } else {
                st.field_raw += 1;
            }
        }
        if let Some(c) = ann.consts.get(&a) {
            inline.entry(a).or_default().push(fnv_text(c));
            st.fnv += 1;
        }
        if matches!(cfg.flow.get(&a), Some(Flow::CallIndirect | Flow::JmpIndirect))
            && let Some(v) = ann.vcalls.get(&a)
        {
            let (l, k) = vcall_line(v);
            match k {
                0 => st.vcall_resolved += 1,
                1 => st.vcall_candidates += 1,
                _ => st.vcall_none += 1,
            }
            extra.insert(a, l);
        }
    }

    // Banner.
    let mut banner: Vec<String> = Vec::new();
    if let Some(sig) = ann.sigs.get(&f.addr) {
        banner.push(format!("{BANNER}assinatura: {}", clean(sig)));
    }
    if !banner.is_empty() || class.is_some() || !inline.is_empty() || !extra.is_empty() {
        if let Some(m) = module.filter(|m| !m.is_empty()) {
            banner.push(format!("{BANNER}modulo: {}", clean(m)));
        }
    }
    if let (Some(c), Some(m)) = (class, method) {
        let size = c.sizeof.map(|s| format!(" (sizeof=0x{s:x})")).unwrap_or_default();
        let mut l = format!("{BANNER}classe {}{size} | metodo {}", clean(&c.name), clean(&m.kind));
        if m.sret {
            l.push_str(" (sret: this em rsi)");
        }
        if !named.is_empty() {
            // Com --renames: todos os campos nomeados acessados + os de tipo provado ainda sem nome.
            let all: BTreeSet<i64> = accessed.union(&named).copied().collect();
            let fs: Vec<String> = all
                .iter()
                .map(|d| {
                    let f = &c.fields[d];
                    let t = f.ty.as_deref().map(clean).unwrap_or_else(|| raw_ctype(f));
                    match &f.name {
                        Some(n) => format!("{} (+{}: {t})", clean(n), hexi(*d)),
                        None => format!("+{} {t}", hexi(*d)),
                    }
                })
                .collect();
            let _ = write!(l, " | campos: {}", fs.join(", "));
        } else if !accessed.is_empty() {
            let fs: Vec<String> = accessed.iter().map(|d| format!("+{} {}", hexi(*d), clean(c.fields[d].ty.as_deref().unwrap_or("?")))).collect();
            let _ = write!(l, " | campos provados acessados: {}", fs.join(", "));
        }
        banner.push(l);
        st.class_banners += 1;
    }
    if !banner.is_empty() {
        st.banners += 1;
    }
    if banner.is_empty() && inline.is_empty() && extra.is_empty() {
        return st;
    }

    let mut o = String::with_capacity(f.code.len() + 256 * (1 + extra.len() + inline.len()));
    for l in &banner {
        o.push_str(l);
        o.push('\n');
    }
    for line in f.code.split_inclusive('\n') {
        let addr = line
            .strip_prefix(INSN_LINE)
            .and_then(|r| r.split(':').next())
            .and_then(|h| u64::from_str_radix(h, 16).ok());
        let Some(a) = addr else {
            o.push_str(line);
            continue;
        };
        let body = line.strip_suffix('\n').unwrap_or(line);
        o.push_str(body);
        if let Some(v) = inline.get(&a) {
            for t in v {
                let _ = write!(o, " /* {t} */");
            }
        }
        o.push('\n');
        if let Some(l) = extra.get(&a) {
            let _ = writeln!(o, "        {l}");
        }
    }
    f.code = o;
    st
}

/// Desfaz [`annotate_fn`]: remove as linhas `// [5.1] ` e `// vcall slot ` e os ` /* ... */`
/// acrescentados às linhas `    { // 0x...`. Também devolve ao formato sem anotação o comentário
/// das declarações `extern "C"` do topo do arquivo, que com `--annotate`/`--typed` levam o nome
/// legível: `// aqui: X` → nada, `// manual (src/manual): X` → `// manual (src/manual)`,
/// `// X` → `// outra unidade`.
pub fn strip(code: &str) -> String {
    let mut o = String::with_capacity(code.len());
    for line in code.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with(BANNER) || t.starts_with(VCALL) {
            continue;
        }
        if line.starts_with("extern \"C\" void sc_fn_")
            && let Some(i) = line.find("(CpuCtx *ctx); // ")
        {
            let head = &line[..i + "(CpuCtx *ctx);".len()];
            let c = line[i + "(CpuCtx *ctx); // ".len()..].trim_end_matches('\n');
            o.push_str(head);
            if c.starts_with("manual (src/manual)") {
                o.push_str(" // manual (src/manual)");
            } else if !c.starts_with("aqui: ") {
                o.push_str(" // outra unidade");
            }
            if line.ends_with('\n') {
                o.push('\n');
            }
            continue;
        }
        if line.starts_with(INSN_LINE)
            && let Some(i) = line.find(" /* ")
        {
            o.push_str(&line[..i]);
            if line.ends_with('\n') {
                o.push('\n');
            }
            continue;
        }
        o.push_str(line);
    }
    o
}

/// Anota uma função já levantada reconstruindo seu CFG; confere que [`strip`] devolve o código
/// original (só comentários foram inseridos).
pub fn annotate_lifted(prog: &Program, f: &mut LiftedFn, ann: &Annotations, module: Option<&str>) -> Result<AnnStats> {
    let cfg = cfg::build(prog, f.addr)?;
    let orig = f.code.clone();
    let st = annotate_fn(&cfg, f, ann, module);
    ensure!(strip(&f.code) == orig, "anotação de {:#x} alterou algo além de comentários", f.addr);
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_basico() {
        let j = parse_json(r#"{"a":[1,-2,"x\"yé",true,null],"b":{"c":"0x10"}}"#).unwrap();
        assert_eq!(j.get("a").unwrap().arr().len(), 5);
        assert_eq!(j.get("a").unwrap().arr()[2].str(), Some("x\"y\u{e9}"));
        assert_eq!(j.get("b").unwrap().get("c").unwrap().u64(), Some(16));
        assert!(parse_json("{\"a\":1} x").is_err());
        assert!(parse_json("{\"a\":}").is_err());
        assert_eq!(parse_hex_i("-0x10"), Some(-16));
    }

    #[test]
    fn strip_desfaz() {
        let orig = "// f (guest 0x10)\nextern \"C\" void sc_fn_10(CpuCtx *ctx) {\n    { // 0x10: mov rax, [rdi+8]\n        ctx->rax = 1;\n    }\n}\n";
        let ann = "// [5.1] assinatura: X::f()\n// f (guest 0x10)\nextern \"C\" void sc_fn_10(CpuCtx *ctx) {\n    { // 0x10: mov rax, [rdi+8] /* this+0x8: int* */\n        // vcall slot 1 (+0x8): X::g() [static_type]\n        ctx->rax = 1;\n    }\n}\n";
        assert_eq!(strip(ann), orig);
        assert_eq!(clean("a\\b sc_fn_1\n"), "a?b sc_fn?1?");
    }
}
