#!/usr/bin/env bash
# Reproducible one-command build of open-sc from a user's legal SimCity.app (macOS Apple Silicon).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

SIMCITY_APP="${SIMCITY_APP:-/Applications/SimCity.app}"
ULTRALIGHT_SDK=""
JOBS="$(sysctl -n hw.ncpu 2>/dev/null || echo 8)"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --app) SIMCITY_APP="$2"; shift 2 ;;
        --with-ultralight) ULTRALIGHT_SDK="$2"; shift 2 ;;
        --jobs|-j) JOBS="$2"; shift 2 ;;
        -h|--help)
            echo "Usage: $0 [--app /Applications/SimCity.app] [--with-ultralight <sdk-dir>] [--jobs N]"
            exit 0
            ;;
        *) echo "Unknown argument: $1" >&2; exit 1 ;;
    esac
done

BIN="$SIMCITY_APP/Contents/MacOS/SimCitysub"
if [[ ! -f "$BIN" ]]; then
    echo "ERROR: SimCitysub not found at: $BIN" >&2
    echo "Install SimCity: Complete Edition (macOS) or pass --app /path/to/SimCity.app" >&2
    exit 1
fi

echo "==> [1/6] Building Rust tools (sc-analyze, sc-recomp)..."
cargo build --release --workspace

echo "==> [2/6] Running Phase 0 audit & Phase 1 indexer on $BIN..."
./target/release/sc-analyze audit out/phase0 --bin "$BIN"
./target/release/sc-analyze index out/phase1 --bin "$BIN"

echo "==> [3/6] Extracting static class types, vtables, FNV hashes, and C++20 headers..."
TYPES_ARGS=(types --bin "$BIN" --db out/phase1/symbols.sqlite --out out/phase5/types_with_trace)
if [[ -d "$SIMCITY_APP/Contents/Resources/SimCityData" ]]; then
    TYPES_ARGS+=(--data-dir "$SIMCITY_APP/Contents/Resources/SimCityData")
fi
if [[ -f out/phase5/vptr_trace.tsv ]]; then
    TYPES_ARGS+=(--vptr-trace out/phase5/vptr_trace.tsv)
elif [[ -f metadata/vptr_trace.tsv ]]; then
    TYPES_ARGS+=(--vptr-trace metadata/vptr_trace.tsv)
fi
./target/release/sc-analyze "${TYPES_ARGS[@]}"

echo "==> [4/6] Emitting structured C++20 codebase into src/recomp/ (--typed --native-sig)..."
rm -rf src/recomp
./target/release/sc-recomp emit \
    --bin "$BIN" \
    --db out/phase1/symbols.sqlite \
    --fixups out/phase1/fixups.bin \
    --overrides overrides.toml \
    --typed --native-sig \
    --file-layout metadata/file_layout.toml \
    --annotate out/phase5/types_with_trace/types/vcall_annotations.json \
    --classes out/phase5/types_with_trace/types/classes.json \
    --renames metadata/renames.toml \
    --local-renames metadata/local_renames.toml \
    --jobs "$JOBS" \
    --out src/recomp

# Copy generated headers into src/recomp/headers/ for convenient browsing
mkdir -p src/recomp/headers
if [[ -d out/phase5/headers_named ]]; then
    cp -R out/phase5/headers_named/. src/recomp/headers/
elif [[ -d out/phase5/types_with_trace/headers ]]; then
    cp -R out/phase5/types_with_trace/headers/. src/recomp/headers/
fi

echo "==> [5/6] Compiling lifted game static library (out/phase3/recomp-build/libsc_recomp_game.a)..."
B="out/phase3/recomp-build"
rm -rf "$B/obj" "$B/libsc_recomp_game.a"
mkdir -p "$B/obj"
find src/recomp -name '*.cpp' -print0 | xargs -0 ls -S > "$B/sources.txt"
export B
xargs -P "$JOBS" -n 1 sh -c '
    rel="${1#src/recomp/}"
    obj="$B/obj/${rel%.cpp}.o"
    mkdir -p "$(dirname "$obj")"
    clang++ -arch arm64 -std=c++20 -O2 -fno-strict-aliasing -fwrapv -ffp-contract=off \
        -DSC_TSO=1 -Wall -Wextra -Wpedantic -Werror -I runtime/include -c "$1" -o "$obj"
' _ < "$B/sources.txt"
find "$B/obj" -name '*.o' | LC_ALL=C sort > "$B/objects.txt"
ZERO_AR_DATE=1 libtool -static -no_warning_for_no_symbols -o "$B/libsc_recomp_game.a" -filelist "$B/objects.txt"

echo "==> [6/6] Building native arm64 runtime, sc_headless, and sc_simcity..."
CMAKE_ARGS=(
    -S runtime -B out/build-arm64
    -DCMAKE_BUILD_TYPE=Release
    -DCMAKE_OSX_ARCHITECTURES=arm64
    "-DSC_BINARY_PATH=$BIN"
    "-DSC_DATA_DIR=$SIMCITY_APP/Contents/Resources/SimCityData"
)
if [[ -n "$ULTRALIGHT_SDK" ]]; then
    CMAKE_ARGS+=(-DSC_WITH_ULTRALIGHT=ON "-DSC_ULTRALIGHT_SDK=$ULTRALIGHT_SDK")
else
    CMAKE_ARGS+=(-DSC_WITH_ULTRALIGHT=OFF)
fi
cmake "${CMAKE_ARGS[@]}"
cmake --build out/build-arm64 -j "$JOBS"

echo ""
echo "Build complete!"
echo "  Headless binary : $ROOT/out/build-arm64/sc_headless"
echo "  Game binary     : $ROOT/out/build-arm64/sc_simcity"
echo "  Run tests       : ctest --test-dir out/build-arm64 --output-on-failure -j4"
