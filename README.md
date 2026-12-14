# open-sc

An open-source, cross-platform **Rust reimplementation of SimCity (2013)** — built incrementally in the spirit of **OpenRCT2**, using a deterministic static recompilation and x86_64 Rosetta 2 oracle as an exact behavioral reference.

> **Why static recompilation first?**
> Reimplementing a complex simulation engine like GlassBox from scratch by guesswork leads to subtle bugs and broken cities. Like **OpenRCT2**, `open-sc` first lifts the original game into a runnable, 100% deterministic reference build paired with an x86_64 oracle. That gives us a **byte-for-byte ground truth ("gold reference")** to replace subsystems **piece by piece with clean-room Rust** (targeting **macOS, Linux, and Windows**, with **`wgpu`** graphics, community modding, and modern multiplayer), proving 1:1 equivalence in **Shadow Mode** before retiring each legacy module.

> **Legal / Copyright Notice**
> This repository contains **zero** proprietary assets, binaries, scripts, or lifted game code from Electronic Arts, Maxis, or Aspyr. Every file here is original tooling, runtime, shims, verification harnesses, or metadata. Building the reference target locally requires your own legal copy of **SimCity: Complete Edition** for macOS (`/Applications/SimCity.app`). As the clean-room Rust engine matures, end users will only need the original game's data files (`.package` assets) on any platform.

---

## Current Project Status

### Architecture & Reference Milestone (Complete)

| Component | Status | Verified Result |
|---|---|---|
| **Static Recompiler (`sc-analyze`, `sc-recomp`)** | Complete | **100% x86_64 ISA coverage** (673/673 forms), 128,474 functions, deterministic D1 builds, `--typed --native-sig` structured C++20 (`self->field`, 405 exact magic divisions, 0 `_no_source.cpp`), static call-graph tree-shaking (`reachability` + `--prune-unreachable`) |
| **Native ARM64 Game (`sc_simcity`)** | Complete | SDL3 + OpenGL 4.1 Metal (**337/337** GL imports, 0 GL errors) + Wwise → SDL3 Audio + Dear ImGui overlay (**~77–86 fps** uncapped on M1 Max), `--deterministic` pixel-exact framebuffer mode |
| **Optional HTML UI (`SC_WITH_ULTRALIGHT`)** | Optional (`OFF` by default) | Bridges `SP::cEAWebKitWebView` + synchronous `window.Client` JS↔C++ to native ARM64 Ultralight 1.4, rendering the original menus and in-game HUD from your `.package` files |
| **Clean-Room Rust Migration** | Starting Now | Integrating community MIT crates (**OpenSCP SDK**: `dbpf`, `sc-properties`, `rw4`, `sc-argscript`) validated 1:1 against the original binary, then migrating `.egb`, **GlassBox** (`sc-ecomap`, simulation), **`wgpu` rendering**, and modern community multiplayer |

---

## Verification, Differential Testing & Coverage

Every deterministic test compares our build directly against the **original x86_64 binary running under Rosetta 2** (with **0 divergences**):

| Verification Suite | Scope | Verified Result |
|---|---|---|
| **Rust Compiler & Tooling (`cargo test`)** | `sc-analyze`, `sc-recomp`, `sc-migrate` | **184 / 184 passed** (0 failures) |
| **ARM64 Runtime & Integration (`ctest`)** | Loader, primitives (TSO1/TSO0/UBSan), EH/`setjmp`, shims, GL, audio, ImGui, `sc_diff_fn`, `sc_shadow`, `sc_headless`, `sc_simcity` | **33 / 33 passed** (24.8 s) |
| **x86_64 Rosetta 2 Oracle (`ctest`)** | Oracle loader, primitives, EH, shims, `sc_shadow`, `sc_oracle_headless` (`init`, `dbpf`, `ecogame`, `scgame`) | **21 / 21 passed** (17.9 s) |
| **Instruction-Level Differential (D2)** | 188 core ISA forms × 10,000 vectors × 3 ARM64 variants + `rcp`/`rsqrt` LUT ($8 \times 2^{32}$) | **5,640,000 executions, 0 divergences** (18/18 mutants caught) |
| **PoC Function Differential (D9)** | 20 real game functions (`--transitive` = 54 fns) × 10,000 inputs × 3 variants | **600,000 executions, 0 divergences** |
| **Multi-City GlassBox Oracle (`sc_multi_city_gate.sh`)** | 20 stratified cities across 11 regions + `--script-actions` + roundtrip, both MXCSR `0x1F80` & `0x9F80` (FTZ/DAZ) | **65 / 65 pairs**, **265 / 265 checkpoints byte-for-byte identical** (`9.45 ms/tick`) |
| **Full `SC::` App & Gameplay Oracle (`sc_scgame_gate.sh`, `sc_gameplay_gate.sh`)** | 6 cities (300 frames) + deterministic gameplay, construction (`build_det`), debug/cheat/save/region (`debug`), `deep` (day→night), and direct disaster scenarios (`cMeteor`, `cRobot`, `cZombieNight`, `cMonster`, `cRainCloud`) | **100% byte-for-byte identical** city saves vs Rosetta 2 |
| **`--typed` × `--native-sig` Mass Diff (`sc_native_mass_diff`)** | 159 real functions across 17 modules (dual-base arenas, `__DATA`/`__bss`, heap sequence, `xmm`, virtual spies) | **275,427 valid cases (1.10M executions), 0 divergences** (4/4 reachable mutants caught) |
| **Shadow Mode & FFI Guard (`sc_shadow`)** | Record/Replay + live Shadow comparison + C++ `GuestException` FFI guard for Rust crates | **742 checks (`arm64`/`x86_64`), 7/7 mutations caught** |

### Real Coverage & Static Tree-Shaking (`sc-analyze reachability` + `SC_COV`)

Static call-graph reachability analysis over all **128,474** binary functions (validated with **0 game-reachable false negatives across 69,344 executed functions**):

| Scope | Functions | Covered under `SC_COV` Union | Coverage |
|---|---:|---:|---:|
| **Raw Binary Total** (includes dead code, OpenSSL 1.0.2t, OriginSDK, WebKit) | 128,474 | 69,345 | **53.98%** |
| **Conservative Live Code** (18,128 provably unreachable functions pruned; keeps `SCNetwork`) | 110,346 | 69,344 | **62.84%** |
| **Offline Live Code** (excludes dead OpenSSL, OriginSDK, Blaze/Net, WebKit, Apple glue) | 101,072 | 66,263 | **65.56%** |
| **Pure Game Live Code (`SimCity/*` + `GlassBox`)** | 53,174 | 38,995 | **73.33%** |

#### Coverage by Game Module (over live reachable code)

| Module | Total | Live (Offline) | Covered | % Live Covered |
|---|---:|---:|---:|---:|
| `SimCity/SimCity` | 552 | 535 | 484 | **90.47%** |
| `SimCity/SCTerrain` | 4,491 | 4,241 | 3,791 | **89.39%** |
| `SimCity/SCZoning` | 4,312 | 4,175 | 3,378 | **80.91%** |
| `SimCity/SCLib` | 479 | 407 | 321 | **78.87%** |
| `SimCity/SCTransport` | 5,619 | 5,592 | 4,405 | **78.77%** |
| `SimCity/SCGraphics` | 14,470 | 14,080 | 10,743 | **76.30%** |
| `SimCity/SCAudio` | 527 | 526 | 401 | **76.24%** |
| `SimCity/SCTool` | 5,894 | 5,682 | 4,169 | **73.37%** |
| `SimCity/SCDisaster` | 1,656 | 1,648 | 1,152 | **69.90%** |
| `Spark` (engine) | 32,245 | 26,463 | 17,746 | **67.06%** |
| `SimCity/SCApp` | 3,332 | 3,237 | 2,127 | **65.71%** |
| `SimCity/SCUI` | 7,435 | 7,217 | 4,698 | **65.10%** |
| `SimCity/SCBullet` | 38 | 37 | 22 | **59.46%** |
| `GlassBox` (`GBLib` + `GBApp`) | 7,269 | 5,797 | 3,304 | **56.99%** |
| `Wwise` (audio engine) | 4,600 | 3,137 | 1,695 | **54.03%** |

*(Per-module Rust migration targets ~95–100% coverage on each target subsystem using `sc_diff_fn` function-level fuzzing + `sc_shadow` live Shadow Mode before switching over.)*

---

## Clean-Room Rust Roadmap

1. **Community Ecosystem Integration (OpenSCP SDK):** Differentially validate MIT-licensed Rust crates (`dbpf`, `sc-properties`, `rw4`, `sc-argscript`) 1:1 against the original binary's `.package` files, contributing upstream PRs for any edge cases found.
2. **Saves & GlassBox Simulation in Rust (Shadow Mode):** Implement `sc-egb` (byte-exact roundtrip across all 284 cities) and GlassBox kernels (`sc-ecomap`, rules, transport, zoning) running live in **Shadow Mode** (`sc_shadow`) against the reference build with 0 divergence.
3. **Cross-Platform Graphics (`wgpu`):** Replace the legacy OpenGL 3.2/4.1 renderer with a modern Rust **`wgpu`** backend (Metal on macOS, DX12/Vulkan on Windows, Vulkan on Linux), validated against `sc_simcity --deterministic`.
4. **Cross-Platform Runtime, Modding & Modern Multiplayer:** Ship a standalone Rust engine that runs on **macOS, Linux, and Windows** using only the user's legal SimCity data files — with first-class modding support and open community/LAN region multiplayer (no legacy EA/Origin/OpenSSL 1.0.2t dependency).

---

## Quick Start (Reference Build on macOS Apple Silicon)

### Prerequisites
- macOS on Apple Silicon (`arm64`) with Xcode Command Line Tools (`clang++`, `cmake`, `make`)
- [Rust toolchain](https://rustup.rs/) (`cargo`, `rustc`)
- [Homebrew](https://brew.sh/) + SDL3 (`brew install sdl3`)
- A legal copy of **SimCity: Complete Edition** at `/Applications/SimCity.app` (or pass `--app /path/to/SimCity.app`)

### One-Command Build
```bash
./scripts/build_from_app.sh
./out/build-arm64/sc_simcity
```

Useful runtime flags:
- `--city <path/to/city.egb>` — boot directly into a specific city
- `--vsync 0` — run uncapped (default uses vsync with `OptionFramerateCap = 0`)
- `--imgui` — show the Dear ImGui city/debug overlay (`F1` toggles)
- `--deterministic` — fixed frame-step & D9 deterministic arena/RNG mode

### Optional: Original HTML Menus & HUD via Ultralight 1.4 (`arm64`)
`SC_WITH_ULTRALIGHT` defaults to **`OFF`** because the Ultralight SDK is proprietary (free for personal/non-commercial/indie use under $100k/year). If you download `ultralight-sdk-1.4.0b-mac-arm64` yourself into e.g. `out/ultralight_poc/sdk`:
```bash
./scripts/build_from_app.sh --with-ultralight out/ultralight_poc/sdk
```

---

## Running the Verification Suite

```bash
# Rust compiler & migration tooling tests
cargo test --workspace
cargo test --manifest-path tools/sc-migrate/Cargo.toml

# Static call-graph tree-shaking report
./target/release/sc-analyze reachability --db out/phase1/symbols.sqlite --overrides overrides.toml --vptr-trace metadata/vptr_trace.tsv

# Native ARM64 runtime, shims, diff, shadow, headless, and window tests
ctest --test-dir out/build-arm64 --output-on-failure -j4

# x86_64 Rosetta 2 oracle build & tests
cmake -S runtime -B out/build-x86_64 -DCMAKE_BUILD_TYPE=Release -DCMAKE_OSX_ARCHITECTURES=x86_64
cmake --build out/build-x86_64 -j8
ctest --test-dir out/build-x86_64 -E sc_rcp_rsqrt_verify_runtime --output-on-failure -j4

# Full Rosetta 2 differential gates (20 cities, 6 SC:: cities, gameplay & disasters)
bash runtime/tools/sc_multi_city_gate.sh
bash runtime/tools/sc_scgame_gate.sh
bash runtime/tools/sc_gameplay_gate.sh
```

---

## Repository Layout

| Path | Purpose |
|---|---|
| `crates/sc-analyze/` | Mach-O parser, recursive descent audit, `symbols.sqlite` / `fixups.bin` indexer, static type/vtable/FNV extractor, static tree-shaking (`reachability`) |
| `crates/sc-recomp/` | Parallel deterministic `x86_64` → structured C++20 lifter (`--typed`, `--native-sig`, `--file-layout`, `--renames`, `--local-renames`, `--prune-unreachable`) |
| `runtime/` | Portable C++20 runtime (`sc_mem`, `sc_fp`, `sc_typed_rt`), Mach-O loader, libc/OpenGL/SDL3/Audio shims, `sc_diff_fn`, `sc_shadow`, `sc_cov`, `sc_headless`, `sc_simcity` |
| `src/manual/` | Hand-written platform overrides (SDL3 window/input, offline hooks, optional Ultralight UI bridge) |
| `overrides.toml` | Exact list of platform/manual overrides shared by `sc_recomp` and the Rosetta 2 oracle |
| `metadata/` | Deterministic layout, vcall trace, & naming metadata (`file_layout.toml`, `renames.toml`, `local_renames.toml`, `vptr_trace.tsv`) |
| `tools/sc-migrate/` | Batch API + `clangd` LSP refactoring and verification CLI |
| `scripts/build_from_app.sh` | One-command reproducible build from a user's legal `SimCity.app` |
| `ARCHITECTURE_AND_PLAN.md` | Full engineering design decisions (D1–D9) and phased execution gates |

*(Generated outputs `src/recomp/` and `out/` are gitignored and always regenerated locally from your own `SimCity.app`.)*

---

## License

GNU Lesser General Public License v3.0 (LGPL-3.0) — see [LICENSE](LICENSE). Third-party Dear ImGui in `third_party/imgui/` is MIT-licensed.
