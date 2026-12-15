# `open-sc` Clean-Room Rust Crate Roadmap (64 Crates · 12 Waves)

> **New session / handoff?** Start with **[AGENT_PLAYBOOK.md](AGENT_PLAYBOOK.md)** for full project context, parallel-wave rules, technical invariants, and copy-paste verification commands.

This workspace replaces 100% of the live SimCity engine piece by piece with idiomatic, `#![forbid(unsafe_code)]` clean-room Rust crates, linked into `sc_headless` and `sc_simcity` through a single unified staticlib (`crates/sc-ffi`) and validated bit-for-bit against the x86_64/Rosetta 2 oracle at the end of every wave.

- **Total workspace crates:** **64** (2 tooling + 6 active/in-progress + 56 Wave 1–12 crates)
- **Live inside `sc_simcity` / `sc_headless` today (3 crates):** `sc-refpack`, `sc-glassbox` (Slice 1), `sc-wwise-dsp` (4 hottest Wwise DSP/Vorbis kernels)
- **Completed Wave 1 foundation crates (ready for Wave 2):** `sc-kernel`, `sc-math`, `sc-guest`, `sc-testkit`, `sc-image` (+ `sc-wwise-dsp` live)
- **Tested standalone & ready for wiring:** `sc-shader` (150/150 real shaders), `sc-gl2wgpu` (wgpu 31 Metal GPU tested), `sc-imgdiff`, `sc-ffi`
- **Dropped (~1.7 MB, no crate needed):** OpenSSL, OriginSDK, online net/telemetry (`UTFNetwork`, `SPNet`, `SCNetwork`, `GBNet*`), `UTFDiagnostics`, `EAWebKitUtil`, `EAApp/OSX`, `LZMA`, `Apple/arclite`.
- **Reused from OpenSCP SDK (MIT, Fluffy-SC2013):** `dbpf`, `sc-properties`, `rw4`, `sc-argscript`, `sc-format`, `openscp-sdk` (test dev-dep).

---

## Status Legend
- `🟢 LIVE` — running live inside `sc_headless` / `sc_simcity`, verified 100% byte-identical vs Rosetta 2
- `✅ DONE` — fully implemented (`#![forbid(unsafe_code)]`), unit/oracle tests + `clippy -D warnings` green, ready for downstream waves
- `🟡 ACTIVE` — implemented core + unit/GPU tests green, wiring/expansion in progress
- `⬜ SKELETON` — Wave 0 workspace skeleton compiling cleanly (`cargo check --workspace`), ready for its Wave agent

---

## Existing & Tooling Crates (8)

| Crate | Status | Role | Notes |
|---|---|---|---|
| `crates/sc-analyze` | 🟢 TOOLING | Mach-O / DWARF / symbol analyzer | Existing |
| `crates/sc-recomp` | 🟢 TOOLING | Static lifter (oracle reference generator) | Existing |
| `crates/sc-refpack` | 🟢 LIVE | EA RefPack decompressor (`EA::Refpack::InflateBuf`) | 3.3× faster, 100% Rosetta 2 parity |
| `crates/sc-glassbox` | 🟢 LIVE (Slice 1) | Core GlassBox sim (`GB::cEcoGameScripts` 13 hot fns live; expands in Wave 5) | 200 ticks / 5 saves 100% Rosetta 2 parity |
| `crates/sc-ffi` | 🟢 LIVE | Single unified Rust `staticlib` (`libsc_ffi.a`) | Only crate with `unsafe extern "C"` |
| `crates/sc-shader` | 🟡 ACTIVE | GLSL 150 → GLSL 450 → `naga 31` → WGSL | 150/150 real SimCity shaders passing |
| `crates/sc-gl2wgpu` | 🟡 ACTIVE | OpenGL 3.2 Core → `wgpu 31` (Metal/Vulkan/DX12) | Headless Metal GPU render + readback passing |
| `crates/sc-imgdiff` | 🟡 ACTIVE | PPM PSNR / 11×11 SSIM / worst-tile parity gate | 4/4 tests + mutation tests passing |

---

## Parallel Execution Waves (56 New Crates + `sc-glassbox` Expansion)

| Wave | Crates (4–6 parallel agents per wave) | Est. LOC | OpenSCP (MIT) Reuse | Gate |
|:-:|---|---:|---|---|
| **0** | ✅ All 56 skeletons + `Cargo.toml` + `CRATES_ROADMAP.md` + `scripts/wave_gate.sh` | ~1k | — | `cargo check --workspace` (64/64) |
| **1** | ✅ `sc-kernel` (71 tests) · ✅ `sc-math` (54 tests) · ✅ `sc-guest` (70 tests) · ✅ `sc-testkit` (62 tests) · ✅ `sc-image` (43 tests) · 🟢 **`sc-wwise-dsp` LIVE** (51 tests + 2,096/2,096 bit-exact oracle cases) | 19.5k | `openscp-sdk` (dev) | **PASSED** — 351 new tests, 0 warnings, 8/8 ctests, 200-tick Rosetta 2 100% byte-identical, active CPU `-27.5%` |
| **2** | ✅ `sc-io` (42 tests) · ✅ `sc-jobs` (61 tests) · ✅ `sc-physics` (49 tests) · ✅ `sc-platform` (65 tests) · ✅ `sc-rw` (67 tests) · ✅ `sc-text` (52 tests) | 22.7k | `rw4` | **PASSED** — 336 new tests, `#![forbid(unsafe_code)]`, 0 clippy warnings |
| **3** | ✅ `sc-resource` (56 tests) · ✅ `sc-script` (57 tests) · ✅ `sc-rw-collision` (66 tests) · ✅ `sc-rw-anim` (63 tests) · ✅ `sc-wwise-bank` (67 tests) | 20.0k | `dbpf`, `sc-format`, `sc-argscript`, `rw4` | **PASSED** — 309 new tests, `#![forbid(unsafe_code)]`, 0 clippy warnings |
| **4** | `sc-props` (L) · `sc-locale` (S) · `sc-gfx-core` (XL) · `sc-wwise-engine` (XL) | 29.3k | `sc-properties` | Oracle + `sc-imgdiff` |
| **5** | `sc-input` (S) · `sc-glassbox` (XL, expand) · `sc-swarm-desc` (L) · `sc-gfx-model` (XL) · `sc-gfx-fx` (L) · `sc-wwise-music` (M) | 44.0k | `sc-properties`, `rw4` | First full save-level Rosetta 2 gate |
| **6** | `sc-gb-map` (M) · `sc-gb-rules` (M) · `sc-swarm` (L) · `sc-camera` (M) | 18.5k | `sc-argscript`, `sc-properties` | Save gate (multi-city) |
| **7** | `sc-gb-path` (M) · `sc-spark-fx` (L) · `sc-audio` (S) · `sc-webui` (M) · `sc-app-core` (M) · `sc-terrain` (M) | 23.3k | `sc-properties` | Save gate + `sc-imgdiff` + PCM diff |
| **8** | `sc-gb-app` (L) · `sc-city-core` (M) · `sc-terrain-gfx` (L) · `sc-city-gfx-path` (L) · `sc-city-gfx-vfx` (L) · `sc-city-ui` (M) | 35.8k | `sc-properties` | **100% of GlassBox is Rust** |
| **9** | `sc-zoning` (XL) · `sc-transport` (XL) · `sc-city-physics` (M) · `sc-city-gfx` (XL) | 37.0k | `sc-properties` | Multi-city + gameplay gate |
| **10** | `sc-transport-ext` (L) · `sc-disaster` (L) · `sc-tool-path` (L) · `sc-layers` (L) · `sc-city-audio` (S) | 26.5k | — | Full gameplay gate |
| **11** | `sc-tools` (L) · `sc-ui-bridge` (L) · `sc-movie` (M, optional) | 12.5k | — | 10-scenario gameplay gate |
| **12** | `sc-city-app` (M) · `open-sc` (S, standalone binary) | 4.7k | — | **Standalone Rust-only binary vs Rosetta 2 oracle** |

---

## Parallel Agent Workflow Rules

1. **1 crate = 1 agent:** An agent only edits files under `crates/<its-crate>/`. Only the integrator edits root `Cargo.toml`, `crates/sc-ffi`, and `scripts/`.
2. **Isolated fast verification per agent:**
   ```bash
   scripts/wave_gate.sh agent <crate-name>
   ```
   Uses an isolated `CARGO_TARGET_DIR=target/agents/<crate-name>` so 4–6 parallel agents never contend on Cargo's file lock.
3. **End-of-wave batch integration:**
   ```bash
   scripts/wave_gate.sh workspace
   ```
   Then wire the wave's `ffi` hooks into `crates/sc-ffi`, relink `sc_headless` & `sc_simcity` once, and run the Rosetta 2 byte-identical parity gate (`ecogame` + `debug` + `build_det`).
