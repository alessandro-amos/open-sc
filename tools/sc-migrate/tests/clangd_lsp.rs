//! Teste REAL com o `/usr/bin/clangd` instalado: monta um mini-projeto C++20 em /tmp com
//! compile_commands.json, roda `sc-migrate apply-renames` (cliente LSP falando com o clangd de
//! verdade), confere o texto exato de todos os arquivos e compila o resultado com
//! `clang++ -std=c++20 -Wall -Wextra -Werror` (0 erros, 0 warnings).
//!
//! `SC_MIGRATE_SKIP_CLANGD=1` pula (máquinas sem clangd); aqui o padrão é falhar se faltar.

use std::path::{Path, PathBuf};
use std::process::Command;

const CLANGD: &str = "/usr/bin/clangd";
const BIN: &str = env!("CARGO_BIN_EXE_sc-migrate");

fn skip() -> bool {
    if std::env::var_os("SC_MIGRATE_SKIP_CLANGD").is_some() {
        eprintln!("SC_MIGRATE_SKIP_CLANGD: teste pulado");
        return true;
    }
    assert!(Path::new(CLANGD).exists(), "{CLANGD} não encontrado (use SC_MIGRATE_SKIP_CLANGD=1 para pular)");
    false
}

fn project(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = PathBuf::from(format!("/tmp/sc-migrate-clangd-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(d.join("src")).unwrap();
    let d = d.canonicalize().unwrap(); // /tmp → /private/tmp no macOS
    std::fs::write(d.join("src/cEcoGameEffect.h"), HEADER).unwrap();
    std::fs::write(d.join("src/effect.cpp"), EFFECT_CPP).unwrap();
    std::fs::write(d.join("src/user.cpp"), USER_CPP).unwrap();
    let entry = |f: &str| {
        serde_json::json!({
            "directory": d.to_string_lossy(),
            "file": format!("src/{f}"),
            "arguments": ["clang++", "-std=c++20", "-Wall", "-Wextra", "-Werror", "-c", format!("src/{f}")]
        })
    };
    let cc = serde_json::json!([entry("effect.cpp"), entry("user.cpp")]);
    std::fs::write(d.join("compile_commands.json"), serde_json::to_string_pretty(&cc).unwrap()).unwrap();
    d
}

fn run_apply(dir: &Path, renames: &str, extra: &[&str]) -> (bool, String) {
    std::fs::write(dir.join("renames.toml"), renames).unwrap();
    let o = Command::new(BIN)
        .arg("apply-renames")
        .arg("--renames")
        .arg(dir.join("renames.toml"))
        .arg("--compile-commands")
        .arg(dir)
        .arg("--clangd")
        .arg(CLANGD)
        .args(extra)
        .output()
        .unwrap();
    let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    (o.status.success(), out)
}

fn read(dir: &Path, f: &str) -> String {
    std::fs::read_to_string(dir.join("src").join(f)).unwrap()
}

/// Compila cada TU com -Werror; exige status 0 e stderr vazio (0 erros, 0 warnings).
fn compile_clean(dir: &Path) {
    for f in ["effect.cpp", "user.cpp"] {
        let o = Command::new("clang++")
            .args(["-std=c++20", "-Wall", "-Wextra", "-Werror", "-c"])
            .arg(dir.join("src").join(f))
            .arg("-o")
            .arg(dir.join(format!("{f}.o")))
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success() && err.trim().is_empty(), "clang++ {f}: status {} stderr:\n{err}", o.status);
    }
}

const HEADER: &str = r#"#pragma once
#include <cstdint>

namespace GB {
class cEcoGame;

class cEcoGameEffect {
public:
    explicit cEcoGameEffect(uint32_t unit) : field_60(0), field_68(unit) {}
    uint64_t Game() const { return field_60; }
    uint32_t Unit() const;
    void SetGame(uint64_t g);

    uint8_t pad_00[0x60];
    uint64_t field_60; // 0x60
    uint32_t field_68; // 0x68
    uint32_t field_6c; // 0x6c
};
static_assert(sizeof(cEcoGameEffect) == 0x70);

struct cOther {
    uint64_t field_60; // mesmo nome em outra classe: NÃO pode ser renomeado
};
} // namespace GB
"#;

const EFFECT_CPP: &str = r#"#include "cEcoGameEffect.h"

namespace GB {
uint32_t cEcoGameEffect::Unit() const { return field_68; }
void cEcoGameEffect::SetGame(uint64_t g) {
    field_60 = g;
    field_6c = field_68 + 1u;
}
uint64_t other_value(const cOther &o) { return o.field_60; }
} // namespace GB
"#;

const USER_CPP: &str = r#"#include "cEcoGameEffect.h"

uint64_t sum_effect(const GB::cEcoGameEffect &e) {
    // field_60 neste comentário NÃO deve ser renomeado
    const char *s = "field_68";
    return e.field_60 + e.field_68 + (s[0] == 'f' ? 0u : 1u);
}

static uint32_t local_demo(uint32_t v1) {
    uint32_t v2 = v1 * 2u;
    return v2 + v1;
}

uint32_t call_local(uint32_t x) { return local_demo(x); }
"#;

const RENAMES: &str = r#"schema_version = 1

[[rename]]
scope = "GB::cEcoGameEffect"
from = "field_60"
to = "mpEcoGame"

[[rename]]
scope = "GB::cEcoGameEffect"
from = "field_68"
to = "mUnitID"

[[rename]]
scope = "GB::cEcoGameEffect"
from = "field_6c"
to = "mNunca"
status = "proposed"
"#;

#[test]
fn clangd_renames_field_60_and_68_in_all_files_and_compiles_clean() {
    if skip() {
        return;
    }
    let d = project("rename");
    compile_clean(&d); // o projeto de partida compila limpo

    // dry-run: mostra as edições e não grava nada.
    let (ok, out) = run_apply(&d, RENAMES, &["--dry-run"]);
    assert!(ok, "{out}");
    assert!(out.contains("rename GB::cEcoGameEffect::field_60 → mpEcoGame (5 ocorrências)"), "{out}");
    assert!(out.contains("rename GB::cEcoGameEffect::field_68 → mUnitID (5 ocorrências)"), "{out}");
    assert_eq!(read(&d, "cEcoGameEffect.h"), HEADER);
    assert_eq!(read(&d, "effect.cpp"), EFFECT_CPP);
    assert_eq!(read(&d, "user.cpp"), USER_CPP);

    // Aplicação real.
    let (ok, out) = run_apply(&d, RENAMES, &[]);
    assert!(ok, "{out}");
    let header = read(&d, "cEcoGameEffect.h");
    let effect = read(&d, "effect.cpp");
    let user = read(&d, "user.cpp");
    let exp_header = HEADER
        .replace("field_60(0), field_68(unit)", "mpEcoGame(0), mUnitID(unit)")
        .replace("return field_60; }", "return mpEcoGame; }")
        .replace("    uint64_t field_60; // 0x60", "    uint64_t mpEcoGame; // 0x60")
        .replace("    uint32_t field_68; // 0x68", "    uint32_t mUnitID; // 0x68");
    assert_eq!(header, exp_header);
    assert!(header.contains("uint64_t field_60; // mesmo nome em outra classe"), "cOther::field_60 intocado");
    assert!(header.contains("uint32_t field_6c;"), "entrada `proposed` não aplicada sem --include-proposed");
    let exp_effect = EFFECT_CPP
        .replace("return field_68; }", "return mUnitID; }")
        .replace("    field_60 = g;", "    mpEcoGame = g;")
        .replace("field_6c = field_68 + 1u;", "field_6c = mUnitID + 1u;");
    assert_eq!(effect, exp_effect);
    assert!(effect.contains("return o.field_60;"), "acesso a cOther::field_60 intocado");
    let exp_user = USER_CPP.replace("return e.field_60 + e.field_68", "return e.mpEcoGame + e.mUnitID");
    assert_eq!(user, exp_user);
    assert!(user.contains("// field_60 neste comentário") && user.contains("\"field_68\""), "comentário/string intocados");

    compile_clean(&d);

    // Idempotente: reaplicar não muda nada.
    let (ok, out) = run_apply(&d, RENAMES, &[]);
    assert!(ok, "{out}");
    assert!(out.contains("já aplicado"), "{out}");
    assert_eq!(read(&d, "cEcoGameEffect.h"), exp_header);
    assert_eq!(read(&d, "effect.cpp"), exp_effect);
    assert_eq!(read(&d, "user.cpp"), exp_user);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn clangd_const_names_field_types_local_renames_and_atomic_abort() {
    if skip() {
        return;
    }
    let d = project("cmds");
    // Tipo de tamanho errado (1 B num campo de 8 B) aborta tudo, sem gravar nada.
    let bad = r#"schema_version = 1
[[rename]]
scope = "GB::cEcoGameEffect"
from = "field_68"
to = "mUnitID"
[[field_type]]
class = "GB::cEcoGameEffect"
offset = "0x60"
type = "uint8_t"
"#;
    let (ok, out) = run_apply(&d, bad, &[]);
    assert!(!ok, "{out}");
    assert!(out.contains("tamanho 1 B ≠ campo atual 8 B"), "{out}");
    assert_eq!(read(&d, "cEcoGameEffect.h"), HEADER);
    assert_eq!(read(&d, "effect.cpp"), EFFECT_CPP);

    let good = r#"schema_version = 1
[[rename]]
scope = "GB::cEcoGameEffect"
from = "field_60"
to = "mpEcoGame"
[[field_type]]
class = "GB::cEcoGameEffect"
offset = "0x60"
type = "GB::cEcoGame*"
[[field_type]]
class = "GB::cEcoGameEffect"
offset = "0x6c"
type = "int32_t"
[[const_name]]
scope = "GB::cEcoGameEffect"
value = "0x7"
name = "kParamUnitSlot"
[[local_rename]]
function = "local_demo"
from = "v2"
to = "nDoubled"
"#;
    // Projeto de partida cujos usos de field_60 compilam tanto com uint64_t quanto com ponteiro.
    std::fs::write(
        d.join("src/cEcoGameEffect.h"),
        HEADER
            .replace("uint64_t Game() const { return field_60; }", "bool HasGame() const { return field_60 != 0; }")
            .replace("void SetGame(uint64_t g);", "void ClearGame();"),
    )
    .unwrap();
    std::fs::write(d.join("src/effect.cpp"), EFFECT_CPP.replace("void cEcoGameEffect::SetGame(uint64_t g) {\n    field_60 = g;", "void cEcoGameEffect::ClearGame() {\n    field_60 = 0;")).unwrap();
    std::fs::write(d.join("src/user.cpp"), USER_CPP.replace("return e.field_60 + e.field_68", "return (e.field_60 ? 1u : 0u) + e.field_68")).unwrap();
    compile_clean(&d);
    let (ok, out) = run_apply(&d, good, &[]);
    assert!(ok, "{out}");
    let h = read(&d, "cEcoGameEffect.h");
    assert!(h.contains("    GB::cEcoGame *mpEcoGame; // 0x60"), "{h}");
    assert!(h.contains("    int32_t field_6c; // 0x6c"), "{h}");
    assert!(h.contains("static constexpr uint32_t kParamUnitSlot = 0x7u;"), "{h}");
    assert!(h.contains("static_assert(sizeof(cEcoGameEffect) == 0x70);"));
    let u = read(&d, "user.cpp");
    assert!(u.contains("uint32_t nDoubled = v1 * 2u;\n    return nDoubled + v1;"), "{u}");
    assert!(u.contains("(e.mpEcoGame ? 1u : 0u)"), "{u}");
    compile_clean(&d);

    // Idempotente.
    let (ok, out) = run_apply(&d, good, &[]);
    assert!(ok, "{out}");
    assert_eq!(read(&d, "cEcoGameEffect.h"), h);
    assert_eq!(read(&d, "user.cpp"), u);
    let _ = std::fs::remove_dir_all(&d);
}

/// Header no formato do `sc-analyze types` (Passo 5.1): membros `m_0x<hex>` e `static_assert(offsetof)`.
/// O rename do clangd não alcança membros dentro de `offsetof` (argumento de macro); o apply-renames
/// cobre isso confirmando o tipo via `textDocument/definition`. Referência em corpo de `#define`
/// não é coberta: a verificação pós-aplicação detecta o erro e restaura tudo.
#[test]
fn clangd_sc_analyze_style_header_offsetof_alias_and_rollback() {
    if skip() {
        return;
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = PathBuf::from(format!("/tmp/sc-migrate-clangd-5a-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(d.join("src")).unwrap();
    let d = d.canonicalize().unwrap();
    let header = r#"// Gerado por sc-analyze types (Fase 5, Passo 5.1B) — NÃO EDITAR.
#pragma once
#include <cstddef>
#include <cstdint>

namespace GB {
class cEcoGameEffect {
public:
    void* m_0x0;                             // +0x0 vptr
    uint8_t pad_0x8[0x58];
    uint64_t m_0x60;                         // +0x60 u64
    uint32_t m_0x68;                         // +0x68 u32
    uint32_t m_0x6c;                         // +0x6c u32
};
static_assert(offsetof(cEcoGameEffect, m_0x60) == 0x60);
static_assert(offsetof(GB::cEcoGameEffect, m_0x68) == 0x68);
static_assert(sizeof(cEcoGameEffect) == 0x70);
} // namespace GB
"#;
    std::fs::write(d.join("src/cEcoGameEffect.h"), header).unwrap();
    std::fs::write(d.join("src/effect.cpp"), "#include \"cEcoGameEffect.h\"\nuint64_t f(const GB::cEcoGameEffect &e) { return e.m_0x60 + e.m_0x68; }\n").unwrap();
    std::fs::write(d.join("src/user.cpp"), "#include \"cEcoGameEffect.h\"\nuint32_t g(GB::cEcoGameEffect &e) { e.m_0x6c = 1u; return e.m_0x68; }\n").unwrap();
    let entry = |f: &str| serde_json::json!({"directory": d.to_string_lossy(), "file": format!("src/{f}"), "arguments": ["clang++", "-std=c++20", "-c", format!("src/{f}")]});
    std::fs::write(d.join("compile_commands.json"), serde_json::json!([entry("effect.cpp"), entry("user.cpp")]).to_string()).unwrap();
    compile_clean(&d);

    // `field_60`/`field_68` resolvem para `m_0x60`/`m_0x68` (mesmo membro sem nome).
    let toml = "schema_version = 1\n[[rename]]\nscope = \"GB::cEcoGameEffect\"\nfrom = \"field_60\"\nto = \"mpEcoGame\"\n\
                [[rename]]\nscope = \"GB::cEcoGameEffect\"\nfrom = \"m_0x68\"\nto = \"mUnitID\"\n";
    let (ok, out) = run_apply(&d, toml, &[]);
    assert!(ok, "{out}");
    assert!(out.contains("+ 1 em offsetof") && out.contains("verificação pós-aplicação"), "{out}");
    let h = read(&d, "cEcoGameEffect.h");
    assert!(h.contains("static_assert(offsetof(cEcoGameEffect, mpEcoGame) == 0x60);"), "{h}");
    assert!(h.contains("static_assert(offsetof(GB::cEcoGameEffect, mUnitID) == 0x68);"), "{h}");
    assert!(h.contains("    uint64_t mpEcoGame;") && h.contains("    uint32_t mUnitID;"), "{h}");
    assert_eq!(read(&d, "effect.cpp"), "#include \"cEcoGameEffect.h\"\nuint64_t f(const GB::cEcoGameEffect &e) { return e.mpEcoGame + e.mUnitID; }\n");
    compile_clean(&d);

    // Referência no corpo de um #define: o clangd não renomeia → erro novo → rollback completo.
    let user_macro = "#include \"cEcoGameEffect.h\"\n#define SC_SLOT(e) ((e).m_0x6c)\nuint32_t g(GB::cEcoGameEffect &e) { return SC_SLOT(e) + e.m_0x6c; }\n";
    std::fs::write(d.join("src/user.cpp"), user_macro).unwrap();
    let before_h = read(&d, "cEcoGameEffect.h");
    let toml = "schema_version = 1\n[[rename]]\nscope = \"GB::cEcoGameEffect\"\nfrom = \"m_0x6c\"\nto = \"mSlot\"\n";
    let (ok, out) = run_apply(&d, toml, &[]);
    assert!(!ok && out.contains("arquivos restaurados"), "{out}");
    assert_eq!(read(&d, "cEcoGameEffect.h"), before_h);
    assert_eq!(read(&d, "user.cpp"), user_macro);
    compile_clean(&d);
    let _ = std::fs::remove_dir_all(&d);
}
