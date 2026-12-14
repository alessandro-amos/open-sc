# open-sc

Deterministic static recompilation, native ARM64 runtime, and differential verification suite for **SimCity: Complete Edition** (macOS 64-bit Aspyr build).

> **Legal / Copyright Notice**
> This repository contains **zero** proprietary assets, binaries, scripts, or lifted game code from Electronic Arts, Maxis, or Aspyr. Every file in this repository is original tooling, runtime, shims, or metadata. To build and run `open-sc`, you must supply your own legal copy of **SimCity: Complete Edition** for macOS (`/Applications/SimCity.app`).

---

## Status

| Area | Status | Verified Result |
|---|---|---|
| **Static Recompiler (`sc-analyze`, `sc-recomp`)** | Complete | 100% x86_64 ISA coverage (673/673 forms), 128,474 functions, deterministic D1 builds, `--typed --native-sig` structured C++20 output (`self->field`, exact magic-division reversal, 0 `_no_source.cpp`) |
| **Headless Simulation (`sc_headless`)** | Complete | **265/265** checkpoints byte-for-byte identical vs x86_64 Rosetta 2 oracle across 20 stratified cities (both MXCSR `0x1F80` and `0x9F80` FTZ/DAZ), **9.45 ms/tick** on M1 Max |
| **Full `SC::` App & Gameplay Oracle (`--stage scgame`)** | Complete | **6/6** cities + **8/8** deterministic gameplay/disaster scenarios (159 data maps + 10 tool classes + disasters + Cheetah speed) byte-for-byte identical vs x86_64 Rosetta 2 oracle (**64,760 functions**: **58.69%** of conservative live code, **61.03%** of offline live code, **67.5%** of `SimCity/*` + `GlassBox`, **0 false negatives** on static tree-shaking `sc-analyze reachability`) |
| **Native ARM64 Window (`sc_simcity`)** | Complete | SDL3 + OpenGL 4.1 Metal (337/337 GL imports, 0 GL errors) + Wwise → SDL3 Audio + Dear ImGui overlay (**~77–86 fps** uncapped on M1 Max, deterministic pixel-exact framebuffer mode `--deterministic`) |
| **Optional HTML UI (`SC_WITH_ULTRALIGHT`)** | Optional (`OFF` by default) | Bridges `SP::cEAWebKitWebView` + synchronous `window.Client` JS↔C++ to native ARM64 Ultralight 1.4, rendering the original menus and in-game HUD from your `.package` files |
| **Differential & Shadow Harness** | Complete | `sc_diff_fn` (dual-base arenas, `__DATA`/`__bss` globals, heap sequence, `xmm`, virtual spies; `--typed` × `--native-sig` mass diff: **159 functions, 275,427 valid cases, 0 divergences**, 4/4 reachable mutants caught) + `sc_shadow` (Record & Shadow Mode + C++ `GuestException` FFI guard) |

---

## Prerequisites (macOS Apple Silicon)

- macOS on Apple Silicon (`arm64`) with Xcode Command Line Tools (`clang++`, `cmake`, `make`)
- [Rust toolchain](https://rustup.rs/) (`cargo`, `rustc`)
- [Homebrew](https://brew.sh/) + SDL3:
  ```bash
  brew install sdl3
  ```
- A legal copy of **SimCity: Complete Edition** installed at `/Applications/SimCity.app` (or pass `--app /path/to/SimCity.app`).

---

## Quick Start (Build Everything From Your `SimCity.app`)

One script runs the entire pipeline deterministically from your local `SimCity.app` — analyzing the binary, generating the readable C++20 tree into `src/recomp/` (gitignored), compiling `libsc_recomp_game.a`, and linking `sc_headless` and `sc_simcity`:

```bash
./scripts/build_from_app.sh
```

Then launch the native ARM64 game:

```bash
./out/build-arm64/sc_simcity
```

Useful runtime flags:
- `--city <path/to/city.egb>` — boot directly into a specific city
- `--vsync 0` — run uncapped (default uses vsync with `OptionFramerateCap = 0`)
- `--imgui` — show the Dear ImGui city/debug overlay (`F1` toggles)
- `--deterministic` — fixed frame-step & D9 deterministic arena/RNG mode

### Optional: Original HTML Menus & HUD via Ultralight 1.4 (`arm64`)

Because the Ultralight SDK is proprietary (free for personal/non-commercial/indie use under $100k/year revenue; see Ultralight's own license), `SC_WITH_ULTRALIGHT` defaults to **`OFF`** in CMake.

If you download the official `ultralight-sdk-1.4.0b-mac-arm64` SDK yourself and extract it to e.g. `out/ultralight_poc/sdk`, enable it during build:

```bash
./scripts/build_from_app.sh --with-ultralight out/ultralight_poc/sdk
```

---

## Running the Verification Suite

```bash
# Rust compiler & migration tooling tests
cargo test --workspace
cargo test --manifest-path tools/sc-migrate/Cargo.toml

# Native ARM64 runtime, shims, diff, shadow, headless, and window tests
ctest --test-dir out/build-arm64 --output-on-failure -j4

# x86_64 Rosetta 2 oracle build & tests
cmake -S runtime -B out/build-x86_64 -DCMAKE_BUILD_TYPE=Release -DCMAKE_OSX_ARCHITECTURES=x86_64
cmake --build out/build-x86_64 -j8
ctest --test-dir out/build-x86_64 -E sc_rcp_rsqrt_verify_runtime --output-on-failure -j4

# Multi-city (20 stratified cities) and full SC:: layer Rosetta 2 oracle gates
bash runtime/tools/sc_multi_city_gate.sh
bash runtime/tools/sc_scgame_gate.sh
```

---

## Repository Layout

| Path | Purpose |
|---|---|
| `crates/sc-analyze/` | Mach-O parser, recursive descent audit, `symbols.sqlite` / `fixups.bin` indexer, static type & vtable/FNV extractor |
| `crates/sc-recomp/` | Parallel deterministic `x86_64` → structured C++20 lifter (`--typed`, `--native-sig`, `--file-layout`, `--renames`, `--local-renames`, `self->field`, magic-division reversal) |
| `runtime/` | Portable C++20 runtime (`sc_mem`, `sc_fp`, `sc_typed_rt`), Mach-O loader, libc/OpenGL/SDL3/Audio shims, `sc_diff_fn`, `sc_shadow`, `sc_cov`, `sc_headless`, `sc_simcity` |
| `src/manual/` | Hand-written platform overrides (SDL3 window/input, offline hooks, optional Ultralight UI bridge) |
| `overrides.toml` | Exact list of platform/manual overrides shared by `sc_recomp` and the Rosetta 2 oracle |
| `metadata/` | Deterministic layout, vcall trace, & naming metadata (`file_layout.toml`, `renames.toml`, `local_renames.toml`, `vptr_trace.tsv`) |
| `tools/sc-migrate/` | Batch API + `clangd` LSP refactoring and verification CLI |
| `scripts/build_from_app.sh` | One-command reproducible build from a user's legal `SimCity.app` |
| `ARCHITECTURE_AND_PLAN.md` | Full engineering design decisions (D1–D9) and phased execution gates |

*(Generated outputs `src/recomp/` and `out/` are gitignored and always regenerated locally from your own `SimCity.app`.)*

---

## Roadmap: Clean-Room Rust Migration

With the C++ verification fortress and 48%+ Rosetta 2 oracle coverage in place, upcoming work migrates self-contained subsystems into clean-room Rust crates validated via **Shadow Mode** (`sc_shadow`) and multi-city oracle gates:

1. `sc-dbpf` — clean-room DBPF v3 / RefPack / zlib package reader (validated against all 2,487+ records)
2. `sc-egb` — `.egb` save reader/writer with byte-exact roundtrip across all 284 cities + semantic save diffs
3. `sc-ecomap` — GlassBox map diffusion kernels running in Shadow Mode against the original on every tick
4. `sc-render` — modern `wgpu` backend (native Metal on macOS, DX12 on Windows, Vulkan on Linux) validated against `sc_simcity --deterministic`

---

## License

GNU Lesser General Public License v3.0 (LGPL-3.0) — see [LICENSE](LICENSE). Third-party Dear ImGui in `third_party/imgui/` is MIT-licensed.
