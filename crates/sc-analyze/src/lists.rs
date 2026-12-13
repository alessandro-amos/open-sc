//! Fase 0: listas fechadas — imports de dado (D3), imports que recebem callback (D4) e funções
//! para override de plataforma (D8).

use crate::audit::{Ctx, FuncMeta};
use crate::cfg::{Code, FuncInfo, writes_reg};
use crate::macho::Image;
use anyhow::Result;
use iced_x86::{FlowControl, Mnemonic, OpKind, Register};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ImportKind {
    Func,
    Data(String),
    Absent,
}

/// Classifica cada import como função ou dado consultando o host: `dlsym` + seção que contém o
/// endereço (instruções → função). Para a dylib x86_64 do bundle, lê o arquivo.
pub fn probe_imports(img: &Image, names: &[(String, String)]) -> BTreeMap<String, ImportKind> {
    let mut out = BTreeMap::new();
    for d in &img.dylibs {
        if d.starts_with('@') {
            continue;
        }
        let c = std::ffi::CString::new(d.as_str()).unwrap();
        unsafe {
            libc::dlopen(c.as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL);
        }
    }
    // dylib x86_64 do bundle (gglibsteam_api): exports por arquivo
    let mut bundle: BTreeMap<String, ImportKind> = BTreeMap::new();
    let gg = "/Applications/SimCity.app/Contents/MacOS/gglibsteam_api.dylib";
    if let Ok(data) = std::fs::read(gg) {
        if let Ok(gimg) = Image::parse(&data) {
            let st = crate::symtab::Symtab::parse(&gimg);
            for n in st.all.iter().filter(|n| n.is_defined_sect() && n.is_ext()) {
                let s = &gimg.sections[n.n_sect as usize - 1];
                let k = if s.flags & 0x8000_0400 != 0 { ImportKind::Func } else { ImportKind::Data(format!("{},{}", s.segname, s.sectname)) };
                bundle.insert(n.name.clone(), k);
            }
        }
    }
    for (name, lib) in names {
        if lib.contains("gglibsteam") {
            out.insert(name.clone(), bundle.get(name).cloned().unwrap_or(ImportKind::Absent));
            continue;
        }
        if let Some((_, f)) = X86_ONLY.iter().find(|(n, _)| n == name) {
            out.insert(name.clone(), if *f { ImportKind::Func } else { ImportKind::Data("x86_64".into()) });
            continue;
        }
        let sym = name.strip_prefix('_').unwrap_or(name);
        // variantes `$INODE64`/`$1050` existem só em x86_64: sonda o nome base
        let sym = match sym.rsplit_once('$') {
            Some((base, suf)) if !sym.starts_with("OBJC_") && suf.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) => base,
            _ => sym,
        };
        let c = std::ffi::CString::new(sym).unwrap();
        let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c.as_ptr()) };
        if p.is_null() {
            out.insert(name.clone(), ImportKind::Absent);
            continue;
        }
        out.insert(name.clone(), section_kind(p as u64));
    }
    out
}

fn section_kind(p: u64) -> ImportKind {
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(p as *const libc::c_void, &mut info) == 0 || info.dli_fbase.is_null() {
            return ImportKind::Data("?".into());
        }
        let hdr = info.dli_fbase as *const u8;
        let ncmds = *(hdr.add(16) as *const u32);
        let mut lc = hdr.add(32);
        let mut text_vm: Option<u64> = None;
        let mut sects: Vec<(String, u64, u64, u32)> = vec![];
        for _ in 0..ncmds {
            let cmd = *(lc as *const u32);
            let size = *(lc.add(4) as *const u32);
            if cmd == 0x19 {
                let segname = cstr(std::slice::from_raw_parts(lc.add(8), 16));
                let vm = *(lc.add(24) as *const u64);
                if segname == "__TEXT" {
                    text_vm = Some(vm);
                }
                let nsects = *(lc.add(64) as *const u32);
                let mut s = lc.add(72);
                for _ in 0..nsects {
                    let sn = cstr(std::slice::from_raw_parts(s, 16));
                    let sg = cstr(std::slice::from_raw_parts(s.add(16), 16));
                    let addr = *(s.add(32) as *const u64);
                    let sz = *(s.add(40) as *const u64);
                    let flags = *(s.add(64) as *const u32);
                    sects.push((format!("{sg},{sn}"), addr, sz, flags));
                    s = s.add(80);
                }
            }
            lc = lc.add(size as usize);
        }
        let slide = (hdr as u64).wrapping_sub(text_vm.unwrap_or(0));
        for (n, a, sz, fl) in sects {
            let a = a.wrapping_add(slide);
            if p >= a && p < a + sz {
                return if fl & 0x8000_0400 != 0 { ImportKind::Func } else { ImportKind::Data(n) };
            }
        }
        ImportKind::Data("fora de seção".into())
    }
}

fn cstr(b: &[u8]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..n]).into_owned()
}

/// APIs conhecidas que recebem ponteiro de função ou block (por nome, além da evidência estática).
const KNOWN_CALLBACK_APIS: &[(&str, &str)] = &[
    ("_qsort", "arg3 compar"),
    ("_bsearch", "arg4 compar"),
    ("_pthread_create", "arg2 start_routine"),
    ("_pthread_once", "arg1 init_routine"),
    ("_pthread_key_create", "arg1 destructor"),
    ("_atexit", "arg0"),
    ("___cxa_atexit", "arg0 dtor"),
    ("_signal", "arg1 handler"),
    ("_sigaction", "struct sigaction.sa_handler"),
    ("_dispatch_async_f", "arg2 work"),
    ("_dispatch_sync_f", "arg2 work"),
    ("_dispatch_once_f", "arg2 func"),
    ("_dispatch_after_f", "arg3 work"),
    ("_dispatch_apply_f", "arg3 work"),
    ("_dispatch_async", "arg1 block"),
    ("_dispatch_sync", "arg1 block"),
    ("_dispatch_once", "arg1 block"),
    ("_dispatch_after", "arg2 block"),
    ("_dispatch_source_set_event_handler", "arg1 block"),
    ("_AudioUnitSetProperty", "AURenderCallbackStruct.inputProc"),
    ("_AudioQueueNewOutput", "arg1 callback"),
    ("_AudioObjectAddPropertyListener", "arg2 listener"),
    ("_AudioObjectRemovePropertyListener", "arg2 listener"),
    ("_AudioDeviceCreateIOProcID", "arg1 proc"),
    ("_CFRunLoopTimerCreate", "arg5 callout"),
    ("_CFRunLoopObserverCreate", "arg4 callout"),
    ("_CFRunLoopSourceCreate", "CFRunLoopSourceContext.perform"),
    ("_CFNotificationCenterAddObserver", "arg2 callback"),
    ("_CGDisplayRegisterReconfigurationCallback", "arg0 proc"),
    ("_CGDisplayRemoveReconfigurationCallback", "arg0 proc"),
    ("_CVDisplayLinkSetOutputCallback", "arg1 callback"),
    ("_IOHIDManagerRegisterDeviceMatchingCallback", "arg1 callback"),
    ("_IOHIDManagerRegisterDeviceRemovalCallback", "arg1 callback"),
    ("_IOHIDManagerRegisterInputValueCallback", "arg1 callback"),
    ("_IOHIDDeviceRegisterInputValueCallback", "arg1 callback"),
    ("_IOHIDDeviceRegisterRemovalCallback", "arg1 callback"),
    ("_SCNetworkReachabilitySetCallback", "arg1 callout"),
    ("_SCDynamicStoreCreate", "arg2 callout"),
    ("_FSEventStreamCreate", "arg1 callback"),
    ("_SSLSetIOFuncs", "arg1 read, arg2 write"),
    ("_dlsym", "devolve ponteiro de função (EAWebKit/gglibsteam)"),
    ("_objc_msgSend", "despacho ObjC (override D8)"),
    ("_AUGraphSetNodeInputCallback", "AURenderCallbackStruct.inputProc"),
    ("__Block_copy", "Block_descriptor.copy/dispose + invoke"),
    ("__Block_object_assign", "Block_descriptor.copy"),
    ("__Block_object_dispose", "Block_descriptor.dispose"),
    ("_hash_search", "arg3 replace_func"),
];

/// Símbolos que só existem na libSystem/libobjc x86_64 (variantes de ABI antigas).
const X86_ONLY: &[(&str, bool)] = &[
    ("_objc_msgSend_stret", true),
    ("dyld_stub_binder", true),
    ("__objc_empty_vtable", false),
];

/// Imports com `lea` de função na janela que foram revisados: o ponteiro vai para struct do próprio
/// código, não para o import. (import, site)
const REVIEWED_NOT_CALLBACK: &[(&str, u64, &str)] = &[
    ("___bzero", 0x100455834, "rw::core::filesys: parser padrão gravado na struct do stream"),
    ("_getenv", 0x10011a216, "libjpeg jinit_memory_mgr: métodos do gerenciador gravados em j_common_ptr->mem antes de getenv(\"JPEGMEM\")"),
    ("_setjmp", 0x10011b2c9, "libjpeg: err->error_exit = JPG_error_exit antes do setjmp"),
    ("_setjmp", 0x10011e07d, "libjpeg: err->error_exit = my_error_exit antes do setjmp"),
    ("_setjmp", 0x10011e3a6, "libjpeg: err->error_exit = my_error_exit antes do setjmp"),
    ("_strlen", 0x1002fd322, "OpenSSL do_x509_check: escolhe equal_nocase/equal_wildcard em variável local"),
];

const ARGS: [Register; 6] = [Register::RDI, Register::RSI, Register::RDX, Register::RCX, Register::R8, Register::R9];

#[derive(Default)]
struct CbEvidence {
    /// (arg, callee, site)
    direct: Vec<(usize, u64, u64)>,
    /// lea de função antes da chamada mas não em registrador de argumento (struct/pilha)
    indirect: Vec<(u64, u64)>,
    /// import passado como valor (ex.: strcmp ao qsort)
    import_values: Vec<(usize, String, u64)>,
}

pub struct Lists {
    pub summary: String,
    pub pending: usize,
    /// import → (biblioteca, tipo)
    pub imports: BTreeMap<String, (String, ImportKind)>,
    /// import → argumentos/descrição do callback
    pub callbacks: BTreeMap<String, String>,
    /// função → motivo do override de plataforma
    pub platform: BTreeMap<u64, String>,
}

/// Calcula as listas; com `out`, grava também os `.tsv` da Fase 0.
pub fn run(cx: &Ctx, code: &Code, funcs: &BTreeMap<u64, FuncInfo>, meta: &BTreeMap<u64, FuncMeta>, out: Option<&Path>) -> Result<Lists> {
    let put = |name: &str, body: &str| -> Result<()> {
        if let Some(o) = out {
            std::fs::write(o.join(name), body)?;
        }
        Ok(())
    };
    let mut cb_out: BTreeMap<String, String> = BTreeMap::new();
    let mut summary = String::new();
    // ---- biblioteca de cada import (ordinal em n_desc) ----
    let mut imports: Vec<(String, String)> = vec![];
    for n in cx.st.all.iter().filter(|n| n.is_undef() && n.is_ext()) {
        let ord = (n.n_desc >> 8) as usize;
        let lib = match ord {
            0 => "self".to_string(),
            0xfe => "flat".to_string(),
            o if o <= cx.img.dylibs.len() => cx.img.dylibs[o - 1].rsplit('/').next().unwrap_or("").to_string(),
            o => format!("ordinal {o}"),
        };
        imports.push((n.name.clone(), lib));
    }
    imports.sort();
    let kinds = probe_imports(cx.img, &imports);

    // ---- usos: stubs, slots GOT e binds em dados ----
    let mut via: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for n in cx.imps.stubs.values() {
        via.entry(n.clone()).or_default().insert("stub");
    }
    let got = cx.img.section("__DATA", "__got").cloned();
    let nl = cx.img.section("__DATA", "__nl_symbol_ptr").cloned();
    for (a, n) in &cx.imps.slots {
        let is_got = got.as_ref().is_some_and(|s| s.contains(*a)) || nl.as_ref().is_some_and(|s| s.contains(*a));
        if is_got {
            via.entry(n.clone()).or_default().insert("got");
        }
    }
    for (n, _) in cx.imps.data_binds.values() {
        via.entry(n.clone()).or_default().insert("dado");
    }

    // ---- evidência de callback por site de chamada a import ----
    let mut ev: BTreeMap<String, CbEvidence> = BTreeMap::new();
    let got_slots: BTreeMap<u64, &String> = cx.imps.slots.iter().map(|(a, n)| (*a, n)).collect();
    for f in funcs.values() {
        let mut sites: Vec<(u64, String)> = f.import_calls.clone();
        sites.extend(f.tail_stub.iter().cloned());
        for (&a, ins) in &f.insns {
            if ins.flow_control() == FlowControl::IndirectCall && ins.is_ip_rel_memory_operand() {
                if let Some(n) = got_slots.get(&ins.ip_rel_memory_address()) {
                    sites.push((a, (*n).clone()));
                }
            }
        }
        for (site, name) in sites {
            let e = ev.entry(name).or_default();
            // janela linear para trás (até 40 instruções, sem atravessar outra call)
            let mut cur = site;
            let mut pending: Vec<Register> = ARGS.to_vec();
            for _ in 0..40 {
                let Some((&p, ins)) = f.insns.range(..cur).next_back() else { break };
                if ins.next_ip() != cur {
                    break;
                }
                if matches!(ins.flow_control(), FlowControl::Call | FlowControl::IndirectCall | FlowControl::Return | FlowControl::UnconditionalBranch | FlowControl::IndirectBranch) {
                    break;
                }
                if ins.mnemonic() == Mnemonic::Lea && ins.is_ip_rel_memory_operand() {
                    let t = ins.ip_rel_memory_address();
                    let r = ins.op0_register().full_register();
                    let ai = pending.iter().position(|x| *x == r).and_then(|_| ARGS.iter().position(|x| *x == r));
                    if code.entries.contains(&t) {
                        match ai {
                            Some(i) => e.direct.push((i, t, site)),
                            None => e.indirect.push((t, site)),
                        }
                    } else if let Some(n) = cx.imps.stubs.get(&t) {
                        if let Some(i) = ai {
                            e.import_values.push((i, n.clone(), site));
                        }
                    }
                }
                // carga de função importada via GOT como valor de argumento
                if ins.mnemonic() == Mnemonic::Mov && ins.is_ip_rel_memory_operand() && ins.op0_kind() == OpKind::Register {
                    if let Some(n) = got_slots.get(&ins.ip_rel_memory_address()) {
                        let r = ins.op0_register().full_register();
                        if pending.contains(&r) && matches!(kinds.get(*n), Some(ImportKind::Func)) {
                            if let Some(i) = ARGS.iter().position(|x| *x == r) {
                                e.import_values.push((i, (*n).clone(), site));
                            }
                        }
                    }
                }
                pending.retain(|r| !writes_reg(ins, *r));
                cur = p;
            }
        }
    }

    // ---- imports.tsv ----
    let mut t = String::from("import\tbiblioteca\ttipo\tvia\n");
    let mut nfunc = 0;
    let mut ndata = 0;
    let mut nabs = 0;
    for (n, lib) in &imports {
        let k = &kinds[n];
        let ks = match k {
            ImportKind::Func => {
                nfunc += 1;
                "funcao".to_string()
            }
            ImportKind::Data(s) => {
                ndata += 1;
                format!("dado {s}")
            }
            ImportKind::Absent => {
                nabs += 1;
                "ausente no host".to_string()
            }
        };
        let v: Vec<&str> = via.get(n).map(|s| s.iter().copied().collect()).unwrap_or_default();
        writeln!(t, "{n}\t{lib}\t{ks}\t{}", v.join(","))?;
    }
    put("imports.tsv", &t)?;
    writeln!(summary, "imports: {} (função {nfunc}, dado {ndata}, ausentes no host {nabs})", imports.len())?;

    // ---- data_imports.tsv (D3) ----
    let mut d = String::from("import\tbiblioteca\tsecao_host\tvia\n");
    for (n, lib) in &imports {
        if let ImportKind::Data(s) = &kinds[n] {
            let v: Vec<&str> = via.get(n).map(|s| s.iter().copied().collect()).unwrap_or_default();
            writeln!(d, "{n}\t{lib}\t{s}\t{}", v.join(","))?;
        }
    }
    put("data_imports.tsv", &d)?;
    let mut ab = String::new();
    for (n, lib) in &imports {
        if kinds[n] == ImportKind::Absent {
            write!(ab, " {n}({lib})")?;
        }
    }
    if !ab.is_empty() {
        writeln!(summary, "  ausentes no host:{ab}")?;
    }

    // ---- callbacks.tsv (D4) ----
    let known: BTreeMap<&str, &str> = KNOWN_CALLBACK_APIS.iter().copied().collect();
    let mut c = String::from("import\targumentos\tevidencia\texemplos\n");
    let mut ncb = 0;
    let import_set: BTreeSet<&str> = imports.iter().map(|(n, _)| n.as_str()).collect();
    let mut all_names: BTreeSet<String> = ev.iter().filter(|(_, e)| !e.direct.is_empty() || !e.import_values.is_empty()).map(|(n, _)| n.clone()).collect();
    for k in known.keys() {
        if import_set.contains(k) {
            all_names.insert(k.to_string());
        }
    }
    let mut struct_only: Vec<String> = vec![];
    for n in &all_names {
        let e = ev.get(n);
        let mut args: BTreeSet<usize> = BTreeSet::new();
        let mut ex: Vec<String> = vec![];
        if let Some(e) = e {
            for (i, callee, site) in &e.direct {
                args.insert(*i);
                if ex.len() < 3 {
                    ex.push(format!("{site:#x}:arg{i}={}", meta.get(callee).map(|m| m.name.as_str()).unwrap_or("?")));
                }
            }
            for (i, imp, site) in &e.import_values {
                args.insert(*i);
                if ex.len() < 3 {
                    ex.push(format!("{site:#x}:arg{i}=import {imp}"));
                }
            }
        }
        let evid = match (e.is_some_and(|e| !e.direct.is_empty() || !e.import_values.is_empty()), known.get(n.as_str())) {
            (true, Some(k)) => format!("estatica+nome ({k})"),
            (true, None) => "estatica".to_string(),
            (false, Some(k)) => format!("nome ({k})"),
            (false, None) => unreachable!(),
        };
        let a: Vec<String> = args.iter().map(|i| format!("arg{i}")).collect();
        writeln!(c, "{n}\t{}\t{evid}\t{}", a.join(","), ex.join(" "))?;
        cb_out.insert(n.clone(), if a.is_empty() { evid.clone() } else { format!("{} ({evid})", a.join(",")) });
        ncb += 1;
    }
    let mut rv = String::from("import\tsite\tfuncao_com_endereco_tomado\n");
    for (n, e) in &ev {
        if e.direct.is_empty() && e.import_values.is_empty() && !e.indirect.is_empty() && !all_names.contains(n) {
            let pend: Vec<_> = e.indirect.iter().filter(|(_, site)| !REVIEWED_NOT_CALLBACK.iter().any(|(i, s, _)| i == n && s == site)).collect();
            if !pend.is_empty() {
                struct_only.push(format!("{n}({})", pend.len()));
            }
            for (t, site) in &e.indirect {
                writeln!(rv, "{n}\t{site:#x}\t{}", meta.get(t).map(|m| m.name.as_str()).unwrap_or("?"))?;
            }
        }
    }
    put("callbacks_review.tsv", &rv)?;
    put("callbacks.tsv", &c)?;
    writeln!(summary, "imports que recebem callback: {ncb}")?;
    writeln!(
        summary,
        "  lea de função perto de import, fora de registrador de argumento: {} revisados, pendentes: [{}]",
        REVIEWED_NOT_CALLBACK.len(),
        struct_only.join(" ")
    )?;

    // ---- platform_overrides.tsv (D8) ----
    let objc_msg: BTreeSet<&str> = ["_objc_msgSend", "_objc_msgSendSuper2", "_objc_msgSend_stret", "_objc_msgSend_fpret", "_objc_msgSendSuper"].into();
    let crash: BTreeSet<&str> = ["_task_set_exception_ports", "_thread_get_state", "_task_get_exception_ports", "_mach_msg", "_exc_server"].into();
    let mut ov: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    // IMPs de métodos ObjC: rebases em __objc_const que apontam para __text
    if let Some(oc) = cx.img.section("__DATA", "__objc_const") {
        let text = cx.img.text();
        for r in &cx.fx.rebases {
            if oc.contains(r.addr) {
                if let Some(v) = cx.img.u64_at(r.addr) {
                    if text.contains(v) {
                        ov.entry(v).or_default().push("metodo ObjC".into());
                    }
                }
            }
        }
    }
    for f in funcs.values() {
        let mut why: BTreeSet<String> = BTreeSet::new();
        for (_, n) in f.import_calls.iter().chain(f.tail_stub.iter()) {
            if objc_msg.contains(n.as_str()) {
                why.insert(format!("chama {n}"));
            }
            if crash.contains(n.as_str()) {
                why.insert(format!("handler de crash ({n})"));
            }
        }
        let m = &meta[&f.entry];
        if m.module == "Core/UTFNetwork" || m.module == "Core/OriginSDK" {
            why.insert(format!("rede/Origin ({})", m.module));
        }
        if m.name.contains("ExceptionHandlerApple") {
            why.insert("EA::Debug::ExceptionHandlerApple".into());
        }
        if !why.is_empty() {
            ov.entry(f.entry).or_default().extend(why);
        }
    }
    let mut o = String::from("endereco\tnome\tmodulo\tmotivo\n");
    let mut by_reason: BTreeMap<String, usize> = BTreeMap::new();
    for (a, why) in &ov {
        let m = meta.get(a);
        let mut w = why.clone();
        w.sort();
        w.dedup();
        for x in &w {
            let k = if x.starts_with("rede") { "rede/Origin".to_string() } else if x.starts_with("chama") { "chama objc_msgSend*".to_string() } else { x.clone() };
            *by_reason.entry(k).or_default() += 1;
        }
        writeln!(o, "{a:#x}\t{}\t{}\t{}", m.map(|m| m.name.as_str()).unwrap_or("?"), m.map(|m| m.module.as_str()).unwrap_or("?"), w.join("; "))?;
    }
    put("platform_overrides.tsv", &o)?;
    writeln!(summary, "funções para override de plataforma (D8): {} {by_reason:?}", ov.len())?;
    let pending = struct_only.len() + kinds.values().filter(|k| **k == ImportKind::Absent).count();
    let platform = ov
        .iter()
        .map(|(a, w)| {
            let mut w = w.clone();
            w.sort();
            w.dedup();
            (*a, w.join("; "))
        })
        .collect();
    let imports_out = imports.iter().map(|(n, l)| (n.clone(), (l.clone(), kinds[n].clone()))).collect();
    Ok(Lists { summary, pending, imports: imports_out, callbacks: cb_out, platform })
}
