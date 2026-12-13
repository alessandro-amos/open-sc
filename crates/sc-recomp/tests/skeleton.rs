//! Testes do esqueleto: entrada sintética (sempre) e `out/phase1/symbols.sqlite` real (se existir).

use sc_recomp::emit::{DISPATCH_FILE, ORACLE_FILE};
use sc_recomp::model::{Func, Input, Meta};
use sc_recomp::{overrides, tree};
use std::path::{Path, PathBuf};

fn tmp(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-recomp-tests").join(name);
    if p.exists() {
        std::fs::remove_dir_all(&p).unwrap();
    }
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    p
}

const PORT: &str = "/Volumes/Workspace 01/SimCity5/SimCity5/Port/";

fn func(addr: u64, name: &str, src: &str, module: &str) -> Func {
    Func {
        addr,
        size: 0x10,
        name: name.into(),
        source_path: src.into(),
        module: module.into(),
        aligned16: addr & 0xF == 0,
    }
}

fn synthetic() -> Input {
    let gb = format!("{PORT}GlassBox/GBApp/source/GBGame.cpp");
    let ssl = format!("{PORT}Core/OpenSSL/buildSC.1.0.2t/crypto/bn/bn_nist.c");
    let fs = [
        func(0x100001bd0, "__ZN2GB4Game4InitEv", &gb, "GlassBox/GBApp"),
        func(0x100001c00, "__ZN2GB4Game4TickEv", &gb, "GlassBox/GBApp"),
        func(0x100001c05, "_vp6_asm_label", &gb, "GlassBox/GBApp"), // desalinhada
        func(0x100001c40, "_BN_nist_mod_192", &ssl, "Core/OpenSSL"),
        func(0x100001c4b, "_bn_\"weird\"?", &ssl, "Core/OpenSSL"), // desalinhada + escape
        func(0x100001c80, "__ZN2GB10cEcoBinSetC2Ev", "", "GlassBox/GBLib"),
        func(0x100001cc0, "__ZN2GB10cEcoBinSet5ClearEv", "", "GlassBox/GBLib"),
    ];
    Input {
        meta: Meta {
            image_base: 0x100000000,
            text_vmaddr: 0x100001bd0,
            text_size: 0x100,
            functions: Some(fs.len() as u64),
            unaligned_functions: Some(2),
            jump_tables: Some(1),
            imports: Some(0),
            binary_sha256: "00".repeat(32),
        },
        funcs: fs.into_iter().map(|f| (f.addr, f)).collect(),
        jump_tables: [(0x100001c10, 0x100001c00)].into_iter().collect(),
        imports: 0,
    }
}

const OVERRIDES: &str = r#"
[[jump_table]]
site = 0x100515faf
entries = 4

[[function]]
addr = 0x100001c00
mode = "manual"
reason = "D8: loop principal em SDL3"
name = "__ZN2GB4Game4TickEv"

[[function]]
addr = 0x100001c4b
mode = "manual"
reason = "teste desalinhada \"manual\""

[[function]]
addr = 0x100001c40
mode = "stub"
reason = "D8: rede offline"
"#;

#[test]
fn caminhos_e_overrides_manual_stub_gate_1e() {
    let inp = synthetic();
    let ovs = overrides::parse_str(OVERRIDES).unwrap();
    let (g, r, _) = sc_recomp::generate_checked(&inp, &ovs).unwrap();
    let f = &g.files;

    let keys: Vec<&str> = f.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "Core/OpenSSL/buildSC.1.0.2t/crypto/bn/bn_nist.c.cpp",
            "GlassBox/GBApp/source/GBGame.cpp",
            "GlassBox/GBLib/_no_source.cpp",
            DISPATCH_FILE,
            ORACLE_FILE,
            "sources.cmake",
        ]
    );
    let game = &f["GlassBox/GBApp/source/GBGame.cpp"];
    let ssl = &f["Core/OpenSSL/buildSC.1.0.2t/crypto/bn/bn_nist.c.cpp"];
    let disp = &f[DISPATCH_FILE];
    let orc = &f[ORACLE_FILE];

    // Função normal: corpo sc_unimplemented_fn com endereço e nome.
    assert!(game.contains(
        "extern \"C\" void sc_fn_100001bd0(CpuCtx* ctx) {\n    sc_unimplemented_fn(ctx, 0x100001bd0ULL, \"__ZN2GB4Game4InitEv\");\n}\n"
    ));
    assert!(game.starts_with("// Gerado por") && game.contains("#include \"sc_recomp.h\"\n"));
    // manual: nunca definido em src/recomp…
    for (p, t) in f.iter().filter(|(p, _)| p.as_str() != DISPATCH_FILE && p.as_str() != ORACLE_FILE) {
        assert!(!t.contains("void sc_fn_100001c00(CpuCtx* ctx) {"), "{p}");
        assert!(!t.contains("void sc_fn_100001c4b(CpuCtx* ctx) {"), "{p}");
    }
    // …mas declarado em dispatch_table.cpp, presente nas tabelas e em oracle_overrides.cpp.
    assert!(disp.contains("extern \"C\" void sc_fn_100001c00(CpuCtx* ctx); // manual (src/manual)\n"));
    assert!(orc.contains("extern const uint32_t g_sc_oracle_override_count = 2;\n"));
    assert!(orc.contains("extern const ScOracleOverride g_sc_oracle_overrides[2] = {\n"));
    assert!(orc.contains("    {0x1c00ULL, sc_fn_100001c00, \"D8: loop principal em SDL3\"},\n    {0x1c4bULL, sc_fn_100001c4b, \"teste desalinhada \\\"manual\\\"\"},\n"));
    assert!(!orc.contains("sc_fn_100001c40"), "stub não é desvio do oráculo");
    // stub: corpo neutro vazio.
    assert!(ssl.contains("extern \"C\" void sc_fn_100001c40(CpuCtx* ctx) { (void)ctx; }\n"));
    // Escape do nome.
    assert!(ssl.contains("\"_bn_\\\"weird\\\"\\?\""));

    // D4: tabela direta só com alinhadas; desalinhadas no vetor ordenado.
    assert!(disp.contains("extern const uint64_t g_sc_text_table_len = 16;\n"));
    assert!(disp.contains("/* 0x100001bd0 */ sc_fn_100001bd0, nullptr, nullptr, sc_fn_100001c00, nullptr, nullptr, nullptr, sc_fn_100001c40,\n"));
    assert!(disp.contains("extern const uint32_t g_sc_unaligned_count = 2;\n"));
    assert!(disp.contains("    {0x1c05ULL, sc_fn_100001c05},\n    {0x1c4bULL, sc_fn_100001c4b},\n"));
    assert!(f["sources.cmake"].contains("\"${CMAKE_CURRENT_LIST_DIR}/GlassBox/GBLib/_no_source.cpp\"\n"));

    assert_eq!(r.defined, 5);
    assert_eq!(r.unimplemented, 4);
    assert_eq!(r.stub, 1);
    assert_eq!(r.declared, 7);
    assert_eq!(r.text_table_filled, 5);
    assert_eq!(r.text_table_unaligned, 0);
    assert_eq!(r.unaligned_entries, 2);
    assert_eq!(r.oracle_overrides, 2);
    assert_eq!(g.stats.cpp_files, 5);
}

#[test]
fn sem_override_manual_emite_sentinela() {
    let (g, r, _) = sc_recomp::generate_checked(&synthetic(), &[]).unwrap();
    let orc = &g.files[ORACLE_FILE];
    assert!(orc.contains("extern const uint32_t g_sc_oracle_override_count = 0;\n"));
    assert!(orc.contains("extern const ScOracleOverride g_sc_oracle_overrides[1] = {\n    {0, nullptr, nullptr},"));
    assert_eq!(r.oracle_overrides, 0);
    assert_eq!(r.defined, 7);
}

#[test]
fn gate_1e_rejeita_overrides_invalidos() {
    let inp = synthetic();
    let bad = [
        ("[[function]]\naddr = 0x100001bd1\nmode = \"stub\"\nreason = \"x\"\n", "não existe em functions"),
        (
            "[[function]]\naddr = 0x100001bd0\nmode = \"stub\"\nreason = \"x\"\n[[function]]\naddr = 0x100001bd0\nmode = \"manual\"\nreason = \"y\"\n",
            "duplicado",
        ),
        ("[[function]]\naddr = 0x100001bd0\nmode = \"skip\"\nreason = \"x\"\n", "inválido"),
        ("[[function]]\naddr = 0x100001bd0\nmode = \"stub\"\n", "reason vazio"),
        ("[[function]]\naddr = 0x100001bd0\nmode = \"stub\"\nreason = \"x\"\nname = \"_outro\"\n", "difere"),
    ];
    for (toml, msg) in bad {
        let list = overrides::parse_str(toml).unwrap();
        let e = sc_recomp::generate_checked(&inp, &list).err().expect(toml);
        assert!(format!("{e:#}").contains(msg), "{toml}: {e:#}");
    }
    // `manual` com menos de 12 B: o desvio do sc-oracle invadiria a função seguinte. `stub` pode.
    let mut tiny = synthetic();
    tiny.funcs.get_mut(&0x100001bd0).unwrap().size = 11;
    let list = overrides::parse_str("[[function]]\naddr = 0x100001bd0\nmode = \"manual\"\nreason = \"x\"\n").unwrap();
    let e = sc_recomp::generate_checked(&tiny, &list).err().expect("manual < 12 B");
    assert!(format!("{e:#}").contains("< 12"), "{e:#}");
    let list = overrides::parse_str("[[function]]\naddr = 0x100001bd0\nmode = \"stub\"\nreason = \"x\"\n").unwrap();
    assert!(sc_recomp::generate_checked(&tiny, &list).is_ok());
    tiny.funcs.get_mut(&0x100001bd0).unwrap().size = 12;
    let list = overrides::parse_str("[[function]]\naddr = 0x100001bd0\nmode = \"manual\"\nreason = \"x\"\n").unwrap();
    assert!(sc_recomp::generate_checked(&tiny, &list).is_ok());
    // Erro de digitação em tabela/chave nunca some em silêncio.
    assert!(overrides::parse_str("[[functon]]\naddr = 1\nmode = \"manual\"\n").is_err());
    assert!(overrides::parse_str("[[function]]\naddr = 1\nmod = \"manual\"\n").is_err());
}

#[test]
fn escrita_deterministica_e_limpeza_segura() {
    let inp = synthetic();
    let ovs = overrides::parse_str(OVERRIDES).unwrap();
    let (g, _, _) = sc_recomp::generate_checked(&inp, &ovs).unwrap();
    let out = tmp("synthetic-out");
    let h1 = tree::write_tree(&out, &g.files).unwrap();
    std::fs::write(out.join("GlassBox/velho.cpp"), "lixo").unwrap(); // arquivo antigo
    let h2 = tree::write_tree(&out, &g.files).unwrap();
    assert_eq!(h1, h2);
    assert!(!out.join("GlassBox/velho.cpp").exists(), "arquivo antigo sobreviveu");
    assert_eq!(tree::hash_dir(&out).unwrap().0, h1);
    assert_eq!(tree::read_hash_file(&out).unwrap(), h1);

    // Diretório alheio não vazio: recusa apagar.
    let alien = tmp("alien");
    std::fs::create_dir_all(&alien).unwrap();
    std::fs::write(alien.join("importante.txt"), "x").unwrap();
    assert!(tree::write_tree(&alien, &g.files).is_err());
    assert!(alien.join("importante.txt").exists());
}

/// Compila a saída sintética com o clang do host contra um header mínimo com o contrato
/// combinado com `runtime/` (escrito no diretório temporário do teste, não em `runtime/`).
#[test]
fn saida_compila_com_werror() {
    let Ok(st) = std::process::Command::new("clang++").arg("--version").output() else {
        eprintln!("clang++ ausente; pulando");
        return;
    };
    assert!(st.status.success());
    let inp = synthetic();
    for ovs_src in [OVERRIDES, ""] {
        let ovs = overrides::parse_str(ovs_src).unwrap();
        let (g, _, _) = sc_recomp::generate_checked(&inp, &ovs).unwrap();
        let out = tmp(if ovs_src.is_empty() { "compile-empty" } else { "compile" });
        tree::write_tree(&out.join("recomp"), &g.files).unwrap();
        let inc = out.join("include");
        std::fs::create_dir_all(&inc).unwrap();
        std::fs::write(
            inc.join("sc_recomp.h"),
            "#pragma once\n#include <cstdint>\nstruct CpuCtx;\nusing ScFn = void (*)(CpuCtx* ctx);\n\
             struct ScUnalignedEntry { uint64_t image_offset; ScFn fn; };\n\
             struct ScOracleOverride { uint64_t image_offset; ScFn manual_fn; const char* reason; };\n\
             extern \"C\" void sc_unimplemented_fn(CpuCtx* ctx, uint64_t guest_addr, const char* name);\n\
             extern const uint64_t g_sc_text_table_len;\nextern const ScFn g_sc_text_table[];\n\
             extern const uint32_t g_sc_unaligned_count;\nextern const ScUnalignedEntry g_sc_unaligned_table[];\n\
             extern const uint32_t g_sc_oracle_override_count;\nextern const ScOracleOverride g_sc_oracle_overrides[];\n",
        )
        .unwrap();
        for p in g.files.keys().filter(|p| p.ends_with(".cpp")) {
            let o = std::process::Command::new("clang++")
                .args(["-std=c++20", "-fsyntax-only", "-Wall", "-Wextra", "-Wpedantic", "-Werror", "-I"])
                .arg(&inc)
                .arg(out.join("recomp").join(p))
                .output()
                .unwrap();
            assert!(o.status.success(), "{p}: {}", String::from_utf8_lossy(&o.stderr));
        }
    }
}

#[test]
fn gate_1d_symbols_sqlite_real() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let db = root.join("out/phase1/symbols.sqlite");
    if !db.exists() {
        eprintln!("{} ausente; pulando", db.display());
        return;
    }
    let ov = root.join("overrides.toml");
    let a = sc_recomp::skeleton(&db, &ov, &tmp("real-a")).unwrap();
    let b = sc_recomp::skeleton(&db, &ov, &tmp("real-b")).unwrap();
    assert_eq!(a.tree_sha256, b.tree_sha256, "Gate 1(d): duas gerações → hashes diferentes");
    let ta = tree::read_tree(&tmp_path("real-a")).unwrap();
    let tb = tree::read_tree(&tmp_path("real-b")).unwrap();
    assert!(ta == tb, "árvores diferem byte a byte");

    let r = &a.report;
    assert_eq!(a.stats.functions, 128_474);
    assert_eq!(r.declared, 128_474);
    let manual = a.stats.manual;
    assert_eq!(r.defined + manual, 128_474);
    assert_eq!(r.oracle_overrides, manual);
    assert_eq!(r.unaligned_entries, 737);
    assert_eq!(r.text_table_unaligned, 0);
    assert_eq!(r.text_table_filled, 128_474 - 737);
    assert_eq!(r.text_table_len, 0xdc1660usize.div_ceil(16));
}

fn tmp_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-recomp-tests").join(name)
}
