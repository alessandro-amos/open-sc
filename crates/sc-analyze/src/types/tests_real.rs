//! Teste sobre o `SimCitysub` real + `out/phase1/symbols.sqlite` (pulado se ausentes).

use super::infer::{self, RKey};
use super::{Opts, Outcome};
use crate::{fixups, imports, macho, symtab};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";
const DATA: &str = "/Applications/SimCity.app/Contents/Resources/SimCityData";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn tmp(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("sc5_types_test_{}_{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn run(data: &[u8], out: &Path, trace: &Path) -> Outcome {
    let img = macho::Image::parse(data).unwrap();
    let st = symtab::Symtab::parse(&img);
    let fx = fixups::parse(&img).unwrap();
    let imps = imports::Imports::build(&img, &st, &fx);
    let o = Opts {
        bin: BIN.into(),
        db: root().join("out/phase1/symbols.sqlite"),
        data_dir: DATA.into(),
        vptr_trace: trace.to_path_buf(),
        out: out.to_path_buf(),
    };
    super::run(&img, &imps, &o).unwrap()
}

fn best<'a>(r: &'a Outcome, class: &str, off: i64) -> Option<&'a str> {
    r.model.classes.get(class)?.fields.get(&off)?.best_type().filter(|(_, e)| e.best_rank() >= 60).map(|(t, _)| t)
}

fn proven_types(r: &Outcome, class: &str, off: i64) -> BTreeSet<String> {
    r.model.classes[class].fields[&off].types.iter().filter(|(_, e)| e.best_rank() >= 60).map(|(t, _)| t.clone()).collect()
}

fn clang_syntax(dir: &Path, includes: &[String]) -> (bool, String) {
    let tu = dir.join("tu.cpp");
    let txt: String = includes.iter().map(|i| format!("#include \"{i}\"\n")).collect();
    std::fs::write(&tu, txt).unwrap();
    let o = Command::new("clang++")
        .args(["-std=c++20", "-fsyntax-only", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(dir.join("headers"))
        .arg(&tu)
        .output()
        .expect("clang++");
    (o.status.success(), String::from_utf8_lossy(&o.stderr).chars().take(4000).collect())
}

#[test]
fn simcitysub_types_end_to_end() {
    let db = root().join("out/phase1/symbols.sqlite");
    if !Path::new(BIN).exists() || !db.exists() {
        eprintln!("SimCitysub ou symbols.sqlite ausente — teste pulado");
        return;
    }
    let data = std::fs::read(BIN).unwrap();
    let no_trace = PathBuf::from("/nonexistent/vptr_trace.tsv");
    let da = tmp("a");
    let a = run(&data, &da, &no_trace);

    // --- GB::cEcoGameEffect
    let ege = "GB::cEcoGameEffect";
    assert_eq!(best(&a, ege, 0x60), Some("GB::cEcoGame*"), "+0x60");
    assert_eq!(best(&a, ege, 0x6c), Some("GB::cSlotRef"), "+0x6c");
    let t28 = proven_types(&a, ege, 0x28);
    assert!(t28.contains("cSPTransform"), "+0x28 cSPTransform via CreateUnit: {t28:?}");
    assert!(t28.contains("EA::Swarm::cTransform"), "+0x28 ctor C1: {t28:?}");
    assert_eq!(best(&a, ege, 0x18), Some("GB::cEcoGameDescription*"));
    let f60 = &a.model.classes[ege].fields[&0x60];
    for s in [30u32, 31, 34, 35, 55] {
        assert!(f60.vslots.contains_key(&s), "slot {s} em +0x60: {:?}", f60.vslots);
    }
    assert_eq!(f60.vcands, vec!["GB::cEcoGame".to_string()]);
    assert_eq!(a.model.classes[ege].sizeof(), Some(0x78));
    // Init: call [rax+0x68] sobre cIEffectsWorld* → slot 13 GetAttachment(unsigned int) const
    let init = &a.model.vcalls[&0x100920224];
    assert_eq!(init.slot, 13);
    assert!(init.resolved_sig.as_deref().unwrap().contains("GetAttachment(unsigned int) const"), "{init:?}");
    let start = &a.model.vcalls[&0x10092026f];
    assert_eq!(start.resolved_sig.as_deref(), Some("GB::cEcoGame::CreateUnit(unsigned int, cSPTransform const&, unsigned int)"));
    let stop = &a.model.vcalls[&0x1009202b4];
    assert_eq!(stop.resolved_sig.as_deref(), Some("GB::cEcoGame::DestroyUnit(GB::cSlotRef const&)"));

    // --- sizeof provado
    assert_eq!(a.model.classes["GB::cEcoGame"].sizeof(), Some(0x2258));
    assert_eq!(a.model.classes["EA::ResourceMan::DatabasePackedFile"].sizeof(), Some(0x2e8));

    // --- FNV
    let has = |h: u32, t: &str| a.fnv_hits.iter().any(|x| x.hash == h && x.text == t && x.algo == "fnv1");
    assert!(has(0xf8b1a2af, "loadgame"));
    assert!(has(0x658a9834, "reloadgame"));

    // --- headers
    for h in ["GlassBox/GBLib/cEcoGameEffect.h", "GlassBox/GBLib/GBEcoGameEffect.h", "GlassBox/GBLib/cEcoGame.h"] {
        assert!(a.headers.iter().any(|x| x == h), "header {h} ausente");
    }
    let ege_h = std::fs::read_to_string(da.join("headers/GlassBox/GBLib/cEcoGameEffect.h")).unwrap();
    assert!(ege_h.contains("::GB::cEcoGame* m_0x60;"));
    assert!(ege_h.contains("static_assert(sizeof(cEcoGameEffect) == 0x78);"));
    assert!(ege_h.contains("static_assert(offsetof(cEcoGameEffect, m_0x6c) == 0x6c);"));
    let (ok, err) = clang_syntax(&da, &["GlassBox/GBLib/GBEcoGameEffect.h".into(), "GlassBox/GBLib/cEcoGame.h".into()]);
    assert!(ok, "amostra não compila:\n{err}");
    let (ok, err) = clang_syntax(&da, &a.headers);
    assert!(ok, "headers não compilam:\n{err}");

    // --- determinismo: segunda execução → mesmos SHA-256 (memória e disco)
    let db_ = tmp("b");
    let b = run(&data, &db_, &no_trace);
    assert_eq!(a.hashes, b.hashes);
    for f in ["classes.json", "vcall_annotations.json", "fnv_dict.tsv", "summary.txt"] {
        let x = std::fs::read(da.join("types").join(f)).unwrap();
        let y = std::fs::read(db_.join("types").join(f)).unwrap();
        assert!(x == y, "{f} difere entre execuções");
    }

    // --- --vptr-trace desambiguando um campo com várias vtables candidatas
    let pick = a.model.keys.iter().find_map(|(k, kr)| match k {
        RKey::Field(..) if kr.how == "multi" && kr.count >= 2 && kr.count == kr.cands.len() => Some((k.clone(), kr.cands.clone())),
        _ => None,
    });
    let (key, cands) = pick.expect("nenhum campo com candidatos múltiplos");
    let site = *a.model.vcalls.iter().find(|(_, v)| v.cand_count == cands.len() && key_matches(&a, &key, v)).map(|(s, _)| s).unwrap();
    let chosen = cands[cands.len() - 1];
    let point = a.db.subvts[chosen].point;
    let dc = tmp("c");
    let tr = dc.join("vptr_trace.tsv");
    std::fs::write(&tr, format!("# call_site\tvptr\tcount\n{site:#x}\t{point:#x}\t7\n")).unwrap();
    let c = run(&data, &dc.join("out"), &tr);
    let kr = &c.model.keys[&key];
    assert_eq!(kr.how, "trace", "{key:?}");
    assert_eq!(kr.stat, Some(chosen));
    assert_eq!(c.model.vcalls[&site].confidence, "vptr_trace");
    if let RKey::Field(p, d, 0) = &key {
        let fa = &c.model.classes[p].fields[d];
        assert!(fa.types.values().any(|e| e.kinds.contains_key(infer::EV_VPTR_TRACE)), "{:?}", fa.types);
    }
    for d in [da, db_, dc] {
        let _ = std::fs::remove_dir_all(d);
    }
}

fn key_matches(r: &Outcome, key: &RKey, v: &infer::VcallOut) -> bool {
    match key {
        RKey::Field(p, d, k) => {
            let want = if *k == 0 { format!("{p}::+{d:#x}") } else { format!("{p}::+{d:#x} (sub +{k:#x})") };
            v.receiver == want && r.model.keys.contains_key(key)
        }
        _ => false,
    }
}
