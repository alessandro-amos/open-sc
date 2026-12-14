//! Cruzamento dos fatos por função com as assinaturas demangled e as vtables:
//! ABI de cada função (posição de `this`/`sret`/parâmetros nos registradores inteiros),
//! `sizeof` provado (`operator new(N)` → ctor), bases provadas (C2/D2 em ctor/dtor,
//! sobrescrita de vptr), campos `[this+off]` com tipos provados por assinatura, restrições de
//! slots virtuais por receptor (estilo Retypd simplificado) e resolução das chamadas virtuais.

use super::dataflow::{Base, CallF, Facts, Kind, Target, Val};
use super::db::{Db, SubVt};
use super::demangle::{self, ParamAbi, Sig};
use std::collections::{BTreeMap, BTreeSet};

/// Limite de candidatos guardados por receptor (acima disso só a contagem).
pub const MAX_CANDS: usize = 64;

#[derive(Clone, Debug)]
pub struct ArgTy {
    /// Texto C++ do tipo (`GB::cEcoGame*`, `unsigned int`, `this`, `sret`).
    pub text: String,
    /// Classe apontada (ponteiro/referência/`this`).
    pub class: Option<String>,
    /// Escalar embutido (`unsigned int`…).
    pub scalar: Option<String>,
    pub is_this: bool,
    pub is_sret: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MethodKind {
    Free,
    Certain,
    Inferred,
    Ambiguous,
    Thunk,
    NoSig,
}

#[derive(Clone, Debug)]
pub struct FnAbi {
    pub kind: MethodKind,
    pub class: Option<String>,
    pub sret: bool,
    pub args: Vec<Option<ArgTy>>,
    pub complete: bool,
    pub n_int: u8,
}

impl FnAbi {
    pub fn arg(&self, i: u8) -> Option<&ArgTy> {
        self.args.get(i as usize).and_then(|a| a.as_ref())
    }
}

/// Conjuntos globais derivados das assinaturas.
#[derive(Default)]
pub struct TypeEnv {
    pub classes: BTreeSet<String>,
    pub dtor_classes: BTreeSet<String>,
    pub copyctor_classes: BTreeSet<String>,
    pub scopes: BTreeSet<String>,
    pub pointees: BTreeSet<String>,
    pub vfuncs: BTreeSet<u64>,
}

fn is_builtin_name(t: &str) -> bool {
    demangle::builtin_size(t).is_some() || matches!(t, "void" | "long double" | "__int128" | "unsigned __int128")
}

fn valid_class_name(t: &str) -> bool {
    !t.is_empty() && !is_builtin_name(t) && !t.contains('(') && !t.contains('*') && !t.contains('&') && !t.contains('[')
}

impl TypeEnv {
    pub fn build(db: &Db) -> TypeEnv {
        let mut e = TypeEnv::default();
        for s in &db.subvts {
            e.classes.insert(s.class.clone());
            for sl in &s.slots {
                if sl.kind == "func" {
                    if let Some(t) = sl.target {
                        e.vfuncs.insert(t);
                    }
                }
            }
        }
        for f in &db.funcs {
            let Some(sig) = &f.sig else { continue };
            if !sig.scope.is_empty() {
                e.scopes.insert(sig.scope.clone());
            }
            if sig.is_ctor || sig.is_dtor || sig.is_const {
                if valid_class_name(&sig.scope) {
                    e.classes.insert(sig.scope.clone());
                }
            }
            if sig.is_dtor {
                e.dtor_classes.insert(sig.scope.clone());
            }
            if sig.is_ctor && sig.params.len() == 1 {
                let p = &sig.params[0];
                if p == &format!("{} const&", sig.scope) || p == &format!("{}&&", sig.scope) {
                    e.copyctor_classes.insert(sig.scope.clone());
                }
            }
            for p in &sig.params {
                if let ParamAbi::Int { pointee: Some(t), .. } = demangle::classify_param(p) {
                    if valid_class_name(&t) {
                        e.pointees.insert(t.clone());
                        e.classes.insert(t);
                    }
                }
            }
        }
        e
    }
    fn nontrivial(&self, t: &str) -> bool {
        self.dtor_classes.contains(t) || self.copyctor_classes.contains(t)
    }
    fn enum_like(&self, t: &str) -> bool {
        !self.scopes.contains(t) && !self.pointees.contains(t) && !self.classes.contains(t)
    }
    pub fn map_abi(&self, sig: &Sig, this: Option<&str>, sret: bool) -> (Vec<Option<ArgTy>>, bool, u8) {
        let mut v: Vec<Option<ArgTy>> = vec![];
        let push = |v: &mut Vec<Option<ArgTy>>, a: Option<ArgTy>| {
            if v.len() < 6 {
                v.push(a);
            }
        };
        if sret {
            push(&mut v, Some(ArgTy { text: "sret".into(), class: None, scalar: None, is_this: false, is_sret: true }));
        }
        if let Some(c) = this {
            push(&mut v, Some(ArgTy { text: format!("{c}*"), class: Some(c.into()), scalar: None, is_this: true, is_sret: false }));
        }
        let mut complete = true;
        for p in &sig.params {
            match demangle::classify_param(p) {
                ParamAbi::Int { pointee, .. } => {
                    let class = pointee.filter(|t| valid_class_name(t));
                    let scalar = if demangle::builtin_size(p).is_some() { Some(demangle::strip_cv(p).to_string()) } else { None };
                    push(&mut v, Some(ArgTy { text: p.clone(), class, scalar, is_this: false, is_sret: false }));
                }
                ParamAbi::Int2 => {
                    push(&mut v, None);
                    push(&mut v, None);
                }
                ParamAbi::Sse | ParamAbi::Memory => {}
                ParamAbi::ByValue(t) => {
                    if self.nontrivial(&t) {
                        push(&mut v, Some(ArgTy { text: format!("{t} (byval→ptr)"), class: Some(t), scalar: None, is_this: false, is_sret: false }));
                    } else if self.enum_like(&t) {
                        push(&mut v, Some(ArgTy { text: t.clone(), class: None, scalar: None, is_this: false, is_sret: false }));
                    } else {
                        complete = false;
                        break;
                    }
                }
            }
            if v.len() >= 6 {
                break;
            }
        }
        let n = v.len() as u8;
        (v, complete, n)
    }
}

fn high_bit(m: u8) -> i32 {
    if m == 0 { -1 } else { 7 - m.leading_zeros() as i32 }
}

pub fn compute_abi(env: &TypeEnv, db: &Db, fi: usize, facts: &Facts) -> FnAbi {
    let f = &db.funcs[fi];
    let none = FnAbi { kind: MethodKind::NoSig, class: None, sret: false, args: vec![], complete: false, n_int: 0 };
    let Some(sig) = &f.sig else { return none };
    if sig.thunk {
        return FnAbi { kind: MethodKind::Thunk, ..none };
    }
    let used = high_bit(facts.used_args);
    let is_method = valid_class_name(&sig.scope) && env.classes.contains(&sig.scope);
    if !is_method {
        let (args, complete, n) = env.map_abi(sig, None, false);
        let sret = complete && !sig.variadic && n < 6 && used >= n as i32;
        let (args, complete, n) = if sret { env.map_abi(sig, None, true) } else { (args, complete, n) };
        return FnAbi { kind: MethodKind::Free, class: None, sret, args, complete, n_int: n };
    }
    let c = sig.scope.as_str();
    let certain = sig.is_ctor || sig.is_dtor || sig.is_const || env.vfuncs.contains(&f.addr);
    let (args, complete, n) = env.map_abi(sig, Some(c), false);
    let ctor_like = sig.is_ctor || sig.is_dtor;
    let mk = |kind, sret: bool| {
        let (a, cpl, nn) = if sret { env.map_abi(sig, Some(c), true) } else { (args.clone(), complete, n) };
        FnAbi { kind, class: Some(c.to_string()), sret, args: a, complete: cpl, n_int: nn }
    };
    if certain {
        let sret = !ctor_like && complete && !sig.variadic && n < 6 && used >= n as i32;
        return mk(MethodKind::Certain, sret);
    }
    if !complete || sig.variadic {
        return FnAbi { kind: MethodKind::Ambiguous, class: Some(c.into()), sret: false, args: vec![], complete: false, n_int: 0 };
    }
    if used == n as i32 - 1 {
        mk(MethodKind::Inferred, false)
    } else if used >= n as i32 && n < 6 {
        mk(MethodKind::Inferred, true)
    } else {
        FnAbi { kind: MethodKind::Ambiguous, class: Some(c.into()), sret: false, args: vec![], complete: false, n_int: 0 }
    }
}

// ---------------------------------------------------------------- evidências

pub const EV_MEMBER_CTOR: &str = "member_ctor_C1";
pub const EV_MEMBER_DTOR: &str = "member_dtor_D1";
pub const EV_EMBED_C2: &str = "embedded_ctor_C2";
pub const EV_NEW: &str = "store_new_ctor";
pub const EV_STORE_PARAM: &str = "store_param";
pub const EV_VAL_THIS: &str = "value_as_this";
pub const EV_VAL_PARAM: &str = "value_as_param";
pub const EV_ADDR_THIS: &str = "addr_as_this";
pub const EV_ADDR_PARAM: &str = "addr_as_param";
pub const EV_VSLOT_UNIQUE: &str = "vslots_unique";
pub const EV_VSLOT_LUB: &str = "vslots_lub";
pub const EV_VPTR_TRACE: &str = "vptr_trace";

pub fn ev_rank(k: &str) -> u8 {
    match k {
        EV_MEMBER_CTOR => 100,
        EV_MEMBER_DTOR => 95,
        EV_EMBED_C2 => 90,
        EV_NEW => 85,
        EV_VPTR_TRACE => 80,
        EV_STORE_PARAM => 75,
        EV_ADDR_PARAM | EV_ADDR_THIS => 70,
        EV_VAL_PARAM | EV_VAL_THIS => 70,
        EV_VSLOT_UNIQUE => 65,
        EV_VSLOT_LUB => 60,
        _ => 10,
    }
}

#[derive(Clone, Debug, Default)]
pub struct TypeEv {
    pub count: u32,
    pub kinds: BTreeMap<&'static str, u32>,
    pub first_site: u64,
}

impl TypeEv {
    pub fn best_rank(&self) -> u8 {
        self.kinds.keys().map(|k| ev_rank(k)).max().unwrap_or(0)
    }
}

#[derive(Clone, Debug, Default)]
pub struct FieldAgg {
    pub reads: u32,
    pub writes: u32,
    pub widths: BTreeMap<u8, u32>,
    pub kinds: BTreeMap<Kind, u32>,
    pub indexed: u32,
    pub derefs: u32,
    pub via_ptr: u32,
    pub first_site: u64,
    /// tipo C++ → evidências
    pub types: BTreeMap<String, TypeEv>,
    /// sub-vtable gravada no campo (vptr)
    pub vptr: BTreeMap<usize, u32>,
    /// slots virtuais chamados sobre o objeto apontado pelo campo (subobjeto +0)
    pub vslots: BTreeMap<u32, u8>,
    pub vcands: Vec<String>,
    pub vcand_count: usize,
}

impl FieldAgg {
    fn touch(&mut self, site: u64) {
        if self.first_site == 0 || site < self.first_site {
            self.first_site = site;
        }
    }
    pub fn add_type(&mut self, ty: &str, kind: &'static str, site: u64) {
        let e = self.types.entry(ty.to_string()).or_default();
        e.count += 1;
        *e.kinds.entry(kind).or_default() += 1;
        if e.first_site == 0 || site < e.first_site {
            e.first_site = site;
        }
        self.touch(site);
    }
    pub fn width(&self) -> u8 {
        self.widths.iter().max_by_key(|(w, c)| (**c, std::cmp::Reverse(**w))).map(|(w, _)| *w).unwrap_or(0)
    }
    pub fn raw_kind(&self) -> &'static str {
        if self.derefs > 0 && self.width() == 8 {
            return "ptr";
        }
        self.kinds.iter().max_by_key(|(k, c)| (**c, std::cmp::Reverse(**k))).map(|(k, _)| k.name()).unwrap_or("int")
    }
    /// Melhor tipo C++ provado: (tipo, evidência).
    pub fn best_type(&self) -> Option<(&str, &TypeEv)> {
        self.types
            .iter()
            .max_by(|a, b| {
                (a.1.best_rank(), a.1.count).cmp(&(b.1.best_rank(), b.1.count)).then_with(|| b.0.cmp(a.0))
            })
            .map(|(t, e)| (t.as_str(), e))
    }
}

#[derive(Clone, Debug, Default)]
pub struct ClassAgg {
    pub fields: BTreeMap<i64, FieldAgg>,
    /// sizeof → [(site, "C1"/"C2")]
    pub sizeof_ev: BTreeMap<u64, Vec<(u64, &'static str)>>,
    /// (base, offset) → evidências
    pub bases: BTreeMap<(String, i64), BTreeSet<String>>,
    pub methods: Vec<usize>,
    pub modules: BTreeMap<String, u32>,
    pub sources: BTreeMap<String, u32>,
    /// pointee de campo: campo d → (off, largura, tipo, escrita) → contagem
    pub pointee: BTreeMap<i64, BTreeMap<(i64, u8, Kind, bool), u32>>,
    pub estimated_base: Option<(String, usize)>,
}

impl ClassAgg {
    pub fn sizeof(&self) -> Option<u64> {
        self.sizeof_ev.iter().max_by_key(|(s, v)| (v.len(), std::cmp::Reverse(**s))).map(|(s, _)| *s)
    }
    pub fn module(&self) -> Option<&str> {
        self.modules.iter().max_by_key(|(m, c)| (**c, std::cmp::Reverse((*m).clone()))).map(|(m, _)| m.as_str())
    }
    pub fn source(&self) -> Option<&str> {
        self.sources.iter().max_by_key(|(m, c)| (**c, std::cmp::Reverse((*m).clone()))).map(|(m, _)| m.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RKey {
    Field(String, i64, i64),
    Type(String, i64),
    Global(i64, i64),
    GlobalObj(i64),
    Site(u64),
}

#[derive(Clone, Debug)]
pub struct VRec {
    pub func: usize,
    pub site: u64,
    pub slot: u32,
    pub nlb: u8,
    pub nub: u8,
    pub shapes: [Shape; 6],
    pub key: RKey,
    pub stat: Option<usize>,
    pub desc: String,
}

/// Forma factual de um argumento num site de chamada.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Shape {
    Unknown,
    /// Endereço (campo/objeto de pilha/global da imagem/ponteiro tipado).
    Addr,
    /// Inteiro (constante fora da imagem, valor carregado de 1/2/4 bytes).
    Int,
}

/// Restrição acumulada de um slot sobre um receptor.
#[derive(Clone, Copy, Debug)]
pub struct SlotCons {
    pub lb: u8,
    pub ub: u8,
    pub shapes: [Shape; 6],
}

impl SlotCons {
    fn merge(&mut self, r: &VRec) {
        self.lb = self.lb.max(r.nlb);
        self.ub = self.ub.min(r.nub);
        for k in 0..6 {
            if self.shapes[k] != r.shapes[k] {
                self.shapes[k] = if self.shapes[k] == Shape::Unknown || r.shapes[k] == Shape::Unknown {
                    if self.shapes[k] == Shape::Unknown { r.shapes[k] } else { self.shapes[k] }
                } else {
                    Shape::Unknown
                };
            }
        }
    }
}

fn param_is_ptr(at: &ArgTy) -> Option<bool> {
    if at.is_this || at.is_sret || at.class.is_some() {
        return Some(true);
    }
    if at.scalar.is_some() {
        return Some(false);
    }
    match demangle::classify_param(&at.text) {
        ParamAbi::Int { pointee: Some(_), .. } => Some(true),
        ParamAbi::Int { pointee: None, .. } => Some(at.text.contains("(*") || at.text.contains("::*") || at.text.ends_with(']')),
        ParamAbi::ByValue(_) => Some(false),
        _ => None,
    }
}

fn shape_of(v: Val, abi: &FnAbi) -> Shape {
    if let Some((i, _)) = v.as_arg_addr() {
        return match abi.arg(i) {
            Some(at) if param_is_ptr(at) == Some(true) => Shape::Addr,
            _ => Shape::Unknown,
        };
    }
    if v.base == Base::Frame && v.plen == 0 {
        return Shape::Addr;
    }
    if let Some(c) = v.as_const() {
        return if (0x1_0000_0000..0x1_1000_0000).contains(&c) {
            Shape::Addr
        } else if c != 0 && (0..0x1_0000_0000).contains(&c) {
            Shape::Int
        } else {
            Shape::Unknown
        };
    }
    if matches!(v.lw, 1 | 2 | 4) {
        return Shape::Int;
    }
    Shape::Unknown
}

#[derive(Clone, Debug)]
pub struct KeyRes {
    /// Candidatos (tipos dinâmicos concretos; truncado em `MAX_CANDS`).
    pub cands: Vec<usize>,
    pub count: usize,
    pub how: &'static str,
    /// Tipo estático resolvido (candidato único ou LUB).
    pub stat: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct VcallOut {
    pub slot: u32,
    pub receiver: String,
    pub static_type: Option<String>,
    pub candidates: Vec<String>,
    pub cand_count: usize,
    pub resolved_sig: Option<String>,
    pub target: Option<u64>,
    pub confidence: &'static str,
    pub func: usize,
}

#[derive(Default, Debug)]
pub struct Stats {
    pub funcs: usize,
    pub insns: u64,
    pub truncated: usize,
    pub kind_counts: BTreeMap<&'static str, usize>,
    pub sret_funcs: usize,
    pub vcall_sites: usize,
    pub vcall_by_conf: BTreeMap<&'static str, usize>,
    pub sizeof_sites: usize,
    pub trace_sites: usize,
    pub trace_narrowed_keys: usize,
}

pub struct Model {
    pub env: TypeEnv,
    pub abis: Vec<FnAbi>,
    pub classes: BTreeMap<String, ClassAgg>,
    pub vcalls: BTreeMap<u64, VcallOut>,
    pub keys: BTreeMap<RKey, KeyRes>,
    pub ancestors: BTreeMap<String, BTreeMap<String, i64>>,
    pub stats: Stats,
}

fn ctor_kind(mangled: &str) -> &'static str {
    if mangled.contains("C1E") || mangled.contains("C1I") {
        "C1"
    } else if mangled.contains("C2E") || mangled.contains("C2I") {
        "C2"
    } else {
        "C?"
    }
}
fn dtor_kind(mangled: &str) -> &'static str {
    if mangled.contains("D1E") || mangled.contains("D1I") {
        "D1"
    } else if mangled.contains("D2E") || mangled.contains("D2I") {
        "D2"
    } else if mangled.contains("D0E") {
        "D0"
    } else {
        "D?"
    }
}

fn is_operator_new(sig: &Sig) -> bool {
    sig.method == "operator new" && sig.params.first().is_some_and(|p| p == "unsigned long")
}

struct Builder<'a> {
    db: &'a Db,
    facts: &'a [Facts],
    m: Model,
    vrecs: Vec<VRec>,
    trace: BTreeMap<u64, BTreeSet<u64>>,
    /// (classe derivada) → (base, offset) com evidência factual (para o grafo)
    edges: BTreeMap<String, BTreeSet<(String, i64)>>,
}

impl<'a> Builder<'a> {
    fn class(&mut self, c: &str) -> &mut ClassAgg {
        if !self.m.classes.contains_key(c) {
            self.m.classes.insert(c.to_string(), ClassAgg::default());
        }
        self.m.classes.get_mut(c).unwrap()
    }
    fn field(&mut self, c: &str, off: i64) -> &mut FieldAgg {
        self.class(c).fields.entry(off).or_default()
    }
    fn add_base(&mut self, d: &str, b: &str, off: i64, ev: String) {
        if d == b {
            return;
        }
        self.class(d).bases.entry((b.to_string(), off)).or_default().insert(ev);
        self.edges.entry(d.to_string()).or_default().insert((b.to_string(), off));
    }

    /// Evidência de tipo de um argumento passado a uma função de assinatura conhecida.
    fn arg_evidence(&mut self, fabi_cls: &[Option<String>], v: Val, at: &ArgTy, callee: Option<(&Sig, &str)>, site: u64, curfn_sig: Option<&Sig>) {
        if at.is_sret {
            return;
        }
        if let Some((i, d)) = v.as_arg_addr() {
            let Some(Some(p)) = fabi_cls.get(i as usize).cloned() else { return };
            if !(0..0x100000).contains(&d) {
                return;
            }
            if at.is_this {
                let Some((gs, gname)) = callee else { return };
                let k = gs.scope.clone();
                if gs.is_ctor {
                    let ck = ctor_kind(gname);
                    if k == p && d == 0 {
                        return;
                    }
                    let in_own_ctor = curfn_sig.is_some_and(|s| s.scope == p && (s.is_ctor || s.is_dtor));
                    if ck == "C2" && in_own_ctor && self.is_base_slot(&p, &k, d) {
                        self.add_base(&p, &k, d, format!("ctor_C2@{site:#x}"));
                    } else if ck == "C1" {
                        self.field(&p, d).add_type(&k, EV_MEMBER_CTOR, site);
                    } else if d != 0 || !self.db.class_subs.contains_key(&p) {
                        self.field(&p, d).add_type(&k, EV_EMBED_C2, site);
                    }
                } else if gs.is_dtor {
                    let dk = dtor_kind(gname);
                    if k == p && d == 0 {
                        return;
                    }
                    let in_own_dtor = curfn_sig.is_some_and(|s| s.scope == p && s.is_dtor);
                    if dk == "D2" && in_own_dtor && self.is_base_slot(&p, &k, d) {
                        self.add_base(&p, &k, d, format!("dtor_D2@{site:#x}"));
                    } else if d != 0 || !self.db.class_subs.contains_key(&p) {
                        self.field(&p, d).add_type(&k, EV_MEMBER_DTOR, site);
                    }
                } else if d != 0 {
                    self.field(&p, d).add_type(&k, EV_ADDR_THIS, site);
                } else if k != p {
                    self.upcast(&p, &k, site);
                }
            } else if let Some(t) = &at.class {
                if d != 0 {
                    self.field(&p, d).add_type(t, EV_ADDR_PARAM, site);
                } else if t != &p {
                    self.upcast(&p, t, site);
                }
            }
            return;
        }
        if let Base::Arg(i) = v.base {
            if v.plen == 1 && v.add == 0 {
                let Some(Some(p)) = fabi_cls.get(i as usize).cloned() else { return };
                let d = v.path[0];
                if !(0..0x100000).contains(&d) {
                    return;
                }
                if v.lw == 8 && (at.is_this || at.class.is_some()) {
                    let t = if at.is_this { callee.map(|(s, _)| s.scope.clone()) } else { at.class.clone() };
                    if let Some(t) = t {
                        let kind = if at.is_this { EV_VAL_THIS } else { EV_VAL_PARAM };
                        self.field(&p, d).add_type(&format!("{t}*"), kind, site);
                    }
                } else if let Some(s) = &at.scalar {
                    if demangle::builtin_size(s) == Some(v.lw) {
                        self.field(&p, d).add_type(s, EV_VAL_PARAM, site);
                    }
                }
            }
        }
    }

    /// C2/D2 também são chamados para membros (o Clang usa C2/D2 quando equivalem a C1/D1),
    /// então só provam base se ambas as classes forem polimórficas e a derivada tiver vptr em
    /// `d` (sub-vtable com esse deslocamento; `d == 0` é a primária).
    fn is_base_slot(&self, p: &str, k: &str, d: i64) -> bool {
        self.db.class_subs.contains_key(k) && self.db.sub_of_class(p, d).is_some()
    }

    fn upcast(&mut self, p: &str, k: &str, site: u64) {
        // conversão implícita de `this` (offset 0) para `K*`: K é base de P (ou o próprio P)
        let (Some(ps), Some(ks)) = (self.db.sub_of_class(p, 0), self.db.sub_of_class(k, 0)) else { return };
        if self.db.subvts[ks].slots.len() <= self.db.subvts[ps].slots.len() {
            self.class(p).bases.entry((k.to_string(), 0)).or_default().insert(format!("upcast@{site:#x}"));
            self.edges.entry(p.to_string()).or_default().insert((k.to_string(), 0));
        }
    }

    fn pass_functions(&mut self) {
        let db = self.db;
        for fi in 0..db.funcs.len() {
            let f = &db.funcs[fi];
            let facts = &self.facts[fi];
            let abi = self.m.abis[fi].clone();
            let sig = f.sig.as_ref();
            if let (Some(c), MethodKind::Certain | MethodKind::Inferred | MethodKind::Ambiguous) = (&abi.class, abi.kind) {
                let ca = self.class(c);
                ca.methods.push(fi);
                *ca.modules.entry(f.module.clone()).or_default() += 1;
                if !f.source.is_empty() {
                    *ca.sources.entry(f.source.clone()).or_default() += 1;
                }
            }
            let cls: Vec<Option<String>> = abi.args.iter().map(|a| a.as_ref().and_then(|a| a.class.clone())).collect();
            let call_at: BTreeMap<u64, &CallF> = facts.calls.iter().map(|c| (c.site, c)).collect();
            // (a) operator new → ctor
            let mut new_class: BTreeMap<u64, String> = BTreeMap::new();
            for c in &facts.calls {
                let Target::Direct(t) = c.target else { continue };
                let Some(g) = db.func_at(t) else { continue };
                let Some(gs) = &g.sig else { continue };
                if !gs.is_ctor {
                    continue;
                }
                let Some(v) = c.arg(0) else { continue };
                let Base::Ret(s) = v.base else { continue };
                if v.plen != 0 || v.add != 0 {
                    continue;
                }
                let Some(nc) = call_at.get(&s) else { continue };
                let is_new = match &nc.target {
                    Target::Direct(t2) => db.func_at(*t2).and_then(|g2| g2.sig.as_ref()).is_some_and(is_operator_new),
                    Target::Import(n) => db.dem.get(n).and_then(|d| demangle::parse_sig(d)).is_some_and(|s| is_operator_new(&s)),
                    _ => false,
                };
                if !is_new {
                    continue;
                }
                if let Some(n) = nc.arg(0).and_then(|v| v.as_const()) {
                    if n > 0 && n < 0x1000_0000 {
                        let ck = ctor_kind(&g.name);
                        let k = gs.scope.clone();
                        self.class(&k).sizeof_ev.entry(n as u64).or_default().push((c.site, ck));
                        self.m.stats.sizeof_sites += 1;
                        new_class.insert(s, k);
                    }
                }
            }
            // (b) chamadas diretas: ctor/dtor de membros e bases, tipos por assinatura
            for c in &facts.calls {
                let Target::Direct(t) = c.target else { continue };
                let Some(&gi) = db.by_addr.get(&t) else { continue };
                let g = &db.funcs[gi];
                let Some(gs) = &g.sig else { continue };
                let gabi = self.m.abis[gi].clone();
                if gabi.args.is_empty() {
                    continue;
                }
                for &(j, v) in &c.args {
                    if let Some(at) = gabi.arg(j) {
                        let at = at.clone();
                        self.arg_evidence(&cls, v, &at, Some((gs, &g.name)), c.site, sig);
                    }
                }
            }
            // (c) stores
            for s in &facts.stores {
                let Some((i, 0)) = s.base.as_arg_addr() else { continue };
                let Some(Some(p)) = cls.get(i as usize).cloned() else { continue };
                if !(0..0x100000).contains(&s.off) {
                    continue;
                }
                if let Some(c) = s.src.as_const() {
                    if s.width == 8 {
                        if let Some(&sub) = db.point_to_sub.get(&(c as u64)) {
                            *self.field(&p, s.off).vptr.entry(sub).or_default() += 1;
                            self.field(&p, s.off).touch(s.site);
                            let sv = &db.subvts[sub];
                            let in_ctor = sig.is_some_and(|g| g.scope == p && g.is_ctor);
                            if in_ctor && sv.class != p && db.sub_of_class(&p, s.off).is_some() {
                                let (b, bo) = (sv.class.clone(), s.off - sv.sub_off);
                                self.add_base(&p, &b, bo, format!("vptr_overwrite@{:#x}", s.site));
                            }
                        }
                    }
                    continue;
                }
                match s.src.base {
                    Base::Arg(k) if s.src.plen == 0 && s.src.add == 0 => {
                        if let Some(at) = abi.arg(k) {
                            if at.is_sret {
                                continue;
                            }
                            if let Some(t) = &at.class {
                                if s.width == 8 {
                                    let ty = format!("{t}*");
                                    self.field(&p, s.off).add_type(&ty, EV_STORE_PARAM, s.site);
                                }
                            } else if let Some(sc) = &at.scalar {
                                if demangle::builtin_size(sc) == Some(s.width) {
                                    let sc = sc.clone();
                                    self.field(&p, s.off).add_type(&sc, EV_STORE_PARAM, s.site);
                                }
                            }
                        }
                    }
                    Base::Ret(site2) if s.src.plen == 0 && s.src.add == 0 && s.width == 8 => {
                        if let Some(k) = new_class.get(&site2) {
                            let ty = format!("{k}*");
                            self.field(&p, s.off).add_type(&ty, EV_NEW, s.site);
                        }
                    }
                    _ => {}
                }
            }
            // (d) acessos
            for a in &facts.accs {
                let Base::Arg(i) = a.base.base else { continue };
                let Some(Some(p)) = cls.get(i as usize).cloned() else { continue };
                match a.base.plen {
                    0 => {
                        if !(0..0x100000).contains(&a.off) {
                            continue;
                        }
                        let fa = self.field(&p, a.off);
                        fa.touch(a.site);
                        if a.write {
                            fa.writes += 1;
                        } else {
                            fa.reads += 1;
                        }
                        *fa.widths.entry(a.width).or_default() += 1;
                        *fa.kinds.entry(a.kind).or_default() += 1;
                        if a.indexed {
                            fa.indexed += 1;
                        }
                    }
                    1 => {
                        let d = a.base.path[0];
                        if !(0..0x100000).contains(&d) {
                            continue;
                        }
                        self.field(&p, d).derefs += 1;
                        if !a.indexed && (0..0x100000).contains(&a.off) {
                            *self.class(&p).pointee.entry(d).or_default().entry((a.off, a.width, a.kind, a.write)).or_default() += 1;
                        }
                    }
                    _ => {
                        let d = a.base.path[0];
                        if (0..0x100000).contains(&d) {
                            self.field(&p, d).derefs += 1;
                        }
                    }
                }
            }
            // (e) chamadas virtuais
            for c in &facts.calls {
                let Target::Virtual { obj, disp } = c.target else { continue };
                if disp < 0 || disp % 8 != 0 || disp > 0x4000 {
                    continue;
                }
                let slot = (disp / 8) as u32;
                let nlb = c.n_args_lb();
                let nub = c.n_args_ub().unwrap_or(u8::MAX);
                let mut shapes = [Shape::Unknown; 6];
                for &(j, v) in &c.args {
                    if j >= 1 && (j < nlb || c.def & (1 << j) != 0) {
                        shapes[j as usize] = shape_of(v, &abi);
                    }
                }
                let (key, stat, desc) = match obj.base {
                    Base::Arg(i) if obj.plen == 0 => match cls.get(i as usize).cloned().flatten() {
                        Some(p) => {
                            let stat = db.sub_of_class(&p, obj.add);
                            let d = if obj.add == 0 { format!("arg{i}:{p}*") } else { format!("arg{i}:{p}*+{:#x}", obj.add) };
                            (RKey::Type(p, obj.add), stat, d)
                        }
                        None => (RKey::Site(c.site), None, obj.describe()),
                    },
                    Base::Arg(i) if obj.plen == 1 => match cls.get(i as usize).cloned().flatten() {
                        Some(p) => {
                            let d = obj.path[0];
                            let desc = if obj.add == 0 { format!("{p}::+{d:#x}") } else { format!("{p}::+{d:#x} (sub +{:#x})", obj.add) };
                            (RKey::Field(p, d, obj.add), None, desc)
                        }
                        None => (RKey::Site(c.site), None, obj.describe()),
                    },
                    Base::Abs if obj.plen == 1 => (RKey::Global(obj.path[0], obj.add), None, format!("*[{:#x}]+{:#x}", obj.path[0], obj.add)),
                    Base::Abs if obj.plen == 0 => (RKey::GlobalObj(obj.add), None, format!("obj@{:#x}", obj.add)),
                    _ => (RKey::Site(c.site), None, obj.describe()),
                };
                self.vrecs.push(VRec { func: fi, site: c.site, slot, nlb, nub, shapes, key, stat, desc });
            }
        }
    }

    fn build_ancestors(&mut self) {
        let mut anc: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
        for d in self.edges.keys() {
            let mut seen: BTreeMap<String, i64> = BTreeMap::new();
            let mut stack: Vec<(String, i64)> = vec![(d.clone(), 0)];
            while let Some((c, o)) = stack.pop() {
                if let Some(es) = self.edges.get(&c) {
                    for (b, bo) in es {
                        if b != d && !seen.contains_key(b) {
                            seen.insert(b.clone(), o + bo);
                            stack.push((b.clone(), o + bo));
                        }
                    }
                }
            }
            anc.insert(d.clone(), seen);
        }
        self.m.ancestors = anc;
    }

    /// Base estimada por prefixo de vtable primária.
    fn estimate_bases(&mut self) {
        let db = self.db;
        let prim: Vec<(String, usize)> =
            db.class_subs.iter().filter_map(|(c, subs)| subs.iter().find(|&&s| db.subvts[s].sub_off == 0).map(|&s| (c.clone(), s))).collect();
        let local = |s: &super::db::Slot| -> Option<String> {
            if s.kind != "func" {
                return None;
            }
            db.func_at(s.target?).and_then(|f| f.sig.as_ref()).map(|g| g.local())
        };
        let locals: Vec<Vec<Option<String>>> = prim.iter().map(|(_, s)| db.subvts[*s].slots.iter().map(local).collect()).collect();
        for (di, (dc, ds)) in prim.iter().enumerate() {
            let dv = &db.subvts[*ds];
            let mut best: Option<(usize, &str)> = None;
            for (bi, (bc, bs)) in prim.iter().enumerate() {
                if bi == di {
                    continue;
                }
                let bv = &db.subvts[*bs];
                let lb = bv.slots.len();
                if lb < 3 || lb > dv.slots.len() || best.is_some_and(|(l, n)| lb < l || lb == l && bc.as_str() > n) {
                    continue;
                }
                let mut concrete = 0;
                let mut ok = true;
                for k in 0..lb {
                    let (b, d) = (&bv.slots[k], &dv.slots[k]);
                    let same = b.kind == d.kind && b.target == d.target && b.symbol == d.symbol;
                    let pure = b.kind == "import";
                    let lb_ = &locals[bi][k];
                    let ld_ = &locals[di][k];
                    let same_local = lb_.is_some() && lb_ == ld_;
                    if same || same_local {
                        if !lb_.as_deref().is_some_and(|l| l.starts_with("~")) && b.kind == "func" {
                            concrete += 1;
                        }
                    } else if !pure {
                        ok = false;
                        break;
                    }
                }
                if ok && concrete > 0 {
                    best = Some((lb, bc.as_str()));
                }
            }
            if let Some((l, b)) = best {
                let b = b.to_string();
                self.class(dc).estimated_base = Some((b, l));
            }
        }
    }

    fn is_anc(&self, a: &str, d: &str) -> Option<i64> {
        if a == d {
            return Some(0);
        }
        self.m.ancestors.get(d).and_then(|m| m.get(a)).copied()
    }

    fn slot_ok(&self, sub: &SubVt, slot: u32, c: &SlotCons) -> bool {
        let Some(s) = sub.slots.get(slot as usize) else { return false };
        match s.kind.as_str() {
            "func" => {
                let Some(&gi) = s.target.and_then(|t| self.db.by_addr.get(&t)) else { return true };
                let a = &self.m.abis[gi];
                if !a.complete {
                    return true;
                }
                let variadic = self.db.funcs[gi].sig.as_ref().is_some_and(|g| g.variadic);
                if a.n_int < c.lb || !variadic && a.n_int < 6 && a.n_int > c.ub {
                    return false;
                }
                for k in 1..6 {
                    let Some(at) = a.arg(k as u8) else { continue };
                    match (c.shapes[k], param_is_ptr(at)) {
                        (Shape::Addr, Some(false)) | (Shape::Int, Some(true)) => return false,
                        _ => {}
                    }
                }
                true
            }
            "import" => true,
            _ => false,
        }
    }

    /// Nome estático do subobjeto: a classe (sub +0) ou sua base provada nesse deslocamento.
    fn static_name(&self, sub: usize) -> String {
        let s = &self.db.subvts[sub];
        if s.sub_off == 0 {
            return s.class.clone();
        }
        if let Some(ca) = self.m.classes.get(&s.class) {
            if let Some(((b, _), _)) = ca.bases.iter().find(|((_, o), _)| *o == s.sub_off) {
                return b.clone();
            }
        }
        format!("{}@+{:#x}", s.class, s.sub_off)
    }

    fn resolve_vcalls(&mut self) {
        let db = self.db;
        // restrições por receptor
        let mut cons: BTreeMap<RKey, BTreeMap<u32, SlotCons>> = BTreeMap::new();
        for r in &self.vrecs {
            if r.stat.is_none() {
                cons.entry(r.key.clone())
                    .or_default()
                    .entry(r.slot)
                    .or_insert(SlotCons { lb: 0, ub: u8::MAX, shapes: [Shape::Unknown; 6] })
                    .merge(r);
            }
        }
        // subs ordenadas por tamanho decrescente para corte rápido
        let mut by_len: Vec<usize> = (0..db.subvts.len()).collect();
        by_len.sort_by_key(|&s| (std::cmp::Reverse(db.subvts[s].slots.len()), s));
        // observações do trace de vptr por receptor
        let mut key_obs: BTreeMap<RKey, BTreeSet<usize>> = BTreeMap::new();
        for r in &self.vrecs {
            if let Some(vs) = self.trace.get(&r.site) {
                for v in vs {
                    if let Some(&s) = db.point_to_sub.get(v) {
                        key_obs.entry(r.key.clone()).or_default().insert(s);
                    }
                }
            }
        }
        self.m.stats.trace_sites = self.vrecs.iter().filter(|r| self.trace.contains_key(&r.site)).count();
        let mut keys: BTreeMap<RKey, KeyRes> = BTreeMap::new();
        let is_pure = |sl: &super::db::Slot| {
            sl.kind == "import" && sl.symbol.as_deref().is_some_and(|n| n.contains("pure_virtual") || n.contains("deleted_virtual"))
        };
        for (key, cs) in &cons {
            let maxslot = *cs.keys().max().unwrap();
            let mut conc = vec![];
            let mut pure = vec![];
            for &s in &by_len {
                let sv = &db.subvts[s];
                if sv.slots.len() <= maxslot as usize {
                    break;
                }
                if cs.iter().all(|(&sl, c)| self.slot_ok(sv, sl, c)) {
                    if cs.keys().all(|&sl| !is_pure(&sv.slots[sl as usize])) {
                        conc.push(s);
                    } else {
                        pure.push(s);
                    }
                }
            }
            // o tipo dinâmico é concreto: interfaces puras só valem como tipo estático (LUB)
            let mut cands = if conc.is_empty() { pure } else { conc };
            cands.sort_unstable();
            let mut count = cands.len();
            let mut how: &'static str = if count == 1 { "unique" } else if count == 0 { "none" } else { "multi" };
            if let Some(obs) = key_obs.get(key) {
                let inter: Vec<usize> = cands.iter().copied().filter(|s| obs.contains(s)).collect();
                if !inter.is_empty() && (inter.len() < cands.len() || count > 1) {
                    self.m.stats.trace_narrowed_keys += 1;
                    count = inter.len();
                    cands = inter;
                    how = if count == 1 { "trace" } else { "multi" };
                }
            }
            let mut stat = (count == 1).then(|| cands[0]);
            if count > 1 && count <= MAX_CANDS {
                // menor ancestral comum (mais derivado) dos candidatos, com os slots usados
                let c0 = &db.subvts[cands[0]];
                let mut opts: Vec<(usize, usize)> = vec![]; // (profundidade, sub)
                let mut try_x = |x: usize| {
                    let xv = &db.subvts[x];
                    if xv.slots.len() <= maxslot as usize {
                        return;
                    }
                    let ok = cands.iter().all(|&o| {
                        let ov = &db.subvts[o];
                        o == x || self.is_anc(&xv.class, &ov.class).is_some_and(|q| q + xv.sub_off == ov.sub_off)
                    });
                    if ok {
                        let depth = self.m.ancestors.get(&xv.class).map(|m| m.len()).unwrap_or(0);
                        opts.push((depth, x));
                    }
                };
                try_x(cands[0]);
                if let Some(anc) = self.m.ancestors.get(&c0.class) {
                    for (a, q) in anc {
                        if let Some(x) = db.sub_of_class(a, c0.sub_off - q) {
                            try_x(x);
                        }
                    }
                }
                opts.sort_by_key(|&(d, x)| (std::cmp::Reverse(d), x));
                if let Some(&(_, x)) = opts.first() {
                    stat = Some(x);
                    how = "lub";
                }
            }
            if cands.len() > MAX_CANDS {
                cands.truncate(MAX_CANDS);
            }
            keys.insert(key.clone(), KeyRes { cands, count, how, stat });
        }
        // tipos de campos por restrição
        for (key, kr) in &keys {
            let RKey::Field(p, d, k) = key else { continue };
            let (cands, n, how) = (&kr.cands, &kr.count, &kr.how);
            let names: Vec<String> = cands.iter().map(|&s| self.static_name(s)).collect();
            let stat_name = kr.stat.map(|s| self.static_name(s));
            let ev = match *how {
                "lub" => EV_VSLOT_LUB,
                "trace" => EV_VPTR_TRACE,
                _ => EV_VSLOT_UNIQUE,
            };
            let first_site = self.vrecs.iter().filter(|r| &r.key == key).map(|r| r.site).min().unwrap_or(0);
            let slots: BTreeMap<u32, u8> = cons.get(key).map(|m| m.iter().map(|(k, c)| (*k, c.lb)).collect()).unwrap_or_default();
            let fa = self.field(p, *d);
            if *k == 0 {
                fa.vslots = slots;
                fa.vcands = names.clone();
                fa.vcand_count = *n;
            }
            if let (Some(sn), 0) = (stat_name, *k) {
                fa.add_type(&format!("{sn}*"), ev, first_site);
            }
        }
        // saída por site
        let mut out: BTreeMap<u64, VcallOut> = BTreeMap::new();
        let vrecs = std::mem::take(&mut self.vrecs);
        for r in &vrecs {
            let mut stat_sub = r.stat;
            let (cands, n, conf): (Vec<usize>, usize, &'static str) = match r.stat {
                Some(s) => (vec![s], 1, "static_type"),
                None => match keys.get(&r.key) {
                    Some(KeyRes { cands: c, count: n, how, stat }) => {
                        stat_sub = *stat;
                        let conf = match (*how, &r.key) {
                            ("unique", RKey::Site(_)) => "local_unique",
                            ("unique", _) => "receiver_unique",
                            ("lub", _) => "receiver_lub",
                            ("trace", _) => "vptr_trace",
                            ("none", _) => "none",
                            _ => "multi",
                        };
                        (c.clone(), *n, conf)
                    }
                    None => (vec![], 0, "none"),
                },
            };
            // assinatura resolvida: alvos dos candidatos nesse slot
            let mut targets: BTreeSet<Option<u64>> = BTreeSet::new();
            let mut locals: BTreeSet<String> = BTreeSet::new();
            for &s in &cands {
                if let Some(sl) = db.subvts[s].slots.get(r.slot as usize) {
                    targets.insert(if sl.kind == "func" { sl.target } else { None });
                    if sl.kind == "func" {
                        if let Some(g) = sl.target.and_then(|t| db.func_at(t)).and_then(|f| f.sig.as_ref()) {
                            locals.insert(g.local());
                        }
                    }
                }
            }
            let mut conf = conf;
            let mut target = None;
            let mut resolved_sig = None;
            let complete = cands.len() == n;
            if complete && targets.len() == 1 {
                if let Some(Some(t)) = targets.iter().next() {
                    target = Some(*t);
                    resolved_sig = Some(db.slot_sig(&db.subvts[cands[0]].slots[r.slot as usize]));
                }
            }
            if resolved_sig.is_none() && complete && locals.len() == 1 && !cands.is_empty() {
                let base = match stat_sub {
                    Some(s) => self.static_name(s),
                    None => "*".into(),
                };
                resolved_sig = Some(format!("{base}::{}", locals.iter().next().unwrap().trim_start_matches("::")));
            }
            // slot puro em tipo estático: implementações nas classes derivadas
            if resolved_sig.is_none() && conf == "static_type" {
                if let Some(s) = cands.first() {
                    let sv = &db.subvts[*s];
                    let mut impls: BTreeSet<String> = BTreeSet::new();
                    let mut impl_t: BTreeSet<u64> = BTreeSet::new();
                    for (d, anc) in &self.m.ancestors {
                        let Some(&q) = anc.get(&sv.class) else { continue };
                        let Some(ds) = db.sub_of_class(d, q + sv.sub_off) else { continue };
                        if let Some(sl) = db.subvts[ds].slots.get(r.slot as usize) {
                            if sl.kind == "func" {
                                if let Some(g) = sl.target.and_then(|t| db.func_at(t)).and_then(|f| f.sig.as_ref()) {
                                    impls.insert(g.local());
                                    impl_t.insert(sl.target.unwrap());
                                }
                            }
                        }
                    }
                    if impls.len() == 1 {
                        resolved_sig = Some(format!("{}::{} [puro; impl. em derivadas]", sv.class, impls.iter().next().unwrap().trim_start_matches("::")));
                        if impl_t.len() == 1 {
                            target = impl_t.iter().next().copied();
                        }
                        conf = "static_type_pure_impl";
                    }
                }
            }
            let candidates: Vec<String> = cands.iter().map(|&s| self.static_name(s)).collect();
            out.insert(
                r.site,
                VcallOut { slot: r.slot, receiver: r.desc.clone(), static_type: stat_sub.map(|s| self.static_name(s)), candidates, cand_count: n, resolved_sig, target, confidence: conf, func: r.func },
            );
        }
        // evidência de tipos dos argumentos de chamadas virtuais com alvo único
        for r in &vrecs {
            let Some(o) = out.get(&r.site) else { continue };
            let Some(t) = o.target else { continue };
            let Some(&gi) = db.by_addr.get(&t) else { continue };
            let g = &db.funcs[gi];
            let Some(gs) = g.sig.clone() else { continue };
            let gabi = self.m.abis[gi].clone();
            let fabi = self.m.abis[r.func].clone();
            let cls: Vec<Option<String>> = fabi.args.iter().map(|a| a.as_ref().and_then(|a| a.class.clone())).collect();
            let call = self.facts[r.func].calls.iter().find(|c| c.site == r.site).cloned();
            let Some(call) = call else { continue };
            let cursig = db.funcs[r.func].sig.clone();
            for &(j, v) in &call.args {
                if let Some(at) = gabi.arg(j) {
                    if at.is_this {
                        continue;
                    }
                    let at = at.clone();
                    self.arg_evidence(&cls, v, &at, Some((&gs, &g.name)), r.site, cursig.as_ref());
                }
            }
        }
        for o in out.values() {
            *self.m.stats.vcall_by_conf.entry(o.confidence).or_default() += 1;
        }
        self.m.stats.vcall_sites = out.len();
        self.m.vcalls = out;
        self.m.keys = keys;
    }

    /// Acessos através de campos-ponteiro com classe provada viram campos da classe apontada.
    fn propagate_pointees(&mut self) {
        let mut adds: Vec<(String, i64, u8, Kind, bool, u32)> = vec![];
        for ca in self.m.classes.values() {
            for (d, accs) in &ca.pointee {
                let Some(fa) = ca.fields.get(d) else { continue };
                let Some((t, ev)) = fa.best_type() else { continue };
                if ev.best_rank() < 60 {
                    continue;
                }
                let Some(k) = t.strip_suffix('*') else { continue };
                if k.contains('@') || !self.m.env.classes.contains(k) {
                    continue;
                }
                for (&(off, w, kind, wr), &n) in accs {
                    adds.push((k.to_string(), off, w, kind, wr, n));
                }
            }
        }
        for (k, off, w, kind, wr, n) in adds {
            let fa = self.field(&k, off);
            fa.via_ptr += n;
            if wr {
                fa.writes += n;
            } else {
                fa.reads += n;
            }
            *fa.widths.entry(w).or_default() += n;
            *fa.kinds.entry(kind).or_default() += n;
        }
    }
}

pub fn build(db: &Db, facts: &[Facts], trace: BTreeMap<u64, BTreeSet<u64>>) -> Model {
    let env = TypeEnv::build(db);
    let abis: Vec<FnAbi> = (0..db.funcs.len()).map(|i| compute_abi(&env, db, i, &facts[i])).collect();
    let mut stats = Stats { funcs: db.funcs.len(), ..Default::default() };
    for (a, f) in abis.iter().zip(facts) {
        stats.insns += f.insns as u64;
        stats.truncated += f.truncated as usize;
        let k = match a.kind {
            MethodKind::Free => "free",
            MethodKind::Certain => "method_certain",
            MethodKind::Inferred => "method_inferred",
            MethodKind::Ambiguous => "method_ambiguous",
            MethodKind::Thunk => "thunk",
            MethodKind::NoSig => "no_sig",
        };
        *stats.kind_counts.entry(k).or_default() += 1;
        stats.sret_funcs += a.sret as usize;
    }
    let m = Model { env, abis, classes: BTreeMap::new(), vcalls: BTreeMap::new(), keys: BTreeMap::new(), ancestors: BTreeMap::new(), stats };
    let mut b = Builder { db, facts, m, vrecs: vec![], trace, edges: BTreeMap::new() };
    for c in b.m.env.classes.clone() {
        b.class(&c);
    }
    b.pass_functions();
    b.build_ancestors();
    b.estimate_bases();
    b.resolve_vcalls();
    b.propagate_pointees();
    b.m
}
