#!/usr/bin/env python3
"""Anthropic Message Batches API orchestrator for open-sc clean-room Rust waves.

Zero external Python dependencies (stdlib only). Reads the API key from
ANTHROPIC_API_KEY or gitignored out/anthropic_batch/.api_key (never logged).

Subcommands:
  submit-wave <wave_num> [--model MODEL] [--crates c1,c2] [--max-tokens N]
  wait-apply  <batch_id> [--poll-sec S]
  fix-wave    <wave_num> [--model MODEL] [--crates c1,c2]
  gate-wave   <wave_num> [--crates c1,c2]
  ledger
"""
from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

REPO = Path(__file__).resolve().parent.parent
BATCH_DIR = REPO / "out" / "anthropic_batch"
LEDGER_PATH = BATCH_DIR / "ledger.jsonl"
API_BASE = "https://api.anthropic.com/v1"
API_VERSION = "2023-06-01"

# Conservative Batch API (50% off) pricing estimates per 1M tokens (USD) for budget tracking.
PRICE_PER_M = {
    "opus": (7.50, 37.50),
    "sonnet": (1.50, 7.50),
    "haiku": (0.40, 2.00),
}

# Exact wave -> crates mapping matching CRATES_ROADMAP.md
WAVES: dict[int, list[str]] = {
    2: ["sc-io", "sc-jobs", "sc-physics", "sc-platform", "sc-rw", "sc-text"],
    3: ["sc-resource", "sc-script", "sc-rw-collision", "sc-rw-anim", "sc-wwise-bank"],
    4: ["sc-props", "sc-locale", "sc-gfx-core", "sc-wwise-engine"],
    5: ["sc-input", "sc-glassbox", "sc-swarm-desc", "sc-gfx-model", "sc-gfx-fx", "sc-wwise-music"],
    6: ["sc-gb-map", "sc-gb-rules", "sc-swarm", "sc-camera"],
    7: ["sc-gb-path", "sc-spark-fx", "sc-audio", "sc-webui", "sc-app-core", "sc-terrain"],
    8: ["sc-gb-app", "sc-city-core", "sc-terrain-gfx", "sc-city-gfx-path", "sc-city-gfx-vfx", "sc-city-ui"],
    9: ["sc-zoning", "sc-transport", "sc-city-physics", "sc-city-gfx"],
    10: ["sc-transport-ext", "sc-disaster", "sc-tool-path", "sc-layers", "sc-city-audio"],
    11: ["sc-tools", "sc-ui-bridge", "sc-movie"],
    12: ["sc-city-app", "open-sc"],
}

# Source directories in src/recomp/ to mine for struct layouts & method inventories per crate.
CRATE_RECOMP_DIRS: dict[str, list[str]] = {
    "sc-io": ["Core/UTFKernel/EAIO", "Core/RWMovie"],
    "sc-jobs": ["Spark/SPLib"],
    "sc-physics": ["Core/BulletPhysics"],
    "sc-platform": ["Core/UTFApp/EAApp", "Spark/SPLib/source/OSX"],
    "sc-rw": ["Spark/RW", "Core/RenderWare"],
    "sc-text": ["Core/UTFApp/EAText"],
    "sc-resource": ["Core/UTFApp/ResourceMan", "Spark/SPLib"],
    "sc-script": ["Core/UTFApp/ArgScript"],
    "sc-rw-collision": ["Spark/RW"],
    "sc-rw-anim": ["Spark/RW"],
    "sc-wwise-bank": ["Wwise/SDK/source/SoundEngine/AkAudiolib/Common"],
    "sc-props": ["Spark/SPLib", "Spark/SPApp"],
    "sc-locale": ["Core/UTFApp/EALocale", "Spark/SPLib"],
    "sc-gfx-core": ["Spark/SPGraphics"],
    "sc-wwise-engine": ["Wwise/SDK/source/SoundEngine/AkAudiolib"],
    "sc-input": ["Core/UTFApp/InputMan", "Spark/SPApp"],
    "sc-glassbox": ["GlassBox/GBLib"],
    "sc-swarm-desc": ["Core/Swarm"],
    "sc-gfx-model": ["Spark/SPGraphics"],
    "sc-gfx-fx": ["Spark/SPGraphics"],
    "sc-wwise-music": ["Wwise/SDK/source/SoundEngine/AkMusicEngine"],
    "sc-gb-map": ["GlassBox/GBLib"],
    "sc-gb-rules": ["GlassBox/GBLib"],
    "sc-swarm": ["Core/Swarm"],
    "sc-camera": ["SimCity/SCUI", "Spark/SPApp"],
    "sc-gb-path": ["GlassBox/GBLib", "GlassBox/GBApp"],
    "sc-spark-fx": ["Spark/SPApp"],
    "sc-audio": ["Audio_Wwise/SPWwise"],
    "sc-webui": ["UI_WebKit/SPWebkit"],
    "sc-app-core": ["Spark/SPApp", "Spark/SPLib"],
    "sc-terrain": ["SimCity/SCTerrain"],
    "sc-gb-app": ["GlassBox/GBApp"],
    "sc-city-core": ["SimCity/SCLib", "SimCity/SCApp", "SimCity/SCZoning"],
    "sc-terrain-gfx": ["SimCity/SCTerrain"],
    "sc-city-gfx-path": ["SimCity/SCGraphics"],
    "sc-city-gfx-vfx": ["SimCity/SCGraphics"],
    "sc-city-ui": ["SimCity/SCUI"],
    "sc-zoning": ["SimCity/SCZoning"],
    "sc-transport": ["SimCity/SCTransport"],
    "sc-city-physics": ["SimCity/SCApp", "SimCity/SCBullet"],
    "sc-city-gfx": ["SimCity/SCGraphics"],
    "sc-transport-ext": ["SimCity/SCTransport"],
    "sc-disaster": ["SimCity/SCDisaster"],
    "sc-tool-path": ["SimCity/SCTool"],
    "sc-layers": ["SimCity/SCUI"],
    "sc-city-audio": ["SimCity/SCAudio"],
    "sc-tools": ["SimCity/SCTool"],
    "sc-ui-bridge": ["UI_WebKit/SCRUI", "SimCity/SCUI"],
    "sc-movie": ["Spark/SPMovie", "Core/RWMovie"],
    "sc-city-app": ["SimCity/SCApp"],
    "open-sc": ["SimCity/SimCity"],
}

# Focused clean-room design briefs per crate so each crate delivers rich, real domain functionality.
CRATE_BRIEFS: dict[str, str] = {
    "sc-io": (
        "Clean-room EAIO + RW virtual filesystem & binary stream layer: "
        "1) `stream.rs`: `ReadStream`/`WriteStream`/`SeekOrigin`, `MemoryStream`, `SliceReader`, `BufStream`, endian-safe primitive read/write using `sc_kernel::endian`, bit/length-prefixed strings (UTF-8 & UTF-16LE). "
        "2) `path.rs`: cross-platform SimCity path normalization, `VirtualPath` (case-insensitive lookups, forward-slash canonicalization, extension/stem/join, drive/mount prefixes). "
        "3) `vfs.rs`: `FileSystem` trait, `MemoryFs` (in-memory tree for deterministic tests), `HostFs` (sandboxed root directory), `MountFs` (layered priority mounts with search order & glob matching). "
        "4) `archive.rs`: framed stream views (`SubStream` offset+length window over parent stream, CRC/FNV verification helpers)."
    ),
    "sc-jobs": (
        "Clean-room Spark deterministic job scheduler & parallel execution engine: "
        "1) `job.rs`: `JobId`, `JobPriority` (Critical/High/Normal/Low), `JobState`, `JobDescriptor`, `Fence` / `Counter` dependency graph with parent/child completion tracking. "
        "2) `queue.rs`: priority work queue + deterministic single-threaded FIFO/priority scheduler (`DeterministicScheduler`, exact reproducible execution order for Rosetta 2 parity!). "
        "3) `pool.rs`: safe multi-threaded `ThreadPool` (std::thread + Condvar, zero unsafe, scoped parallel_for chunks, graceful shutdown) + `Executor` trait unified across deterministic & parallel modes. "
        "4) `graph.rs`: DAG `TaskGraph` builder with cycle detection (`Error::CycleDetected`), topological wave execution, and timing stats."
    ),
    "sc-physics": (
        "Clean-room deterministic rigid-body collision & physics simulation (Bullet LinearMath + Collision + Dynamics subset, zero unsafe, zero external crates): "
        "1) `math.rs`: deterministic `Vec3`, `Quat`, `Mat3`, `Transform`, `Aabb`, `Ray` (strict IEEE-754 order, no FMA, `aabb_overlap`, `ray_aabb`, `closest_point_on_segment`). "
        "2) `shape.rs`: `CollisionShape` enum (`Sphere`, `Box`, `Capsule`, `Cylinder`, `Plane`, `ConvexHull`, `Compound`, `TriangleMesh`) with exact inertia tensor computation, support function (for GJK), and world AABB computation. "
        "3) `narrow.rs`: SAT / analytical & GJK+EPA narrow-phase contact manifold generation (`ContactPoint`, `ContactManifold`, sphere-sphere, sphere-box, box-box, sphere-plane, box-plane, raycast against all shapes). "
        "4) `broad.rs`: dynamic AABB sweep-and-prune / BVH broadphase (`Broadphase`, collision filter groups/masks, raycast broadphase query). "
        "5) `world.rs`: `RigidBody` (Static/Kinematic/Dynamic, mass, inv_mass, inv_inertia, linear/angular velocity, damping, restitution, friction, sleeping), `DynamicsWorld` with fixed-timestep semi-implicit Euler integration, sequential impulse contact solver with friction & Baumgarte stabilization, raycast/overlap queries, and deterministic snapshot hash."
    ),
    "sc-platform": (
        "Clean-room cross-platform OS/window/display/audio/clipboard/paths abstraction (pure Rust traits + headless/mock backends, zero external crates): "
        "1) `display.rs`: `DisplayMode` (width, height, refresh_hz, scale_factor, high_dpi), `MonitorInfo`, mode matching (`find_closest_mode`, `filter_modes_for_desktop`, retina point↔pixel conversion matching SimCity's Canvas rules). "
        "2) `window.rs`: `WindowConfig`, `WindowState` (Windowed/BorderlessFullscreen/ExclusiveFullscreen, HighDPI toggle, vsync, cursor, focus/minimized), `WindowEvent`, `WindowBackend` trait + `HeadlessWindow` implementation. "
        "3) `audio.rs`: `AudioFormat` (48kHz stereo f32, 1024-frame Wwise mix quantum), `AudioCallback`, `AudioDevice` trait + `NullAudioDevice` & `RingBufferAudioDevice` (deterministic PCM capture for testing!). "
        "4) `paths.rs`: `AppPaths` (`data_dir`, `user_data_dir`, `saves_dir`, `temp_dir`, `locale`), `SystemInfo` (CPU count, RAM MB, GPU IDs, DPI). "
        "5) `clock.rs`: `Clock` trait, `MonotonicClock`, `DeterministicClock` (exact 1/60s step per swap for deterministic replay)."
    ),
    "sc-rw": (
        "Clean-room RenderWare4 core runtime structures, arenas, and matrix skinning (built on `sc-math`, zero unsafe): "
        "1) `arena.rs`: RW4 binary header (`RW4` magic, version, section count, dictionary), `SectionType` IDs (VertexFormat, VertexBuffer, IndexBuffer, Mesh, SkinMatrixBuffer, AnimationSkin, Skeleton, Material, Texture, CompiledState, BBox), `ArenaDict`, `ArenaReader` parsing real RW4 section tables & fixups. "
        "2) `geometry.rs`: `VertexElement` / `VertexFormat`, `VertexBuffer`, `IndexBuffer` (u16/u32), `PrimitiveType`, `SubMesh`, `BoundingBox` (`Aabb3`), `MeshData` validation & AABB computation. "
        "3) `skeleton.rs`: `Bone`, `Skeleton` (joint hierarchy, parent indices, inverse bind-pose `Mat4`, bone name FNV hashes, topological evaluation of world bone matrices). "
        "4) `skin.rs`: `SkinMatrixPalette` & clean-room `skin_update_matrix_array` (matching `SkinUpdateMatrixArrayDX9`: 3×4 transposed bone palette `world * inv_bind`, plus CPU vertex skinning up to 4 bone weights per vertex with exact `sc_math` arithmetic)."
    ),
    "sc-text": (
        "Clean-room EAText font metrics, glyph atlas, and text layout engine (built on `sc-kernel` & `sc-image`, zero unsafe, zero external crates): "
        "1) `font.rs`: TrueType/OpenType SFNT table parser (`head`, `hhea`, `maxp`, `hmtx`, `cmap` format 4/12, `name`, `kern` format 0, `loca`/`glyf` outlines) producing `FontFace` with real metrics, kerning, and advance widths — plus a built-in clean 8×8 bitmap fallback font for zero-asset tests. "
        "2) `atlas.rs`: skyline/shelf 2D rectangle packer (`GlyphAtlas`) managing RGBA8/A8 pages compatible with `sc_image::Image`, glyph caching by `(FontId, GlyphId, SizePx)`, dirty-rect tracking. "
        "3) `raster.rs`: clean-room scanline polygon/quadratic-bezier glyph rasterizer with 4× supersampled anti-aliasing + bitmap fallback rasterizer. "
        "4) `layout.rs`: `TextStyle` (size, line_height, letter_spacing, alignment, word_wrap, ellipsis), Unicode UTF-8/UTF-16 segmentation, bidi/newline handling, `TextLayouter` producing positioned `GlyphRun`s & hit-testing (`caret_at_point`, `point_for_index`)."
    ),
    "sc-resource": (
        "Clean-room DBPF v2/v3 `.package` archive reader/writer + SimCity ResourceManager (built on `sc-kernel`, `sc-io`, `sc-refpack`): "
        "1) `dbpf.rs`: full DBPF 2.0/3.0 header (96 bytes), index flags (constant type/group/instance_hi), entry table parsing, RefPack decompression via `sc_refpack::inflate` + uncompressed & zlib/raw flag handling, plus `DbpfWriter` round-trip builder. "
        "2) `format.rs`: binary magic/header format sniffer (`ResourceFormat`: DBPF, RW4, Prop, DDS, PNG, WwiseBnk, ArgScript, EcoGame, LocaleJson, Unknown). "
        "3) `manager.rs`: `ResourceManager` mounting multiple packages/directories with priority override resolution by `sc_kernel::ResourceKey`, typed cache, patch overlay order, and key enumeration by type/group."
    ),
    "sc-script": (
        "Clean-room EA ArgScript lexer, parser, preprocessor, and ER2 rule-link evaluator (built on `sc-kernel`, `sc-io`): "
        "1) `lexer.rs`: full ArgScript tokenizer (quotes, escapes, `#`/`//` comments, line continuations, `$var` interpolation, typed literals: int/hex/float/bool/vec2/vec3/vec4/color/key). "
        "2) `ast.rs`: `Command`, `Block`, `Argument`, `Flag` (`-flag val`), `Document`. "
        "3) `parser.rs`: recursive block parser with `define`/`end`, `seti`/`setf`/`setb`/`sets`, `if`/`else`/`endif`, `ifNot` (matching OpenSCP PR #37!), `include` resolver callback, `CommandRegistry` dispatch. "
        "4) `er2.rs`: GlassBox ER2 rule-link expression/clause parser for `sc-gb-rules`."
    ),
    "sc-rw-collision": (
        "Clean-room RenderWare4 collision volumes, KD-tree/BVH triangle meshes, and ray/sphere/swept queries (built on `sc-math`, `sc-rw`): "
        "1) `volume.rs`: `Volume` enum (`Sphere`, `Capsule`, `Box`, `Cylinder`, `Triangle`, `Aggregate`), local/world transforms, bounding boxes, surface normals. "
        "2) `kdtree.rs`: RW4 KD-tree / BVH spatial acceleration structure (`KdTree`, `KdNode`, `TriangleMeshVolume`) builder & traversal. "
        "3) `query.rs`: `LineQuery` (raycast, closest & all hits, Möller–Trumbore ray-triangle, ray-box, ray-sphere, ray-capsule), `BBoxQuery` (overlap), `SphereSweepQuery`, collision group bitmask filtering. "
        "4) `cluster.rs`: `ClusteredMesh` quantized vertex decompression & cluster queries matching RW4 collision arenas."
    ),
    "sc-rw-anim": (
        "Clean-room RenderWare4 keyframe animation clips, curve evaluation, blending, and pose graph (built on `sc-math`, `sc-rw`): "
        "1) `clip.rs`: `Keyframe` (translation/rotation/scale), quantized & float `ChannelTrack`, `AnimationClip` (duration, loop mode, event markers, bone channel map). "
        "2) `eval.rs`: `Pose` (per-bone TRS), `sample_clip` with exact linear/slerp interpolation & binary-search keyframe lookup, `Pose::to_world_matrices` + `SkinMatrixPalette` generation. "
        "3) `blend.rs`: `blend_poses`, `additive_blend`, `masked_blend` (per-bone weights), `StateMachine` / `BlendTree` (Clip, Lerp, Additive, Layered, CrossFade) with deterministic time advancement."
    ),
    "sc-wwise-bank": (
        "Clean-room Wwise 2012.1 SoundBank (`.bnk`) & `.wem` RIFF/Vorbis container parser + stream manager (built on `sc-kernel`, `sc-io`): "
        "1) `bnk.rs`: RIFF-like section reader (`BKHD` bank header/version/id, `DIDX` media index, `DATA` media blob, `HIRC` object hierarchy, `STID` string table, `ENVS`). "
        "2) `hirc.rs`: typed `HircObject` parser for Wwise v72/v88 objects: `Settings`, `SoundSfxVoice`, `EventAction`, `Event`, `RanSeqCntr`, `SwitchCntr`, `ActorMixer`, `Bus`, `LayerCntr`, `MusicSegment`, `MusicTrack`, `MusicSwitchCntr`, `MusicRanSeqCntr`, `Attenuation`, `FxCustom`, `State`, `RtpcCurve`. "
        "3) `wem.rs`: Wwise `.wem` RIFF WAVE header parser (PCM16, ADPCM, Wwise Vorbis `0xFFFF` format chunk with setup/seek table offsets). "
        "4) `stream.rs`: `BankRegistry` & `StreamManager` resolving Event IDs → Actions → Sound objects → embedded/streamed media slices."
    ),
    "sc-props": (
        "Clean-room Spark Property System (`.prop` binary property lists, `cDirectPropertyList`, variants, JSON, AppConfigManager) built on `sc-kernel` & `sc-resource`: "
        "1) `variant.rs`: `PropValue` (Bool, Int32, UInt32, Int64, UInt64, Float, Vec2, Vec3, Vec4, ColorRgb, ColorRgba, String8, String16, Key, TextRef, Transform, BBox, Array of each). "
        "2) `prop.rs`: binary `.prop` parser/writer (big-endian & little-endian EA Prop format, parent inheritance chain resolution, `PropertyList` & `DirectPropertyList` fast lookup). "
        "3) `json.rs`: clean-room JSON parser/serializer tolerating SimCity's raw TAB characters inside strings (matching OpenSCP PR #36!). "
        "4) `config.rs`: `AppConfigManager` (video/audio/gameplay settings, display mode list, presets, dirty tracking, save/load)."
    ),
    "sc-locale": (
        "Clean-room EALocale + SimCity string tables, formatting, and localization manager (built on `sc-kernel`, `sc-resource`): "
        "1) `table.rs`: binary `.locale` / JSON string table loader (`LocaleTable`, `TextKey { table_id, instance_id }`, fallback chain). "
        "2) `format.rs`: SimCity token/placeholder formatter (`$token$`, `{0}`, pluralization/number/currency/date formatting for Simoleons `§`). "
        "3) `manager.rs`: `LocaleManager` with active language (`en-us`, `pt-br`, etc.), multi-table overlay resolution, and missing-key diagnostics."
    ),
    "sc-gfx-core": (
        "Clean-room Spark Graphics Core (device abstraction, render targets, materials, shader params, state cache, draw queues) built on `sc-math`, `sc-image`, `sc-shader`, `sc-resource`, `sc-gl2wgpu`: "
        "1) `types.rs`: `PixelFormat`, `BufferUsage`, `BlendState`, `DepthStencilState`, `RasterState`, `SamplerDesc`, `Viewport`, `ScissorRect`, handle newtypes (`BufferId`, `TextureId`, `ShaderId`, `MaterialId`, `RenderTargetId`). "
        "2) `backend.rs`: `RenderBackend` trait + `NullRenderBackend` (command recorder for deterministic headless tests) + `StateCache` (eliminating redundant state calls like the 892k `glTexParameteri` calls from `gl_census.tsv`!). "
        "3) `material.rs`: `Material`, `MaterialParam` (Float/Vec4/Mat4/Texture), `MaterialManager`, `ShaderLibrary` compiling GLSL via `sc_shader`. "
        "4) `command.rs`: `DrawCall`, `RenderPass`, `RenderQueue` (opaque front-to-back, alpha back-to-front, UI overlay sorting)."
    ),
    "sc-wwise-engine": (
        "Clean-room Wwise 2012.1 Audio Engine (`AkAudiolib` voice graph, mixer, RTPC/State/Switch evaluation, 3D attenuation, effects bus chain) built on `sc-wwise-bank`, `sc-wwise-dsp`, `sc-math`: "
        "1) `param.rs`: `GameObjectId`, `RtpcStore`, `SwitchStore`, `StateStore`, `CurveEvaluator` (linear, log, exp, s-curve) + 3D spatial `Attenuation` (distance rolloff, stereo/5.1 panner, Doppler). "
        "2) `voice.rs`: `Voice` playback (PCM16 / float / looped / envelope ADSR / pitch resampler with linear & cubic interpolation), `ContainerSelector` (Random, Sequence, Switch, Blend). "
        "3) `bus.rs`: `AudioBus` hierarchy, send/aux routing, live `sc_wwise_dsp::compressor` & `sc_wwise_dsp::limiter` insert chain, master bus mixing in exact 1024-frame Wwise mix quanta. "
        "4) `engine.rs`: `SoundEngine` (`post_event`, `set_rtpc`, `set_switch`, `set_state`, `set_position`, `set_listener`, `render_audio(&mut [f32])` producing deterministic interleaved stereo PCM)."
    ),
    "sc-input": (
        "Clean-room EA InputMan + Spark input router & action mapping (built on `sc-kernel`, `sc-props`): "
        "1) `event.rs`: `KeyCode` (Win32 VK compatible with SimCity `kKeyCodeConversion`), `Modifiers`, `MouseButton`, `InputEvent` (KeyDown/Up, Char, MouseMove/Down/Up/Wheel). "
        "2) `state.rs`: `InputState` (pressed keys/buttons, edge triggers `just_pressed`/`just_released`, cursor pos, wheel accumulator, drag tracker). "
        "3) `mapper.rs`: `ActionMap`, `InputContext` stack (UI/Gameplay/Camera/Tool priority consumption), configurable keybindings & chord matching."
    ),
    "sc-glassbox": (
        "EXPAND existing `crates/sc-glassbox` WITHOUT breaking ANY existing public API (`scripts`, `GuestMem`, `UnitRule`, `MapRule`, `GlobalRule`, `ZoneRule`, `EcoGameScripts`, etc. — `sc-ffi` depends on them!). "
        "Keep ALL existing files/exports intact and ADD clean-room core GlassBox simulation modules: "
        "1) `slot_array.rs`: generational `SlotArray<T>` / `SlotId` (matching `GB::SlotArray` with deterministic free-list reuse & iteration). "
        "2) `bin.rs`: `ResourceId`, `Bin`, `BinSet` (capacity, amount, overflow/underflow clamping, `add`/`remove`/`transfer`/`test_rule` matching `GB::BinFromResourceID`, `GB::BinRuleCount`, `GB::TestBinRule`). "
        "3) `unit.rs`: `Unit`, `UnitId`, `UnitFlags`, `Agent`, `AgentId`, `UnitStore` (positions, bins, active rules, ticks, sinks/sources). "
        "4) `delta.rs`: `ServerDelta` / `EcoHistory` (tick snapshots, delta serialization for deterministic saves & rollback). "
        "5) `eco.rs`: `EcoGame` (deterministic tick loop, unit/agent update order, rule scheduling, deterministic state checksum)."
    ),
    "sc-swarm-desc": (
        "Clean-room Core/Swarm particle & effect descriptions + parser (built on `sc-resource`, `sc-props`, `sc-math`): "
        "1) `curve.rs`: `Curve<T>` (keyframed float/Vec3/Color4 curves with range jitter & interpolation). "
        "2) `particle.rs`: `ParticleEffectDesc` (emitter shape, rate, life, size/alpha/color curves, velocity/gravity/drag, texture atlas frames, blend mode). "
        "3) `effect.rs`: `EffectDesc`, `ModelEffectDesc`, `SoundEffectDesc`, `DecalEffectDesc`, `LightEffectDesc`, `MetaParticleDesc`, `SwarmBank` (binary & prop-based descriptor registry)."
    ),
    "sc-gfx-model": (
        "Clean-room Spark Model/Mesh/LOD/Skinning/Instancing & HierGrid culling (built on `sc-gfx-core`, `sc-rw`, `sc-rw-anim`): "
        "1) `model.rs`: `Model`, `LodLevel`, `ModelInstance`, `MorphModel` (blendshape weights), `SplitModel`, `MultiBlender`. "
        "2) `grid.rs`: `HierGrid` hierarchical 2D/3D spatial grid for frustum culling (`Frustum` 6-plane AABB test matching `cFrustumCull::FrustumTestAABBOutside`). "
        "3) `batch.rs`: `InstancedBatcher` & `SkinningPipeline` (evaluating `sc_rw_anim::Pose` → `sc_rw::SkinMatrixPalette` → draw calls in `sc_gfx_core::RenderQueue`)."
    ),
    "sc-gfx-fx": (
        "Clean-room Spark Lighting, Spherical Harmonics (SH), Shadows, FilterChain, EffectsRenderer, TextRenderer (built on `sc-gfx-core`, `sc-text`): "
        "1) `sh.rs`: L2 Spherical Harmonics (`Sh9`, `ShRgb`) projection, rotation, directional/ambient light evaluation, irradiance sampling. "
        "2) `lighting.rs`: `DirectionalLight`, `PointLight`, `SpotLight`, `ShadowCascade` (CSM split frustums & light-space matrices), `LightingEnvironment`. "
        "3) `post.rs`: `FilterChain` (bloom, tone mapping, FXAA, SSAO, tilt-shift DOF pass graph), `EffectsRenderer` & `TextRenderer` (converting `sc_text::GlyphRun` to batched quads)."
    ),
    "sc-wwise-music": (
        "Clean-room Wwise Interactive Music Engine (`AkMusicEngine`) built on `sc-wwise-engine`: "
        "1) `grid.rs`: `MusicGrid` (tempo BPM, time signature, bar/beat/grid quantization, next sync-point calculation: Immediate, NextGrid, NextBar, NextBeat, EntryCue, ExitCue). "
        "2) `segment.rs`: `MusicSegment`, `MusicTrack` (Normal/RandomStep/SequenceStep/Switch), entry/exit cues, fade curves, stinger triggers. "
        "3) `sequencer.rs`: `MusicSequencer` (playlist/switch-container state machine with crossfade transitions & beat-accurate scheduling feeding `sc_wwise_engine::SoundEngine`)."
    ),
}


def load_api_key() -> str:
    env_key = os.environ.get("ANTHROPIC_API_KEY", "").strip()
    if env_key:
        return env_key
    key_file = BATCH_DIR / ".api_key"
    if key_file.exists():
        return key_file.read_text(encoding="utf-8").strip()
    raise SystemExit("ERROR: Set ANTHROPIC_API_KEY or place key in out/anthropic_batch/.api_key")


def api_request(method: str, path: str, payload: dict | None = None, raw: bool = False) -> Any:
    key = load_api_key()
    url = path if path.startswith("http") else f"{API_BASE}{path}"
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    headers = {
        "x-api-key": key,
        "anthropic-version": API_VERSION,
    }
    if data is not None:
        headers["content-type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    for attempt in range(5):
        try:
            with urllib.request.urlopen(req, timeout=120) as resp:
                body = resp.read().decode("utf-8")
                return body if raw else json.loads(body)
        except urllib.error.HTTPError as e:
            err_body = e.read().decode("utf-8", errors="replace")
            if e.code in (429, 500, 502, 503, 529) and attempt < 4:
                time.sleep(2 ** attempt)
                continue
            raise SystemExit(f"HTTP {e.code} on {method} {url}: {err_body[:600]}")
        except Exception as e:
            if attempt < 4:
                time.sleep(2 ** attempt)
                continue
            raise


def estimate_cost(model: str, usage: dict[str, int]) -> float:
    m = model.lower()
    in_p, out_p = PRICE_PER_M["opus"] if "opus" in m else PRICE_PER_M["haiku"] if "haiku" in m else PRICE_PER_M["sonnet"]
    inp = usage.get("input_tokens", 0)
    cache_create = usage.get("cache_creation_input_tokens", 0)
    cache_read = usage.get("cache_read_input_tokens", 0)
    out = usage.get("output_tokens", 0)
    return (inp * in_p + cache_create * in_p * 1.25 + cache_read * in_p * 0.10 + out * out_p) / 1_000_000.0


def parse_sc_deps(crate: str) -> list[str]:
    toml = (REPO / "crates" / crate / "Cargo.toml").read_text(encoding="utf-8")
    deps: list[str] = []
    in_deps = False
    for line in toml.splitlines():
        s = line.strip()
        if s.startswith("["):
            in_deps = s == "[dependencies]"
            continue
        if in_deps and "path" in s and "=" in s:
            name = s.split("=", 1)[0].strip()
            if name.startswith("sc-") or name == "open-sc":
                deps.append(name)
    return deps


def extract_pub_api(crate: str, max_chars: int = 12000) -> str:
    """Extract concise public API summary of a workspace crate for downstream consumers."""
    src_dir = REPO / "crates" / crate / "src"
    if not src_dir.exists():
        return ""
    out: list[str] = [f"### Upstream crate `{crate}` public API:"]
    total = 0
    for rs in sorted(src_dir.glob("*.rs")):
        lines = rs.read_text(encoding="utf-8").splitlines()
        picked: list[str] = []
        in_test = False
        brace_keep = 0
        for line in lines:
            st = line.strip()
            if st.startswith("#[cfg(test)]"):
                in_test = True
                break
            if in_test:
                continue
            if brace_keep > 0:
                picked.append(line)
                brace_keep += line.count("{") - line.count("}")
                continue
            if re.match(r"^pub(\s*\([^)]*\))?\s+(mod|use|struct|enum|trait|type|const|fn|unsafe\s+fn)\b", st):
                if st.startswith("pub struct ") or st.startswith("pub enum ") or st.startswith("pub trait "):
                    picked.append(line)
                    if "{" in line and "}" not in line:
                        brace_keep = line.count("{") - line.count("}")
                elif st.startswith("pub fn ") or st.startswith("pub const ") or st.startswith("pub type ") or st.startswith("pub mod ") or st.startswith("pub use "):
                    sig = line.split("{")[0].rstrip()
                    picked.append(sig + (";" if not sig.endswith(";") else ""))
            elif re.match(r"^impl\b", st):
                picked.append(line.split("{")[0].rstrip() + " {")
            elif re.match(r"^\s+pub\s+(const\s+)?fn\s+", line):
                sig = line.split("{")[0].rstrip()
                picked.append(sig + ";")
        if picked:
            block = f"// crates/{crate}/src/{rs.name}\n" + "\n".join(picked[:140])
            if total + len(block) > max_chars:
                block = block[: max(0, max_chars - total)]
            out.append(block)
            total += len(block)
            if total >= max_chars:
                break
    return "\n".join(out)


def extract_recomp_hints(crate: str, max_chars: int = 8000) -> str:
    """Mine real SimCity class names, ScView struct field offsets, and method signatures from src/recomp/."""
    dirs = CRATE_RECOMP_DIRS.get(crate, [])
    if not dirs:
        return ""
    views: list[str] = []
    methods: list[str] = []
    seen_views: set[str] = set()
    for rel in dirs:
        base = REPO / "src" / "recomp" / rel
        if not base.exists():
            continue
        files = sorted(base.rglob("*.cpp"))[:40]
        for cpp in files:
            try:
                head = cpp.read_text(encoding="utf-8", errors="ignore")[:12000]
            except OSError:
                continue
            for m in re.finditer(r"struct (ScView_[A-Za-z0-9_]+)\s*\{([^}]{1,900})\}", head):
                vname = m.group(1)
                if vname in seen_views:
                    continue
                seen_views.add(vname)
                fields = [l.strip() for l in m.group(2).splitlines() if "FieldAt<" in l][:14]
                if fields:
                    views.append(f"{vname}: " + "; ".join(fields))
            for m in re.finditer(r"// \[5\.1\] assinatura:\s*(.+)", head):
                sig = m.group(1).strip()
                if len(methods) < 80:
                    methods.append(sig)
    parts: list[str] = []
    if views:
        parts.append("### Original binary struct layouts (`ScView_*` offsets from `src/recomp/`):\n" + "\n".join(views[:35]))
    if methods:
        parts.append("### Sample original C++ method signatures:\n" + "\n".join(methods[:60]))
    txt = "\n\n".join(parts)
    return txt[:max_chars]


def read_crate_sources(crate: str, max_chars: int = 45000) -> str:
    src_dir = REPO / "crates" / crate / "src"
    parts: list[str] = []
    total = 0
    for rs in sorted(src_dir.glob("*.rs")):
        content = rs.read_text(encoding="utf-8")
        chunk = f"=== FILE: src/{rs.name} ===\n{content}\n=== END FILE ==="
        if total + len(chunk) > max_chars:
            chunk = chunk[: max(0, max_chars - total)]
        parts.append(chunk)
        total += len(chunk)
    return "\n\n".join(parts)


SYSTEM_PROMPT = """You are a principal Rust systems engineer working on `open-sc`, a clean-room LGPL-3.0-or-later Rust reimplementation of SimCity (2013).

STRICT RULES (NON-NEGOTIABLE):
1. `#![forbid(unsafe_code)]` at the top of `src/lib.rs` (or `src/main.rs` for binary crates). Zero `unsafe` anywhere!
2. Rust Edition 2024. Use ONLY the Rust standard library (`std`/`core`) and the exact workspace crates listed in the crate's `Cargo.toml`. NEVER invent external dependencies not listed in `Cargo.toml`!
3. Clean, idiomatic, production-grade Rust:
   - Typed `Error` enum implementing `Display` + `std::error::Error`, plus `pub type Result<T> = core::result::Result<T, Error>;`
   - Clean module decomposition (`src/lib.rs` + 3 to 6 well-structured submodules in `src/*.rs`).
   - Clear `///` doc comments on public types and functions.
   - NO `todo!()`, NO `unimplemented!()`, NO placeholder stubs — every method must have a real, working implementation!
   - Deterministic algorithms everywhere (use `BTreeMap`/`BTreeSet` when iteration order matters; never rely on randomized `HashMap` iteration order in deterministic logic; never use `f32::mul_add` / FMA in simulation/physics/DSP).
   - Zero compiler warnings and ZERO `cargo clippy --tests -- -D warnings` warnings! (Avoid `needless_range_loop`, `manual_clamp`, `collapsible_if`, `dead_code`, `unused_imports`, `derivable_impls`, `too_many_arguments`, etc.)
4. Thorough unit tests (`#[cfg(test)] mod tests`) inside EVERY module covering normal paths, edge cases (empty inputs, bounds, overflow, NaN/Inf, round-trips), and invariants — target 40–80 meaningful passing tests per crate!
5. Clean-room hygiene: write 100% original Rust from domain knowledge and structural specs. Never copy proprietary code or assets.
6. OUTPUT FORMAT (CRITICAL — parsed automatically by script):
   Output ONLY file blocks in this exact format (no markdown fences wrapping the markers, no extra chatter outside blocks):

=== FILE: src/lib.rs ===
<full file content>
=== END FILE ===

=== FILE: src/submod.rs ===
<full file content>
=== END FILE ===

Every file you emit MUST be complete (never truncated with `// ...`). If `src/lib.rs` declares `pub mod foo;`, you MUST emit `=== FILE: src/foo.rs ===`."""


def build_wave_prompt(crate: str) -> str:
    cargo_toml = (REPO / "crates" / crate / "Cargo.toml").read_text(encoding="utf-8")
    deps = parse_sc_deps(crate)
    dep_apis = "\n\n".join(extract_pub_api(d) for d in deps if d)
    recomp = extract_recomp_hints(crate)
    brief = CRATE_BRIEFS.get(crate, f"Implement clean-room production Rust modules and thorough unit tests for `{crate}` matching its `Cargo.toml` description and upstream `sc-*` APIs.")
    existing = ""
    if crate == "sc-glassbox":
        existing = "\n\n### EXISTING `crates/sc-glassbox` CODE (MUST PRESERVE ALL EXISTING PUBLIC EXPORTS & TESTS INTACT — `sc-ffi` DEPENDS ON THEM!):\n" + read_crate_sources(crate, 30000)
    elif crate == "open-sc":
        existing = "\n\nNote: `open-sc` is a binary crate (`src/main.rs` + modules) wiring `sc-city-app` and `sc-platform`."

    return f"""Implement the clean-room Rust crate `{crate}` for `open-sc`.

### Crate `Cargo.toml` (DO NOT add external crates — use ONLY `std` and dependencies listed below):
```toml
{cargo_toml.strip()}
```

### Design Brief & Required Modules:
{brief}
{existing}

{dep_apis}

{recomp}

Remember:
- `#![forbid(unsafe_code)]`, Rust edition 2024, 0 warnings under `cargo clippy --tests -- -D warnings`.
- Every `pub mod` declared in `src/lib.rs` must have a complete `=== FILE: src/<mod>.rs ===` block.
- Verify every import against the exact upstream public APIs shown above (do NOT guess nonexistent methods or types!).
- Include comprehensive `#[cfg(test)]` unit tests in every module (aim for 40–80 passing tests total).
"""


def extract_files(text: str) -> list[tuple[str, str]]:
    files: list[tuple[str, str]] = []
    pat = re.compile(r"=== FILE:\s*([^\n=]+?)\s*===\n(.*?)=== END FILE ===", re.DOTALL)
    for m in pat.finditer(text):
        rel = m.group(1).strip()
        body = m.group(2)
        if body.startswith("```"):
            lines = body.splitlines()
            if lines and lines[0].startswith("```"):
                lines = lines[1:]
            if lines and lines[-1].strip() == "```":
                lines = lines[:-1]
            body = "\n".join(lines) + "\n"
        files.append((rel, body))
    return files


def apply_crate_files(crate: str, files: list[tuple[str, str]], preserve_existing: bool = False) -> list[str]:
    crate_dir = (REPO / "crates" / crate).resolve()
    src_dir = (crate_dir / "src").resolve()
    src_dir.mkdir(parents=True, exist_ok=True)
    written: list[str] = []
    emitted_paths: set[Path] = set()
    for rel, body in files:
        if rel.startswith(f"crates/{crate}/"):
            rel = rel[len(f"crates/{crate}/") :]
        if not rel.startswith("src/") or ".." in rel or not rel.endswith(".rs"):
            print(f"  [warn] skipping unexpected path {rel!r} for {crate}")
            continue
        target = (crate_dir / rel).resolve()
        if not str(target).startswith(str(src_dir)):
            print(f"  [warn] refusing path escape {target}")
            continue
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(body.rstrip() + "\n", encoding="utf-8")
        emitted_paths.add(target)
        written.append(rel)
    if not preserve_existing and written:
        # Remove stale generated files in src/ only if lib.rs or main.rs was rewritten
        if (src_dir / "lib.rs") in emitted_paths or (src_dir / "main.rs") in emitted_paths:
            for old in src_dir.glob("*.rs"):
                if old not in emitted_paths:
                    old.unlink()
    return written


def run_agent_gate(crate: str) -> tuple[str, bool, str]:
    p = subprocess.run(
        [str(REPO / "scripts" / "wave_gate.sh"), "agent", crate],
        cwd=str(REPO),
        capture_output=True,
        text=True,
        timeout=300,
    )
    out = (p.stdout + "\n" + p.stderr).strip()
    return crate, p.returncode == 0, out


def cmd_submit_wave(args: argparse.Namespace) -> None:
    BATCH_DIR.mkdir(parents=True, exist_ok=True)
    crates = args.crates.split(",") if args.crates else WAVES[args.wave]
    model = args.model
    requests = []
    for crate in crates:
        prompt = build_wave_prompt(crate)
        requests.append({
            "custom_id": f"w{args.wave}__{crate}",
            "params": {
                "model": model,
                "max_tokens": args.max_tokens,
                "system": [
                    {
                        "type": "text",
                        "text": SYSTEM_PROMPT,
                        "cache_control": {"type": "ephemeral"},
                    }
                ],
                "messages": [{"role": "user", "content": prompt}],
            },
        })
    meta_path = BATCH_DIR / f"wave{args.wave}_request_meta.json"
    resp = api_request("POST", "/messages/batches", {"requests": requests})
    batch_id = resp["id"]
    meta = {
        "batch_id": batch_id,
        "wave": args.wave,
        "kind": "implement",
        "model": model,
        "crates": crates,
        "submitted_at": time.time(),
    }
    meta_path.write_text(json.dumps(meta, indent=2), encoding="utf-8")
    (BATCH_DIR / f"{batch_id}.meta.json").write_text(json.dumps(meta, indent=2), encoding="utf-8")
    print(f"SUBMITTED batch={batch_id} wave={args.wave} model={model} crates={crates} status={resp.get('processing_status')}")


def cmd_fix_wave(args: argparse.Namespace) -> None:
    BATCH_DIR.mkdir(parents=True, exist_ok=True)
    crates = args.crates.split(",") if args.crates else WAVES[args.wave]
    failing: list[tuple[str, str]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=min(6, len(crates))) as ex:
        for crate, ok, out in ex.map(run_agent_gate, crates):
            print(f"  gate {crate}: {'PASS' if ok else 'FAIL'}")
            if not ok:
                failing.append((crate, out))
    if not failing:
        print(f"Wave {args.wave}: ALL {len(crates)} crates already PASS!")
        return
    model = args.model
    requests = []
    for crate, err_out in failing:
        deps = parse_sc_deps(crate)
        dep_apis = "\n\n".join(extract_pub_api(d, max_chars=8000) for d in deps)
        srcs = read_crate_sources(crate, max_chars=65000)
        prompt = f"""Fix ALL compiler, test, and clippy (`-D warnings`) errors in crate `{crate}`.

### Exact `wave_gate.sh agent {crate}` error output:
```
{err_out[-12000:]}
```

### Upstream APIs:
{dep_apis}

### Current crate source files:
{srcs}

Output ONLY the files that need changes (complete file contents, never truncated) using `=== FILE: src/<name>.rs ===` ... `=== END FILE ===`.
Keep `#![forbid(unsafe_code)]`, keep ALL existing tests passing, and ensure ZERO warnings under `cargo clippy --tests -- -D warnings`!"""
        requests.append({
            "custom_id": f"w{args.wave}_fix__{crate}",
            "params": {
                "model": model,
                "max_tokens": args.max_tokens,
                "system": [
                    {
                        "type": "text",
                        "text": SYSTEM_PROMPT,
                        "cache_control": {"type": "ephemeral"},
                    }
                ],
                "messages": [{"role": "user", "content": prompt}],
            },
        })
    resp = api_request("POST", "/messages/batches", {"requests": requests})
    batch_id = resp["id"]
    meta = {
        "batch_id": batch_id,
        "wave": args.wave,
        "kind": "fix",
        "model": model,
        "crates": [c for c, _ in failing],
        "submitted_at": time.time(),
    }
    (BATCH_DIR / f"{batch_id}.meta.json").write_text(json.dumps(meta, indent=2), encoding="utf-8")
    print(f"SUBMITTED FIX batch={batch_id} wave={args.wave} model={model} crates={meta['crates']}")


def cmd_wait_apply(args: argparse.Namespace) -> None:
    batch_id = args.batch_id
    meta_file = BATCH_DIR / f"{batch_id}.meta.json"
    meta = json.loads(meta_file.read_text(encoding="utf-8")) if meta_file.exists() else {}
    t0 = time.time()
    while True:
        st = api_request("GET", f"/messages/batches/{batch_id}")
        pstatus = st.get("processing_status")
        counts = st.get("request_counts", {})
        print(f"  [{int(time.time()-t0)}s] batch={batch_id} status={pstatus} counts={counts}", flush=True)
        if pstatus == "ended":
            break
        time.sleep(args.poll_sec)

    results_url = st.get("results_url")
    if not results_url:
        raise SystemExit(f"Batch {batch_id} ended without results_url: {st}")
    raw_jsonl = api_request("GET", results_url, raw=True)
    (BATCH_DIR / f"{batch_id}.results.jsonl").write_text(raw_jsonl, encoding="utf-8")

    total_cost = 0.0
    total_in = 0
    total_out = 0
    applied_crates: list[str] = []
    preserve = meta.get("kind") == "fix"
    for line in raw_jsonl.splitlines():
        if not line.strip():
            continue
        row = json.loads(line)
        cid = row.get("custom_id", "")
        crate = cid.split("__", 1)[1] if "__" in cid else cid
        res = row.get("result", {})
        rtype = res.get("type")
        if rtype != "succeeded":
            print(f"  [ERROR] {cid}: {rtype} {res}")
            continue
        msg = res["message"]
        model = msg.get("model", meta.get("model", "claude-opus-5-5"))
        usage = msg.get("usage", {})
        cost = estimate_cost(model, usage)
        total_cost += cost
        total_in += usage.get("input_tokens", 0) + usage.get("cache_read_input_tokens", 0) + usage.get("cache_creation_input_tokens", 0)
        total_out += usage.get("output_tokens", 0)
        stop_reason = msg.get("stop_reason")
        text = "".join(b.get("text", "") for b in msg.get("content", []) if b.get("type") == "text")
        files = extract_files(text)
        written = apply_crate_files(crate, files, preserve_existing=(preserve or crate == "sc-glassbox"))
        applied_crates.append(crate)
        print(f"  APPLIED {crate}: {len(written)} files ({', '.join(written)}) | out={usage.get('output_tokens',0)} stop={stop_reason} est=${cost:.3f}")

    ledger_entry = {
        "ts": time.time(),
        "batch_id": batch_id,
        "wave": meta.get("wave"),
        "kind": meta.get("kind", "unknown"),
        "model": meta.get("model", ""),
        "crates": applied_crates,
        "input_tokens": total_in,
        "output_tokens": total_out,
        "est_usd": round(total_cost, 4),
    }
    with LEDGER_PATH.open("a", encoding="utf-8") as f:
        f.write(json.dumps(ledger_entry) + "\n")

    print(f"\nBatch {batch_id} complete: in={total_in:,} out={total_out:,} est_cost=${total_cost:.2f}")
    if applied_crates and not args.no_gate:
        print(f"Running parallel wave_gate.sh agent on {len(applied_crates)} crates...")
        passed = 0
        with concurrent.futures.ThreadPoolExecutor(max_workers=min(6, len(applied_crates))) as ex:
            for crate, ok, out in ex.map(run_agent_gate, applied_crates):
                if ok:
                    passed += 1
                    m = re.findall(r"(\d+) passed", out)
                    tcount = sum(int(x) for x in m)
                    print(f"  [PASS] {crate} ({tcount} tests, 0 clippy warnings)")
                else:
                    tail = "\n".join(out.splitlines()[-15:])
                    print(f"  [FAIL] {crate}:\n{tail}\n")
        print(f"Gate summary: {passed}/{len(applied_crates)} PASSED")


def cmd_gate_wave(args: argparse.Namespace) -> None:
    crates = args.crates.split(",") if args.crates else WAVES[args.wave]
    passed = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=min(6, len(crates))) as ex:
        for crate, ok, out in ex.map(run_agent_gate, crates):
            if ok:
                passed += 1
                m = re.findall(r"(\d+) passed", out)
                print(f"  [PASS] {crate} ({sum(int(x) for x in m)} tests)")
            else:
                print(f"  [FAIL] {crate}:\n" + "\n".join(out.splitlines()[-20:]))
    print(f"Wave {args.wave} gate: {passed}/{len(crates)} PASSED")
    if passed != len(crates):
        sys.exit(1)


def cmd_ledger(_args: argparse.Namespace) -> None:
    if not LEDGER_PATH.exists():
        print("No batches recorded yet.")
        return
    tot = 0.0
    for line in LEDGER_PATH.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        e = json.loads(line)
        tot += e.get("est_usd", 0.0)
        print(f"  w{e.get('wave')} {e.get('kind'):9s} {e.get('batch_id')} {e.get('model'):18s} out={e.get('output_tokens',0):7,} est=${e.get('est_usd',0):.3f} crates={e.get('crates')}")
    print(f"TOTAL estimated spend: ${tot:.2f}")


def main() -> None:
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("submit-wave")
    p.add_argument("wave", type=int)
    p.add_argument("--model", default="claude-opus-5-5")
    p.add_argument("--crates", default="")
    p.add_argument("--max-tokens", type=int, default=32000)
    p.set_defaults(func=cmd_submit_wave)

    p = sub.add_parser("fix-wave")
    p.add_argument("wave", type=int)
    p.add_argument("--model", default="claude-sonnet-5-5")
    p.add_argument("--crates", default="")
    p.add_argument("--max-tokens", type=int, default=32000)
    p.set_defaults(func=cmd_fix_wave)

    p = sub.add_parser("wait-apply")
    p.add_argument("batch_id")
    p.add_argument("--poll-sec", type=int, default=15)
    p.add_argument("--no-gate", action="store_true")
    p.set_defaults(func=cmd_wait_apply)

    p = sub.add_parser("gate-wave")
    p.add_argument("wave", type=int)
    p.add_argument("--crates", default="")
    p.set_defaults(func=cmd_gate_wave)

    p = sub.add_parser("ledger")
    p.set_defaults(func=cmd_ledger)

    args = ap.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
