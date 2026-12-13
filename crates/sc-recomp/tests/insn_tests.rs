//! Testes do gerador do teste diferencial por instrução (Fase 2, Etapa 3/4, `emit-insn-tests`).
//!
//! Sintético (sempre): um `isa_forms.tsv` pequeno com uma forma de cada classe → cada variante
//! decodifica de volta para a forma exata, cabe no slot, aponta a memória para a janela scratch;
//! duas gerações → bytes idênticos (D1); `lifted_insns.cpp` compila com `-Wpedantic -Werror`.
//! Real (se `out/phase0/isa_forms.tsv` existir): as 188 formas do conjunto de 99%.

use iced_x86::{Decoder, DecoderOptions};
use sc_recomp::lift::coverage::form_of;
use sc_recomp::lift::insn_tests::{self, EmitConfig, class, memk};
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn tmp(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-insn-tests").join(name);
    if p.exists() {
        std::fs::remove_dir_all(&p).unwrap();
    }
    std::fs::create_dir_all(&p).unwrap();
    p
}
fn have_clang() -> bool {
    Command::new("clang++").arg("--version").output().is_ok_and(|o| o.status.success())
}

fn emit(forms: &Path, out: &Path) -> insn_tests::EmitReport {
    let cfg = EmitConfig { forms_path: forms.to_path_buf(), out_dir: out.to_path_buf(), vectors: 10_000, program: None, coverage: (1, 1) };
    insn_tests::run(&cfg).unwrap()
}

fn check_variants(r: &insn_tests::EmitReport) {
    for f in &r.forms {
        assert!(!f.variants.is_empty(), "{}", f.name);
        for v in &f.variants {
            let ip = insn_tests::GUEST_BASE + v.slot_off as u64;
            let mut d = Decoder::with_ip(64, &v.bytes, ip, DecoderOptions::NONE);
            let ins = d.decode();
            assert_eq!(form_of(&ins), f.name, "{}: {}", f.name, v.disasm);
            assert_eq!(ins.len(), v.bytes.len());
            assert!(v.bytes.len() as u32 + 15 <= insn_tests::LAND2, "{}: instrução + pouso L1 não cabem antes de L2", v.disasm);
            assert_eq!(v.slot_off % insn_tests::SLOT_SIZE, 0);
            if v.mem_kind == memk::ACCESS && v.mem_rip {
                assert!(v.mem_rip_off + v.mem_size as u32 <= insn_tests::WIN_SIZE, "{}", v.disasm);
                assert_eq!(ins.ip_rel_memory_address(), insn_tests::GUEST_BASE + (insn_tests::WIN_OFF + v.mem_rip_off) as u64);
            }
            if v.mem_kind == memk::ACCESS && !v.mem_rip {
                assert_ne!(v.mem_base, insn_tests::REG_NONE, "{}", v.disasm);
            }
            if matches!(v.class, class::JCC | class::JMP_REL | class::CALL_REL) {
                let t = v.taken_off - v.slot_off;
                assert!(t == insn_tests::LAND2 || t == insn_tests::LAND3, "{}", v.disasm);
            }
        }
    }
}

#[test]
fn gerador_sintetico_uma_forma_por_classe() {
    let dir = tmp("sintetico");
    let tsv = dir.join("forms.tsv");
    std::fs::write(
        &tsv,
        "forma\ttotal\tSC\tGB\tSP\tlib\n\
         Mov_rm64_r64/m\t10\t0\t0\t0\t0\nJe_rel8_64\t9\t0\t0\t0\t0\nCall_rm64/m\t8\t0\t0\t0\t0\nRetnq\t7\t0\t0\t0\t0\n\
         Ud2\t6\t0\t0\t0\t0\nShl_rm64_imm8\t5\t0\t0\t0\t0\nShl_rm32_CL\t5\t0\t0\t0\t0\nMulps_xmm_xmmm128/m\t4\t0\t0\t0\t0\n\
         Movss_xmm_xmmm32/m\t4\t0\t0\t0\t0\nMov_r8_imm8\t3\t0\t0\t0\t0\nJmp_rm64\t2\t0\t0\t0\t0\nLea_r32_m/m\t1\t0\t0\t0\t0\n",
    )
    .unwrap();
    let a = emit(&tsv, &dir.join("a"));
    let b = emit(&tsv, &dir.join("b"));
    assert_eq!(a.forms.len(), 12);
    check_variants(&a);
    let form = |n: &str| a.forms.iter().find(|f| f.name == n).unwrap_or_else(|| panic!("{n}"));
    for (n, c) in [
        ("Mov_rm64_r64/m", class::DATA),
        ("Je_rel8_64", class::JCC),
        ("Call_rm64/m", class::CALL_IND),
        ("Retnq", class::RET),
        ("Ud2", class::UD2),
        ("Jmp_rm64", class::JMP_IND),
        ("Shl_rm32_CL", class::DATA),
    ] {
        assert_eq!(form(n).class, c, "{n}");
    }
    // Determinismo (D1): duas gerações → mesmos bytes.
    for f in ["insn_cases.bin", "lifted_insns.cpp"] {
        assert_eq!(std::fs::read(dir.join("a").join(f)).unwrap(), std::fs::read(dir.join("b").join(f)).unwrap(), "{f}");
    }
    assert_eq!(a.cases_hash, b.cases_hash);
    // Bateria de contagens de shift por imediato: 0, 1, 7, 8, 15, 16, 31, 32, 63, 64, 255.
    let shl = form("Shl_rm64_imm8");
    let counts: Vec<u8> = shl.variants.iter().map(|v| v.shift_count).collect();
    for c in insn_tests::SHIFT_EDGES {
        assert!(counts.contains(&c), "Shl_rm64_imm8 sem contagem {c}: {counts:?}");
    }
    // Movaps/mulps m128 exigem 16 B alinhados; movss m32 percorre offsets 0..15 (RIP-relativo).
    assert!(form("Mulps_xmm_xmmm128/m").variants.iter().all(|v| v.mem_align == 16 && (!v.mem_rip || v.mem_rip_off % 16 == 0)));
    let subs: std::collections::BTreeSet<u32> = form("Movss_xmm_xmmm32/m").variants.iter().filter(|v| v.mem_rip).map(|v| v.mem_rip_off % 16).collect();
    assert!(subs.len() >= 5 && subs.iter().any(|s| s + 4 > 16), "movss RIP: {subs:?}");
    // ah/ch/dh/bh aparecem nas formas de 8 bits.
    assert!(form("Mov_r8_imm8").variants.iter().any(|v| v.ops[0].high8 == 1));
    let cases = std::fs::read(dir.join("a/insn_cases.bin")).unwrap();
    assert_eq!(&cases[..8], insn_tests::MAGIC);
    if have_clang() {
        let inc = root().join("runtime/include");
        sc_recomp::lift::compile::compile_object("clang++", &inc, &dir.join("a/lifted_insns.cpp"), &dir.join("a/lifted.o"), &["-DSC_TSO=1"])
            .unwrap_or_else(|e| panic!("{e}"));
    }
}

#[test]
fn gerador_188_formas_do_conjunto_de_99_por_cento() {
    let tsv = root().join("out/phase0/isa_forms.tsv");
    if !tsv.exists() {
        eprintln!("out/phase0/isa_forms.tsv ausente; pulando");
        return;
    }
    let dir = tmp("real");
    let cfg = EmitConfig { forms_path: tsv, out_dir: dir.clone(), vectors: 10_000, program: None, coverage: (99, 100) };
    let r = insn_tests::run(&cfg).unwrap();
    assert_eq!(r.forms.len(), 188);
    assert!(r.covered_total * 100 >= r.grand_total * 99);
    check_variants(&r);
    let mut by = [0usize; 8];
    for f in &r.forms {
        by[f.class as usize] += 1;
    }
    assert_eq!(by, [158, 22, 2, 1, 1, 2, 1, 1], "formas por classe");
}
