# `open-sc` Agent Playbook & Handoff Guide

> **For any new AI agent / Claude / Opus session:** Read this file and [CRATES_ROADMAP.md](CRATES_ROADMAP.md) first. Everything needed to continue development with zero re-explanation is documented here.

---

## 1. Mission & Legal / Clean-Room Boundary

- **Repository:** `https://github.com/alessandro-amos/open-sc` (LGPL-3.0-or-later)
- **Goal:** Full clean-room Rust reimplementation of SimCity (2013, Aspyr macOS 64-bit) — like OpenRCT2 — using our static recompilation (`src/recomp/`, **gitignored**) and the untouched original x86_64 binary running under **Rosetta 2** (`out/build-x86_64/sc_oracle_headless`) as a 100% bit-identical differential verification oracle.
- **Strict legal hygiene:**
  - `src/recomp/` and `out/` are **gitignored** and MUST NEVER be committed.
  - Zero EA/Maxis assets, shaders, or lifted code may ever be committed to git.
  - Every Rust crate under `crates/` is 100% clean-room original Rust (or depends on MIT-licensed community crates from Fluffy-SC2013's OpenSCP SDK).
  - Do NOT commit untracked `tools/openscp-diff/` unless explicitly requested.

---

## 2. Current Verified State (as of 2026-12-14)

### Live Clean-Room Rust Crates Running Inside `sc_headless` & `sc_simcity`
All live Rust code is linked into C++ through a **single unified staticlib `crates/sc-ffi` (`target/release/libsc_ffi.a`)** on ARM64 only (keeping the x86_64 Rosetta 2 oracle running 100% untouched original binary code):

1. **`crates/sc-refpack`** — `🟢 LIVE`
   - Replaces `EA::Refpack::InflateBuf` (`0x10014c390`) via `sc_rust_refpack_inflate`.
   - Core is `#![forbid(unsafe_code)]`; 7/7 tests passing.
   - **3.3× faster** (`-69.5%` RefPack CPU, `p99` frame time dropped from 222 ms → 75.8 ms); `sc_headless_dbpf` decompresses 64 retail `.package` records (6.74 MB) in 0.14 s with exact SHA-256.
2. **`crates/sc-glassbox`** (Slice 1) — `🟢 LIVE`
   - Replaces all **13 hot leaf functions** of `GB::cEcoGameScripts` (~8.6% of GlassBox simulation self CPU): 8 `IndexFrom*ID` binary searches (`0x10043ee10`, `ef70`, `f0c0`, `f370`, `f4a0`, `f5f0`, `f740`, `f8a0`), `UnitRuleFromIndex` (`fa70`), `MapRuleFromIndex` (`fb00`), `GlobalRuleFromIndex` (`fb30`), `ZoneRuleFromIndex` (`fb60`), `StoreForRule` (`ed40`).
   - Core is `#![forbid(unsafe_code)]` via `GuestMem` trait; `sc_ffi` implements `HostMem` with Acquire/Release atomics matching `SC_TSO=1`.
   - Verified **100% byte-identical** vs Rosetta 2 across 200 ticks / 5 save checkpoints (`SimTicks 206..406`), and `sc_headless_ecogame` dropped from 3.27 s → **2.78 s**.
3. **`crates/sc-wwise-dsp`** — `🟢 LIVE`
   - Replaces the **4 hottest Wwise audio DSP & Tremor Vorbis kernels** via `crates/sc-ffi/src/dsp.rs` (`sc_rust_ak_compressor_process_linked`, `sc_rust_ak_peaklimiter_process_linked`, `sc_rust_mdct_backward`, `sc_rust_mdct_unroll_lap`).
   - Core is `#![forbid(unsafe_code)]` with zero external deps; 51 unit tests + **2,096/2,096 cases verified bit-exact** against the lifted C++ & original binary LUTs under both MXCSR `0x1F80` and `0x9F80`.
   - Measured live steady-state macOS `sample` CPU profile (CoreAudio active, `errors=0`, 1,236,992 frames):
     - `mdct_backward`: `180 → 91` samples (**2.0× faster**)
     - `CAkCompressorFX::ProcessLinked`: `114 → 33` samples (**3.45× faster**)
     - `CAkPeakLimiterFX::ProcessLinked` (`80`) & `mdct_unroll_lap` (`35`): dropped completely out of Top 15 (`<25` samples each)
     - Remaining lifted `Wwise/SDK`: `596 → 116` samples (`20.6% → 5.5%`); **total active CPU: `3,686` (orig) → `2,900` (Track 1) → `2,102` (Wave 1, `-43.0%` vs original, `-27.5%` vs Track 1)**.
   - Verified **8/8 ctests** + **200-tick Rosetta 2 parity (5 saves) 100% byte-identical**.

### Active & Tested Clean-Room Renderer / Verification Crates
3. **`crates/sc-shader`** (`naga 31.0.1`, `#![forbid(unsafe_code)]`) — `🟡 ACTIVE`
   - GLSL `#version 150` → Vulkan GLSL 450 canonicalizer + `naga` validator + uniform reflection + WGSL emitter.
   - **150 / 150 (100%) of all real SimCity shaders** (dumped locally to gitignored `out/phase5/gl_shaders/`) compile, validate, and emit valid WGSL in ~2.5 s.
4. **`crates/sc-gl2wgpu`** (`wgpu 31.0.1`, Metal/Vulkan/DX12) — `🟡 ACTIVE`
   - GL 3.2 Core → `wgpu` core (`enums.rs`, `ring.rs`, `state.rs`, `lib.rs`).
   - Passes real headless **Apple Metal GPU** clear + GLSL 150 shader + uniform ring + GL Y-flip top-down RGB8 readback tests.
   - Empirical Ultra census committed in `metadata/gl_census.tsv`: **only 94 / 328 OpenGL functions** actually run (0 geometry shaders, 0 UBOs, 3 draw calls: `glDrawElements`, `glDrawArrays`, `glDrawElementsInstanced`; `glTexParameteri` called 892,481× in 5 s → 1 ns cached check in `sc-gl2wgpu`).
5. **`crates/sc-imgdiff`** (`#![forbid(unsafe_code)]`, zero deps) — `🟡 ACTIVE`
   - Binary PPM comparator: PSNR (RGB & BT.709 Y), Wang 11×11 Gaussian SSIM + worst 64×64 tile SSIM, heatmap export, Tier A/B/C gates, 4/4 tests + mutation tests.

### Full 64-Crate Workspace (Wave 0 & Wave 1 Complete!)
- All **64 workspace crates** (8 existing + 56 Wave 1–12 crates) exist in `crates/`, registered in root `Cargo.toml`, with acyclic 12-layer `sc-*` dependencies verified by `./scripts/wave_gate.sh workspace` (0 errors, 0 warnings). See [CRATES_ROADMAP.md](CRATES_ROADMAP.md).
- **Wave 1 (6/6 DONE — 351 new unit tests, `#![forbid(unsafe_code)]`, 0 external deps):**
  - `sc-kernel` (`71` tests + 2 doctests): FNV-1 32/64, DJB2, `SPIDFromName`, CRC-16/24/32/64, `ResourceKey`, `SPKeyFromName`, `KeyGenerator`, `MessageServer`, ctype/string/endian/bits.
  - `sc-math` (`54` tests + `2^32` exhaustive Rosetta 2 `rcp`/`rsqrt` hash check): exact `sc_fp.h` `Mxcsr` DAZ+FTZ/NaN/cvtt, Rosetta 2 LUTs, Vec2/3/4, Mat3/4, Quat, Transform, splines.
  - `sc-guest` (`70` tests + 1 doctest): `GuestMem`/`CheckedMem`/`VecMem`/`SliceMem`/`GuestAlloc`, `GuestAddr`/`GuestPtr<T>`, EASTL `Vector`/`VectorMap`/`Deque`/`String`/`String16`/`AutoRefCount`/`Vtable`.
  - `sc-testkit` (`62` tests): Rosetta 2 summary TSV diff, PCM bit-exact + SNR comparator, `SCSHREC1`/`SCSHOUT1` shadow replay, golden ratchet, FNV-1a/SHA-256.
  - `sc-image` (`43` tests): BGRA↔RGBA + Ultralight dirty-rect swizzle, BC1/BC2/BC3 (DXT1/3/5), sRGB NPOT mipmaps, DDS (+DX10/cubemap/volume).
  - `sc-wwise-dsp` (`51` tests + 2,096/2,096 bit-exact cases — **`🟢 LIVE` in `sc_simcity` & `sc_headless`**): `Mxcsr` audio FP, compressor, peak limiter, Tremor MDCT backward & unroll/lap.

### C++ Runtime / Gameplay Fixes Already Shipped on `main`
- **Ultralight keyboard typing:** synced `self + 0x179` (`HasTextInputFocus`) in `src/manual/sc_manual_ultralight.cpp`.
- **Windowing / Direct-to-Display / Resolution list / Auto-HiDPI:**
  - `SDL_HINT_VIDEO_MAC_FULLSCREEN_SPACES = "0"` in `sc_shims_gl_real.cpp` & `sc_manual_sdl3.cpp` (disables macOS Spaces green-button hijack, enables instant exclusive Direct-to-Display via `SDL_SetWindowFullscreenMode`).
  - Early `populate_display_modes()` in `sc_manual_sdl3_configure()` (before `_main` / `SPAppConfigManager` runs) reporting real desktop resolution instead of `1280×720`.
  - Auto-HiDPI enabled for interactive visible windows (`--no-high-dpi` opt-out; `--hidden`/`--deterministic` unchanged).
- **Audio & TSO performance:**
  - Interactive audio aligned to Wwise's native 1024-frame mix quantum (`sc_simcity.cpp`).
  - Mechanical TSO Tier 0a (`sc_typed_rt.h`: `-42.4%` `stlr`, `-20.6%` `dmb`).
  - C++20 ODR `inline namespace SC_MEM_ABI_NS` in `sc_mem.h` / `sc_typed_rt.h` + `scripts/relax_pure_dsp_math.sh` compiling 130 mechanically verified sync-free DSP/Vorbis/RW/Skinning TUs with `-DSC_MEM_PLAIN=1 -O3` (`-43.7%` Wwise CPU, `-21.3%` total active CPU).
- **Live gameplay coverage (`out/phase5/gameplay_gate/covered_guest_addrs_grand.txt`):**
  - Pure Game Live: **73.33%** (`38,995 / 53,174`), Offline Live: **65.56%** (`66,263 / 101,072`), 0 real tree-shaking false negatives.
- **OpenSCP SDK upstream contributions (Fluffy-SC2013, MIT):**
  - PR #36 (`sc-properties` raw TAB tolerance in locale JSON), PR #37 (`sc-argscript` `-ifNot` + Python `testClear` mask).

---

## 3. How We Work: The Parallel Wave Methodology

1. **Always use parallel `claude -p --model opus` workers** (never slow serial one-by-one work when crates are independent in the DAG).
   - **Zsh quoting rule:** Always pass the prompt inside **single quotes** (`claude -p --model opus --dangerously-skip-permissions --allowedTools "Read,Grep,Glob,Edit,Write,Bash" -- '...'`) so zsh never expands backticks or `$`.
2. **1 crate = 1 agent (strict file ownership):**
   - Each parallel agent ONLY creates/edits files under `crates/<its-crate>/**`.
   - Parallel agents NEVER touch root `Cargo.toml`, `Cargo.lock`, `crates/sc-ffi`, or `scripts/`.
   - Only the coordinator/integrator edits root `Cargo.toml`, `Cargo.lock`, `crates/sc-ffi`, `scripts/relax_pure_dsp_math.sh`, and `CRATES_ROADMAP.md` between waves.
3. **Isolated fast gate per agent (zero Cargo lock contention):**
   - Each agent validates with `./scripts/wave_gate.sh agent <crate>`, which sets `CARGO_TARGET_DIR=target/agents/<crate>` and runs `cargo check --tests`, `cargo test --lib`, and `cargo clippy --tests -- -D warnings`.
   - Agents do NOT rebuild `sc_simcity` or `libsc_recomp_game.a`.
4. **Idiomatic Rust standard for every crate:**
   - Core MUST have `#![forbid(unsafe_code)]`, typed `Error` enum + `Result<T>`, `Option`, traits/enums, doc comments, and thorough unit tests (including edge cases and mutation tests).
   - `crates/sc-ffi` is the **ONLY** `staticlib` and the **ONLY** crate with `unsafe extern "C"`. Never link two Rust `staticlib`s into the same binary (causes duplicate `std` symbol errors).
5. **Batch integration & Rosetta 2 gate at the end of every wave:**
   - Coordinator runs `./scripts/wave_gate.sh workspace` and `cargo test --workspace --exclude sc-analyze --exclude sc-recomp`.
   - Hooks live replacement functions in `crates/sc-ffi` + `scripts/relax_pure_dsp_math.sh` (ARM64 only!).
   - **CRITICAL:** Never use `mode = "manual"` in `overrides.toml` for Rust replacements — `overrides.toml` also patches the x86_64 Rosetta 2 oracle, which would compare Rust against Rust instead of Rust against the original binary! Keep hooks ARM64-only (in `scripts/relax_pure_dsp_math.sh`, or a future `mode = "rust"` in `sc-recomp`).
   - Rebuild `libsc_ffi.a` + `libsc_recomp_game.a` + `out/build-arm64/{sc_headless,sc_simcity}` once per wave.
   - Verify `ctest` + **100% byte-identical Rosetta 2 parity** (`ecogame` + `scgame --gameplay-script debug`).
   - Update `CRATES_ROADMAP.md` statuses, commit, and push to `origin/main`.

---

## 4. Hard-Won Technical Invariants (DO NOT BREAK)

1. **Floating-point determinism (`sc-math` / `sc-wwise-dsp` / `sc-glassbox`):**
   - Never use `-ffast-math` or Rust `f32::mul_add` / FMA in simulation or audio DSP code.
   - Never enable ARM `FPCR.FZ` (it conflates DAZ+FTZ and checks tininess post-rounding). Emulate x86 `MXCSR` (`0x1F80` default, `0x9F80` FTZ in Wwise audio graph) in software matching `runtime/include/sc_fp.h`:
     - Pre-rounding FTZ threshold for `f32`: `0x1.ffffffp-127` (computed in `f64`).
     - Indefinite NaN: `0xFFC00000` (`f32`) / `0xFFF8000000000000` (`f64`), first-operand NaN propagation.
     - `minss`/`maxss`: return second operand `b` on NaN or `±0`.
     - `cvttss2si`/`cvttsd2si`: return `i32::MIN`/`i64::MIN` on NaN or out-of-range (Rust `as` saturates instead!).
     - `rcp`/`rsqrt`: use exact Rosetta 2 lookup tables (`runtime/include/sc_rcp_rsqrt_lut_data.h`).
2. **TSO / Memory Ordering:**
   - **NEVER re-introduce Tier 0c** (128-bit paired `ldapr`/`stlr` in `sc_mem.h`) — benchmarked +9% slower on ARM64 due to GPR↔NEON domain-crossing stalls.
   - Only relax TUs mechanically verified to have 0 sync/atomic/mutex/thread markers (`scripts/relax_pure_dsp_math.sh`).
   - Always keep `inline namespace SC_MEM_ABI_NS` isolating mode-dependent helpers in `sc_mem.h` and `sc_typed_rt.h`.
3. **`SC_COV` Map Invariant:**
   - Decode every `SC_COV_OUT` dump with the exact `.map` of the binary that produced it BEFORE any relink, and assert 0 game-reachable false negatives.
4. **OpenGL → `wgpu` Coordinate Convention (`sc-shader` + `sc-gl2wgpu`):**
   - Every vertex shader epilogue negates `gl_Position.y` and remaps `z = (z + w) * 0.5`; front-face winding is inverted (`GL_CCW` → `FrontFace::Cw`).
   - Offscreen `DefaultFB` stays in GL bottom-up row order so viewport, scissor, RTT, `dFdy`, and readbacks match OpenGL with zero hacks; only the final present blit to swapchain flips `v' = 1 - v`.
   - Ultralight HTML UI uploads via normal `glTexSubImage2D` (BGRA→RGBA swizzle in `sc-image`); zero special compositing needed.

---

## 5. Essential Commands Cheat Sheet

```bash
# 1. Per-agent isolated Rust check/test/clippy (parallel-safe)
./scripts/wave_gate.sh agent <crate-name>

# 2. Full 64-crate workspace check + clean-room test suite
./scripts/wave_gate.sh workspace
cargo test --workspace --exclude sc-analyze --exclude sc-recomp

# 3. Rebuild unified libsc_ffi.a + relaxed DSP/math + Rust hooks + arm64 game binaries
./scripts/relax_pure_dsp_math.sh
cmake --build out/build-arm64 --target sc_headless sc_simcity -j $(sysctl -n hw.ncpu)

# 4. Core arm64 regression tests
ctest --test-dir out/build-arm64 \
  -R "test_runtime_primitives|sc_headless_dbpf|sc_headless_ecogame|sc_simcity_smoke|sc_simcity_ultralight_smoke" \
  --output-on-failure

# 5. Rosetta 2 byte-identical differential gate (ecogame 200 ticks, 5 saves)
out/build-arm64/sc_headless --stage ecogame --deterministic --quiet \
  --data-dir /Applications/SimCity.app/Contents/Resources/SimCityData \
  --city /Applications/SimCity.app/Contents/Resources/SimCityData/Cities/city_1_1949944732_134646509_4226517216.egb \
  --ticks 200 --checkpoint-every 50 --out-dir /tmp/parity_arm64 && \
arch -x86_64 out/build-x86_64/sc_oracle_headless --stage ecogame --deterministic --quiet \
  --data-dir /Applications/SimCity.app/Contents/Resources/SimCityData \
  --city /Applications/SimCity.app/Contents/Resources/SimCityData/Cities/city_1_1949944732_134646509_4226517216.egb \
  --ticks 200 --checkpoint-every 50 --out-dir /tmp/parity_x86 && \
diff -u <(grep -v '^perf' /tmp/parity_arm64/sc_headless_summary.tsv) \
        <(grep -v '^perf' /tmp/parity_x86/sc_oracle_headless_summary.tsv)

# 6. Run interactive game (HiDPI + Direct-to-Display fullscreen + full resolution list auto-enabled)
out/build-arm64/sc_simcity

# 7. Refresh empirical GL census + local GLSL shader corpus (gitignored out/phase5/gl_shaders)
out/build-arm64/sc_simcity --user-data-dir /tmp/sc_m0_udd --hidden --silent-audio --no-ultralight \
  --city Cities/city_1_1949944732_134646509_4226517216.egb \
  --flythrough-seconds 5 --flythrough-settle 1 --flythrough-dir /tmp/sc_m0_ft --no-png \
  --gl-census metadata/gl_census.tsv --dump-shaders out/phase5/gl_shaders
```

---

## 6. Exact Next Steps Roadmap (Pick Up Here!)

### Next Parallel Waves & High-Impact Tracks (Wave 1 is 6/6 DONE & Live!)
- **Wave 2 (6 parallel Opus agents — READY TO START):** `sc-io`, `sc-jobs`, `sc-physics`, `sc-platform`, `sc-rw` (with Fluffy's `rw4` MIT), `sc-text`.
- **GlassBox Live Slices 2 & 3 (`crates/sc-glassbox` + `sc-gb-map`):**
  - Slice 2 (~6.8% self / 10.6% incl. CPU): `GB::BinFromResourceID` (`0x1003fd470`, `0x1003fd4e0`), `GB::BinRuleCount` (`0x1003fd550`), `GB::TestBinRule` (`0x1003fd690`).
  - Slice 3 (~1.9% self CPU): `GB::cEcoMap::RuleOnly` (`0x1003e64e0`), then `DiffuseOnly` (`0x1003e6bf0`).
- **Live `--backend wgpu` in `sc_simcity` (`crates/sc-gl2wgpu` M4):**
  - Implement remaining active functions from `metadata/gl_census.tsv` (94 total: textures/BC/3D/cube + cached `SamplerKey`, FBOs/MRT, `glDrawElements` + `glDrawElementsInstanced`, `glMapBufferRange`/`glUnmapBuffer`).
  - Wire SDL3 Metal/Vulkan/DX12 surface (`SDL_Metal_CreateView` / `CAMetalLayer`) + ImGui renderer + `ScGfxHost` seam in `sc_manual_sdl3.cpp` & `sc_shims_gl_real.cpp`.
  - Validate menu (Tier A) & city flythrough (Tier B) pixel parity using `crates/sc-imgdiff` against `--backend gl --deterministic`.
- **Wave 3 (`sc-resource` + OpenSCP MIT crates from Fluffy-SC2013):**
  - Connect `dbpf`, `sc-format`, `sc-argscript`, `rw4`, `sc-properties` (`DatabasePackedFile::DecompressData` `0x100167cc0`, `PFIndexModifiable::ReadFromMemory` `0x100168e80`).
  - Open upstream PR on `Fluffy-SC2013/fluffy-open-scp` adding zero-alloc `dbpf::refpack::decompress_into` and fixing `u32` offset sign-extension (> 2 GiB) + optional extra compression word.
- **Waves 4 → 12:** Follow [CRATES_ROADMAP.md](CRATES_ROADMAP.md) wave by wave (4–6 parallel agents per wave, batch Rosetta 2 gate at end of each wave) until `crates/open-sc` runs 100% standalone Rust with zero lifted C++!
