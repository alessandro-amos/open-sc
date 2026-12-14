//! Acabamento visual: `self->campo` (`sc::FieldAt`/`sc::AddrAt` de `runtime/include/sc_typed_rt.h`)
//! compilado com `-Wall -Wextra -Wpedantic -Werror -fsanitize=undefined` (O0 e O2, `SC_TSO=1`) e
//! executado: a mesma função escrita com a visão e com `sc::field_get/field_set` deixa a memória guest,
//! o retorno e os argumentos do `ctx` idênticos (campo desalinhado, larguras diferentes, `?:`,
//! cópia campo-a-campo, endereço de objeto embutido, argumento de chamada).

use std::path::Path;
use std::process::Command;

const PROG: &str = r#"
#include "sc_lift_rt.h"
#include "sc_typed_rt.h"
#include <cstdio>
#include <cstring>
#include <type_traits>

namespace {
struct ScView_GB_cEcoGameEffect { // GB::cEcoGameEffect
    uint64_t raw_;
    sc::FieldAt<uint8_t, 0x20> mbIsRunning;
    sc::AddrAt<0x28> mTransform;
    sc::FieldAt<uint64_t, 0x60> mpEcoGame;
    sc::FieldAt<uint32_t, 0x68> mnUnitTypeId;
    sc::FieldAt<uint64_t, 0x6c> mSlotRef;
    SC_ALWAYS_INLINE explicit ScView_GB_cEcoGameEffect(uint64_t p) : raw_(p), mbIsRunning(p), mTransform(p), mpEcoGame(p), mnUnitTypeId(p), mSlotRef(p) {}
    SC_ALWAYS_INLINE const ScView_GB_cEcoGameEffect *operator->() const { return this; }
    SC_ALWAYS_INLINE operator uint64_t() const { return raw_; }
};
static_assert(sizeof(sc::FieldAt<uint32_t, 0x68>) == 8 && sizeof(sc::AddrAt<0x28>) == 8);
static_assert(std::is_standard_layout_v<ScView_GB_cEcoGameEffect>);
} // namespace

__attribute__((noinline)) static uint64_t with_view(CpuCtx *ctx, uint64_t pThis, uint64_t rax) {
    const ScView_GB_cEcoGameEffect self{pThis};
    uint64_t rdi = self->mpEcoGame;
    if (self->mnUnitTypeId != 0u) {
        rdi += self->mnUnitTypeId;
    }
    self->mnUnitTypeId = 0x0u;
    self->mSlotRef = rax;
    self->mbIsRunning = static_cast<uint8_t>(static_cast<int32_t>(rax) >= 0);
    uint64_t rcx = self->mSlotRef.get<uint32_t>();
    self->mSlotRef.set<uint32_t>(static_cast<uint32_t>(rcx + 1u));
    rcx = rax > 5 ? self->mpEcoGame.get() : rax;
    self->mnUnitTypeId = self->mnUnitTypeId;
    self->mTransform.set<uint32_t>(self->mTransform.get<uint32_t>() ^ 0xA5A5u);
    sc::detail::set_args(ctx, self, self->mpEcoGame, self->mTransform.addr(), self->mbIsRunning);
    return rdi + rcx + (self->mTransform.addr() - self) + static_cast<uint64_t>(-self->mbIsRunning);
}

__attribute__((noinline)) static uint64_t with_off(CpuCtx *ctx, uint64_t self, uint64_t rax) {
    uint64_t rdi = sc::field_get<uint64_t>(self, 0x60);
    if (sc::field_get<uint32_t>(self, 0x68) != 0u) {
        rdi += sc::field_get<uint32_t>(self, 0x68);
    }
    sc::field_set<uint32_t>(self, 0x68, 0x0u);
    sc::field_set<uint64_t>(self, 0x6c, rax);
    sc::field_set<uint8_t>(self, 0x20, static_cast<uint8_t>(static_cast<int32_t>(rax) >= 0));
    uint64_t rcx = sc::field_get<uint32_t>(self, 0x6c);
    sc::field_set<uint32_t>(self, 0x6c, static_cast<uint32_t>(rcx + 1u));
    rcx = rax > 5 ? sc::field_get<uint64_t>(self, 0x60) : rax;
    sc::field_set<uint32_t>(self, 0x68, sc::field_get<uint32_t>(self, 0x68));
    sc::field_set<uint32_t>(self, 0x28, sc::field_get<uint32_t>(self, 0x28) ^ 0xA5A5u);
    sc::detail::set_args(ctx, self, sc::field_get<uint64_t>(self, 0x60), self + 0x28, sc::field_get<uint8_t>(self, 0x20));
    return rdi + rcx + 0x28 + static_cast<uint64_t>(-static_cast<int>(sc::field_get<uint8_t>(self, 0x20)));
}

int main() {
    alignas(16) static unsigned char a[0x100], b[0x100];
    for (int i = 0; i < 0x100; i++) a[i] = b[i] = static_cast<unsigned char>(i * 37 + 11);
    static CpuCtx ca, cb;
    std::memset(&ca, 0, sizeof ca);
    std::memset(&cb, 0, sizeof cb);
    const uint64_t raxs[] = {0, 1, 7, 0x80000000ull, 0xFFFFFFFFull, 0x123456789ABCDEF0ull};
    for (uint64_t rax : raxs) {
        const uint64_t ra = with_view(&ca, reinterpret_cast<uint64_t>(a), rax);
        const uint64_t rb = with_off(&cb, reinterpret_cast<uint64_t>(b), rax);
        // rdi = this, rsi = mpEcoGame (conteúdo), rdx = &mTransform, rcx = mbIsRunning
        const uint64_t pa = reinterpret_cast<uint64_t>(a), pb = reinterpret_cast<uint64_t>(b);
        if (ra != rb || std::memcmp(a, b, sizeof a) != 0 || ca.rdi - pa != cb.rdi - pb || ca.rdi != pa || ca.rsi != cb.rsi || ca.rdx - pa != cb.rdx - pb ||
            ca.rdx != pa + 0x28 || ca.rcx != cb.rcx) {
            std::printf("DIVERGE rax=%llx\n", static_cast<unsigned long long>(rax));
            return 1;
        }
    }
    std::printf("OK\n");
    return 0;
}
"#;

#[test]
fn self_seta_campo_ubsan_wpedantic_o0_o2() {
    if !Command::new("clang++").arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("clang++ ausente; pulando");
        return;
    }
    let inc = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/include");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-view-ubsan");
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("view.cpp");
    std::fs::write(&src, PROG).unwrap();
    for opt in ["-O0", "-O2"] {
        let exe = dir.join(format!("view{opt}"));
        let out = Command::new("clang++")
            .args(["-std=c++20", opt, "-fno-strict-aliasing", "-fwrapv", "-ffp-contract=off", "-DSC_TSO=1"])
            .args(["-Wall", "-Wextra", "-Wpedantic", "-Werror", "-Wno-unused-function"])
            .args(["-fsanitize=undefined", "-fno-sanitize-recover=all"])
            .arg("-I")
            .arg(&inc)
            .arg(&src)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(out.status.success(), "{opt}: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "{opt}: 0 warnings: {}", String::from_utf8_lossy(&out.stderr));
        let run = Command::new(&exe).output().unwrap();
        let so = String::from_utf8_lossy(&run.stdout);
        let se = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success() && so.trim() == "OK" && se.is_empty(), "{opt}: {so}\n{se}");
    }
}
