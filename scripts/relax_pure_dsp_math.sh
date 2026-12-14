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

# 1. Ensure clean-room Rust sc-refpack staticlib is built
if [ ! -f target/release/libsc_refpack.a ]; then
  echo "[1/4] Building crates/sc-refpack (release)..."
  cargo build --release -p sc-refpack
fi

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
t1=$(date +%s)
echo "  recompiled $((n_safe + 1)) TUs in $((t1 - t0))s (0 warnings, 0 errors)"

# 4. Re-archive libsc_recomp_game.a reproducibly
echo "[4/4] Re-archiving $B/libsc_recomp_game.a..."
find "$B/obj" -name '*.o' | LC_ALL=C sort > "$B/objects.txt"
ZERO_AR_DATE=1 libtool -static -no_warning_for_no_symbols -o "$B/libsc_recomp_game.a" -filelist "$B/objects.txt"
ls -lh "$B/libsc_recomp_game.a"
