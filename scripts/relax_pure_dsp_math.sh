#!/bin/zsh
# relax_pure_dsp_math.sh — Selective TSO relaxation for verified sync-free DSP/Vorbis/RW/Skinning
# TUs + clean-room Rust `crates/sc-refpack` hook for EA::Refpack::InflateBuf (0x10014c390).
#
# Leaves src/recomp/ untouched, updates only the selected .o files in out/phase3/recomp-build/obj/,
# and re-archives out/phase3/recomp-build/libsc_recomp_game.a.
#
# Usage: scripts/relax_pure_dsp_math.sh [JOBS]
set -euo pipefail

cd "$(dirname "$0")/.."
B=out/phase3/recomp-build
J=${1:-$(sysctl -n hw.ncpu)}
CXX=${CXX:-clang++}
PLAIN_FLAGS="-arch arm64 -std=c++20 -O3 -fno-strict-aliasing -fwrapv -ffp-contract=off -DSC_MEM_PLAIN=1 -DSC_TSO=0 -Wall -Wextra -Wpedantic -Werror -I runtime/include"

if [ ! -d "$B/obj" ]; then
  echo "error: $B/obj missing — run out/phase3/recomp-build/build.sh first" >&2
  exit 1
fi

# 1. Build unified clean-room Rust staticlib (crates/sc-ffi: sc-refpack + sc-glassbox)
echo "[1/4] Building crates/sc-ffi (release)..."
cargo build --release -p sc-ffi

# 2. Mechanically verify 0 sync/threading/atomic markers in candidate pure-math/DSP TUs
SYNC_RE='pthread_|OSAtomic|semaphore_|CVDisplayLink|AudioUnit|AutoMutex|Mutex|Semaphore|SpinLock|AtomicInt|CreateThread|AkThread|__atomic_|atomic_thread_fence|sc_lock_'
CANDIDATES=(
  src/recomp/Wwise/SDK/source/SoundEngine/Codecs/AkVorbisDecoder/Tremor
  src/recomp/Wwise/SDK/source/SoundEngine/Plugins/Effects
  src/recomp/Wwise/SDK/source/SoundEngine/AkAudiolib/SoftwarePipeline
  src/recomp/Spark/RW
  src/recomp/Spark/SPGraphics/source/SPGraphicsSkinSinkSRT.cpp
)

SAFE_LIST="$B/pure_dsp_math_safe.txt"
VETO_LIST="$B/pure_dsp_math_veto.txt"
: > "$SAFE_LIST"
: > "$VETO_LIST"

while IFS= read -r f; do
  if grep -qE "$SYNC_RE" "$f"; then
    echo "$f" >> "$VETO_LIST"
  else
    echo "$f" >> "$SAFE_LIST"
  fi
done < <(find "${CANDIDATES[@]}" -name '*.cpp' | LC_ALL=C sort)

n_safe=$(wc -l < "$SAFE_LIST" | tr -d ' ')
n_veto=$(wc -l < "$VETO_LIST" | tr -d ' ')
echo "[2/4] Verified pure-math/DSP TUs: $n_safe safe, $n_veto vetoed (sync markers)"
if [ "$n_veto" -gt 0 ]; then
  sed 's/^/  vetoed: /' "$VETO_LIST"
fi

# 3. Recompile safe TUs with SC_MEM_PLAIN=1 -O3 (ODR-isolated via SC_MEM_ABI_NS)
echo "[3/4] Recompiling $n_safe TUs with -DSC_MEM_PLAIN=1 -O3 ($J jobs)..."
t0=$(date +%s)
export CXX PLAIN_FLAGS B
xargs -P "$J" -n 1 sh -c '
  rel=${1#src/recomp/}; o="$B/obj/${rel%.cpp}.o"; mkdir -p "$(dirname "$o")"
  $CXX $PLAIN_FLAGS -c "$1" -o "$o"
' _ < "$SAFE_LIST"

# 3b. Compile EACompression.cpp delegating sc_fn_10014c390 (EA::Refpack::InflateBuf) to Rust sc-refpack
EA_SRC="src/recomp/Core/UTFKernel/UTFFoundation/source/EACompression.cpp"
EA_OBJ="$B/obj/Core/UTFKernel/UTFFoundation/source/EACompression.o"
EA_TMP="$B/EACompression_rust_refpack.cpp"
python3 - "$EA_SRC" "$EA_TMP" <<'PY'
import sys
src_path, dst_path = sys.argv[1], sys.argv[2]
with open(src_path, "r", encoding="utf-8") as f:
    text = f.read()

target = """extern "C" void sc_fn_10014c390(CpuCtx *ctx) {
    ctx->rax = EA_Refpack_InflateBuf(ctx, ctx->rdi, ctx->rdx);
    ctx->rsp += 8; // ret
}"""
replacement = """extern "C" uint32_t sc_rust_refpack_inflate(void *dst, int dst_len, const void *src);
extern "C" void sc_fn_10014c390(CpuCtx *ctx) {
    (void)&EA_Refpack_InflateBuf;
    ctx->rax = sc_rust_refpack_inflate(
        reinterpret_cast<void *>(static_cast<uintptr_t>(ctx->rdi)),
        static_cast<int>(ctx->rsi),
        reinterpret_cast<const void *>(static_cast<uintptr_t>(ctx->rdx)));
    ctx->rsp += 8; // ret
}"""
assert text.count(target) == 1, f"expected 1 match for sc_fn_10014c390, got {text.count(target)}"
with open(dst_path, "w", encoding="utf-8") as f:
    f.write(text.replace(target, replacement, 1))
PY
$CXX ${=PLAIN_FLAGS} -c "$EA_TMP" -o "$EA_OBJ"
rm -f "$EA_TMP"

# 3c. Compile GBEcoGameScripts.cpp delegating GlassBox Slice 1 (13 hot leaf lookups) to Rust sc-glassbox
GB_SRC="src/recomp/GlassBox/GBLib/source/GBEcoGameScripts.cpp"
GB_OBJ="$B/obj/GlassBox/GBLib/source/GBEcoGameScripts.o"
GB_TMP="$B/GBEcoGameScripts_rust_gb.cpp"
TSO_FLAGS="-arch arm64 -std=c++20 -O2 -fno-strict-aliasing -fwrapv -ffp-contract=off -DSC_TSO=1 -Wall -Wextra -Wpedantic -Werror -I runtime/include"
python3 - "$GB_SRC" "$GB_TMP" <<'PY'
import sys
src_path, dst_path = sys.argv[1], sys.argv[2]
with open(src_path, "r", encoding="utf-8") as f:
    text = f.read()

decls = """struct ScGbRet { uint64_t rax; uint64_t rdx; };
extern "C" ScGbRet sc_rust_gb_scripts_index_from_id(uint64_t scripts, uint32_t map_off, uint32_t key);
extern "C" uint64_t sc_rust_gb_scripts_store_for_rule(uint64_t scripts, int32_t id);
extern "C" ScGbRet sc_rust_gb_scripts_unit_rule_from_index(uint64_t scripts, uint32_t id);
extern "C" uint64_t sc_rust_gb_scripts_map_rule_from_index(uint64_t scripts, uint32_t id);
extern "C" uint64_t sc_rust_gb_scripts_global_rule_from_index(uint64_t scripts, uint32_t id);
extern "C" ScGbRet sc_rust_gb_scripts_zone_rule_from_index(uint64_t scripts, uint32_t id);
"""
anchor = '#include "sc_typed_rt.h"\n'
assert text.count(anchor) == 1
text = text.replace(anchor, anchor + decls, 1)

hooks = [
    ("sc_fn_10043ed40", "GB_cEcoGameScripts_StoreForRule(ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_StoreForRule; ctx->rax = sc_rust_gb_scripts_store_for_rule(ctx->rdi, static_cast<int32_t>(ctx->rsi));"),
    ("sc_fn_10043ee10", "GB_cEcoGameScripts_IndexFromResourceID(ctx, ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_IndexFromResourceID; { const ScGbRet r = sc_rust_gb_scripts_index_from_id(ctx->rdi, 0x118u, static_cast<uint32_t>(ctx->rsi)); ctx->rax = r.rax; ctx->rdx = r.rdx; }"),
    ("sc_fn_10043ef70", "GB_cEcoGameScripts_IndexFromMapID(ctx, ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_IndexFromMapID; { const ScGbRet r = sc_rust_gb_scripts_index_from_id(ctx->rdi, 0x228u, static_cast<uint32_t>(ctx->rsi)); ctx->rax = r.rax; ctx->rdx = r.rdx; }"),
    ("sc_fn_10043f0c0", "GB_cEcoGameScripts_IndexFromUnitEntryID(ctx, ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_IndexFromUnitEntryID; { const ScGbRet r = sc_rust_gb_scripts_index_from_id(ctx->rdi, 0x2a0u, static_cast<uint32_t>(ctx->rsi)); ctx->rax = r.rax; ctx->rdx = r.rdx; }"),
    ("sc_fn_10043f370", "GB_cEcoGameScripts_IndexFromZoneEntryID(ctx, ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_IndexFromZoneEntryID; { const ScGbRet r = sc_rust_gb_scripts_index_from_id(ctx->rdi, 0x318u, static_cast<uint32_t>(ctx->rsi)); ctx->rax = r.rax; ctx->rdx = r.rdx; }"),
    ("sc_fn_10043f4a0", "GB_cEcoGameScripts_IndexFromPathEntryID(ctx, ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_IndexFromPathEntryID; { const ScGbRet r = sc_rust_gb_scripts_index_from_id(ctx->rdi, 0x4a0u, static_cast<uint32_t>(ctx->rsi)); ctx->rax = r.rax; ctx->rdx = r.rdx; }"),
    ("sc_fn_10043f5f0", "GB_cEcoGameScripts_IndexFromPointEntryID(ctx, ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_IndexFromPointEntryID; { const ScGbRet r = sc_rust_gb_scripts_index_from_id(ctx->rdi, 0x518u, static_cast<uint32_t>(ctx->rsi)); ctx->rax = r.rax; ctx->rdx = r.rdx; }"),
    ("sc_fn_10043f740", "GB_cEcoGameScripts_IndexFromPathFilterID(ctx, ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_IndexFromPathFilterID; { const ScGbRet r = sc_rust_gb_scripts_index_from_id(ctx->rdi, 0x590u, static_cast<uint32_t>(ctx->rsi)); ctx->rax = r.rax; ctx->rdx = r.rdx; }"),
    ("sc_fn_10043f8a0", "GB_cEcoGameScripts_IndexFromSinkEntryID(ctx, ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_IndexFromSinkEntryID; { const ScGbRet r = sc_rust_gb_scripts_index_from_id(ctx->rdi, 0x390u, static_cast<uint32_t>(ctx->rsi)); ctx->rax = r.rax; ctx->rdx = r.rdx; }"),
    ("sc_fn_10043fa70", "GB_cEcoGameScripts_UnitRuleFromIndex(ctx, ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_UnitRuleFromIndex; { const ScGbRet r = sc_rust_gb_scripts_unit_rule_from_index(ctx->rdi, static_cast<uint32_t>(ctx->rsi)); ctx->rax = r.rax; ctx->rdx = r.rdx; }"),
    ("sc_fn_10043fb00", "GB_cEcoGameScripts_MapRuleFromIndex(ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_MapRuleFromIndex; ctx->rax = sc_rust_gb_scripts_map_rule_from_index(ctx->rdi, static_cast<uint32_t>(ctx->rsi));"),
    ("sc_fn_10043fb30", "GB_cEcoGameScripts_GlobalRuleFromIndex(ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_GlobalRuleFromIndex; ctx->rax = sc_rust_gb_scripts_global_rule_from_index(ctx->rdi, static_cast<uint32_t>(ctx->rsi));"),
    ("sc_fn_10043fb60", "GB_cEcoGameScripts_ZoneRuleFromIndex(ctx, ctx->rdi, ctx->rsi)",
     "(void)&GB_cEcoGameScripts_ZoneRuleFromIndex; { const ScGbRet r = sc_rust_gb_scripts_zone_rule_from_index(ctx->rdi, static_cast<uint32_t>(ctx->rsi)); ctx->rax = r.rax; ctx->rdx = r.rdx; }"),
]
for fn_name, orig_call, rust_body in hooks:
    old = f'extern "C" void {fn_name}(CpuCtx *ctx) {{\n    ctx->rax = {orig_call};\n    ctx->rsp += 8; // ret\n}}'
    new = f'extern "C" void {fn_name}(CpuCtx *ctx) {{\n    {rust_body}\n    ctx->rsp += 8; // ret\n}}'
    assert text.count(old) == 1, f"expected 1 match for {fn_name}, got {text.count(old)}"
    text = text.replace(old, new, 1)

with open(dst_path, "w", encoding="utf-8") as f:
    f.write(text)
PY
$CXX ${=TSO_FLAGS} -c "$GB_TMP" -o "$GB_OBJ"
rm -f "$GB_TMP"

# 3d. Hook Wwise DSP kernels (sc-wwise-dsp) with automatic fallback to lifted code if declined
COMP_SRC="src/recomp/Wwise/SDK/source/SoundEngine/Plugins/Effects/AkCompressor/Win32/AkCompressorFX.cpp"
COMP_OBJ="$B/obj/Wwise/SDK/source/SoundEngine/Plugins/Effects/AkCompressor/Win32/AkCompressorFX.o"
COMP_TMP="$B/AkCompressorFX_rust.cpp"
python3 - "$COMP_SRC" "$COMP_TMP" <<'PY'
import sys
src_path, dst_path = sys.argv[1], sys.argv[2]
text = open(src_path, encoding="utf-8").read()
old = """extern "C" void sc_fn_100592a78(CpuCtx *ctx) {
    const uint64_t sp = ctx->rsp; // rsp da entrada (frame: sp - K; endereço de retorno em sp)
    ctx->rsp -= 0x78; // frame do original (prólogo eliminado): os chamados veem o mesmo rsp
    ctx->rax = CAkCompressorFX_ProcessLinked(ctx, sp, ctx->rdi, ctx->rsi, ctx->rdx);
    ctx->rsp += 0x80; // frame + ret
}"""
new = """extern "C" int32_t sc_rust_ak_compressor_process_linked(void *self, void *buf, const void *params, const float *gain_table, uint32_t mxcsr);
extern "C" void sc_fn_100592a78(CpuCtx *ctx) {
    if (sc_rust_ak_compressor_process_linked(
            reinterpret_cast<void *>(static_cast<uintptr_t>(ctx->rdi)),
            reinterpret_cast<void *>(static_cast<uintptr_t>(ctx->rsi)),
            reinterpret_cast<const void *>(static_cast<uintptr_t>(ctx->rdx)),
            reinterpret_cast<const float *>(static_cast<uintptr_t>(sc_img(ctx, 0xe1f520ull))),
            ctx->mxcsr) == 0) {
        ctx->rsp += 8; // ret
        return;
    }
    const uint64_t sp = ctx->rsp;
    ctx->rsp -= 0x78;
    ctx->rax = CAkCompressorFX_ProcessLinked(ctx, sp, ctx->rdi, ctx->rsi, ctx->rdx);
    ctx->rsp += 0x80;
}"""
assert text.count(old) == 1
open(dst_path, "w", encoding="utf-8").write(text.replace(old, new, 1))
PY
$CXX ${=PLAIN_FLAGS} -c "$COMP_TMP" -o "$COMP_OBJ"
rm -f "$COMP_TMP"

LIM_SRC="src/recomp/Wwise/SDK/source/SoundEngine/Plugins/Effects/AkPeakLimiter/Win32/AkPeakLimiterFX.cpp"
LIM_OBJ="$B/obj/Wwise/SDK/source/SoundEngine/Plugins/Effects/AkPeakLimiter/Win32/AkPeakLimiterFX.o"
LIM_TMP="$B/AkPeakLimiterFX_rust.cpp"
python3 - "$LIM_SRC" "$LIM_TMP" <<'PY'
import sys
src_path, dst_path = sys.argv[1], sys.argv[2]
text = open(src_path, encoding="utf-8").read()
old = """extern "C" void sc_fn_100593e68(CpuCtx *ctx) {
    const uint64_t sp = ctx->rsp; // rsp da entrada (frame: sp - K; endereço de retorno em sp)
    ctx->rsp -= 0xd8; // frame do original (prólogo eliminado): os chamados veem o mesmo rsp
    ctx->rax = CAkPeakLimiterFX_ProcessLinked(ctx, sp, ctx->rdi, ctx->rsi);
    ctx->rsp += 0xe0; // frame + ret
}"""
new = """extern "C" int32_t sc_rust_ak_peaklimiter_process_linked(void *self, void *buf, const float *gain_table, uint32_t mxcsr);
extern "C" void sc_fn_100593e68(CpuCtx *ctx) {
    if (sc_rust_ak_peaklimiter_process_linked(
            reinterpret_cast<void *>(static_cast<uintptr_t>(ctx->rdi)),
            reinterpret_cast<void *>(static_cast<uintptr_t>(ctx->rsi)),
            reinterpret_cast<const float *>(static_cast<uintptr_t>(sc_img(ctx, 0xe1f6e0ull))),
            ctx->mxcsr) == 0) {
        ctx->rsp += 8; // ret
        return;
    }
    const uint64_t sp = ctx->rsp;
    ctx->rsp -= 0xd8;
    ctx->rax = CAkPeakLimiterFX_ProcessLinked(ctx, sp, ctx->rdi, ctx->rsi);
    ctx->rsp += 0xe0;
}"""
assert text.count(old) == 1
open(dst_path, "w", encoding="utf-8").write(text.replace(old, new, 1))
PY
$CXX ${=PLAIN_FLAGS} -c "$LIM_TMP" -o "$LIM_OBJ"
rm -f "$LIM_TMP"

MDCT_SRC="src/recomp/Wwise/SDK/source/SoundEngine/Codecs/AkVorbisDecoder/Tremor/FloatingPoint/mdct.cpp"
MDCT_OBJ="$B/obj/Wwise/SDK/source/SoundEngine/Codecs/AkVorbisDecoder/Tremor/FloatingPoint/mdct.o"
MDCT_TMP="$B/mdct_rust.cpp"
python3 - "$MDCT_SRC" "$MDCT_TMP" <<'PY'
import sys
src_path, dst_path = sys.argv[1], sys.argv[2]
text = open(src_path, encoding="utf-8").read()
decls = """extern "C" int32_t sc_rust_mdct_backward(int32_t n, float *buf, const float *s0, const float *s1, uint32_t mxcsr);
extern "C" int32_t sc_rust_mdct_unroll_lap(int32_t n0, int32_t n1, int32_t lw, int32_t w,
    const float *inp, const float *right, const float *w0, const float *w1,
    int16_t *out, int32_t step, int32_t start, int32_t end, uint32_t mxcsr);
"""
anchor = '#include "sc_typed_rt.h"\n'
assert text.count(anchor) == 1
text = text.replace(anchor, anchor + decls, 1)

old_bw = 'extern "C" void sc_fn_10058d010(CpuCtx *ctx) {'
new_bw = """static void sc_lifted_10058d010(CpuCtx *ctx);
extern "C" void sc_fn_10058d010(CpuCtx *ctx) {
    if (sc_rust_mdct_backward(
            static_cast<int32_t>(ctx->rdi),
            reinterpret_cast<float *>(static_cast<uintptr_t>(ctx->rsi)),
            reinterpret_cast<const float *>(static_cast<uintptr_t>(sc_img(ctx, 0xe0ba80ull))),
            reinterpret_cast<const float *>(static_cast<uintptr_t>(sc_img(ctx, 0xe0ca80ull))),
            ctx->mxcsr) == 0) {
        ctx->rsp += 8; // ret
        return;
    }
    sc_lifted_10058d010(ctx);
}
static void sc_lifted_10058d010(CpuCtx *ctx) {"""
assert text.count(old_bw) == 1
text = text.replace(old_bw, new_bw, 1)

old_ul = 'extern "C" void sc_fn_10058dd00(CpuCtx *ctx) {'
new_ul = """static void sc_lifted_10058dd00(CpuCtx *ctx);
extern "C" void sc_fn_10058dd00(CpuCtx *ctx) {
    const uint64_t sp = ctx->rsp;
    if (sc_rust_mdct_unroll_lap(
            static_cast<int32_t>(ctx->rdi),
            static_cast<int32_t>(ctx->rsi),
            static_cast<int32_t>(ctx->rdx),
            static_cast<int32_t>(ctx->rcx),
            reinterpret_cast<const float *>(static_cast<uintptr_t>(ctx->r8)),
            reinterpret_cast<const float *>(static_cast<uintptr_t>(ctx->r9)),
            reinterpret_cast<const float *>(static_cast<uintptr_t>(sc_load64(sp + 8))),
            reinterpret_cast<const float *>(static_cast<uintptr_t>(sc_load64(sp + 16))),
            reinterpret_cast<int16_t *>(static_cast<uintptr_t>(sc_load64(sp + 24))),
            static_cast<int32_t>(sc_load64(sp + 32)),
            static_cast<int32_t>(sc_load64(sp + 40)),
            static_cast<int32_t>(sc_load64(sp + 48)),
            ctx->mxcsr) == 0) {
        ctx->rsp += 8; // ret
        return;
    }
    sc_lifted_10058dd00(ctx);
}
static void sc_lifted_10058dd00(CpuCtx *ctx) {"""
assert text.count(old_ul) == 1
text = text.replace(old_ul, new_ul, 1)

open(dst_path, "w", encoding="utf-8").write(text)
PY
$CXX ${=PLAIN_FLAGS} -c "$MDCT_TMP" -o "$MDCT_OBJ"
rm -f "$MDCT_TMP"

t1=$(date +%s)
echo "  recompiled $((n_safe + 5)) TUs in $((t1 - t0))s (0 warnings, 0 errors)"

# 4. Re-archive libsc_recomp_game.a reproducibly
echo "[4/4] Re-archiving $B/libsc_recomp_game.a..."
find "$B/obj" -name '*.o' | LC_ALL=C sort > "$B/objects.txt"
ZERO_AR_DATE=1 libtool -static -no_warning_for_no_symbols -o "$B/libsc_recomp_game.a" -filelist "$B/objects.txt"
ls -lh "$B/libsc_recomp_game.a"
