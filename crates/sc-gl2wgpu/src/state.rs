//! OpenGL 3.2 Core state tracker and dirty-flagged `PipelineKey` for `sc-gl2wgpu`.
//!
//! Designed around the empirical census (`metadata/gl_census.tsv`):
//! - Per-texture sampler parameters are cached as a compact `SamplerKey` so SimCity's
//!   ~178k/sec `glTexParameteri` calls become a 1-ns equality check with zero GPU work.
//! - Loose program uniforms are written into a flat CPU std140 shadow buffer and flushed
//!   once per draw into `FrameRing` only when dirty.

#![forbid(unsafe_code)]

use bitflags::bitflags;
use rustc_hash::FxHashMap;
use sc_shader::{CompiledShader, ShaderStage};

use crate::enums::*;

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct DirtyFlags: u32 {
        const PIPELINE    = 1 << 0;
        const VIEWPORT    = 1 << 1;
        const SCISSOR     = 1 << 2;
        const BLEND_CONST = 1 << 3;
        const STENCIL_REF = 1 << 4;
        const UNIFORMS    = 1 << 5;
        const TEXTURES    = 1 << 6;
        const FRAMEBUFFER = 1 << 7;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SamplerKey {
    pub min_filter: u32,
    pub mag_filter: u32,
    pub wrap_s: u32,
    pub wrap_t: u32,
    pub wrap_r: u32,
    pub compare_mode: u32,
    pub compare_func: u32,
    pub srgb_decode: u32,
    pub max_aniso_bits: u32,
}

impl Default for SamplerKey {
    fn default() -> Self {
        Self {
            min_filter: GL_NEAREST_MIPMAP_LINEAR,
            mag_filter: GL_LINEAR,
            wrap_s: GL_REPEAT,
            wrap_t: GL_REPEAT,
            wrap_r: GL_REPEAT,
            compare_mode: 0,
            compare_func: GL_LEQUAL,
            srgb_decode: 0x8A48, // GL_DECODE_EXT
            max_aniso_bits: 1.0_f32.to_bits(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BufferObj {
    pub data: Vec<u8>,
    pub version: u64,
    pub usage: u32,
    pub mapped: bool,
}

impl Default for BufferObj {
    fn default() -> Self {
        Self {
            data: Vec::new(),
            version: 0,
            usage: 0,
            mapped: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TextureObj {
    pub target: u32,
    pub internal_format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_levels: u32,
    pub sampler: SamplerKey,
    pub generation: u64,
}

impl Default for TextureObj {
    fn default() -> Self {
        Self {
            target: GL_TEXTURE_2D,
            internal_format: GL_RGBA8,
            width: 0,
            height: 0,
            depth: 1,
            mip_levels: 1,
            sampler: SamplerKey::default(),
            generation: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VertexAttribState {
    pub enabled: bool,
    pub size: i32,
    pub gl_type: u32,
    pub normalized: bool,
    pub stride: i32,
    pub offset: usize,
    pub buffer: u32,
    pub divisor: u32,
}

impl Default for VertexAttribState {
    fn default() -> Self {
        Self {
            enabled: false,
            size: 4,
            gl_type: GL_FLOAT,
            normalized: false,
            stride: 0,
            offset: 0,
            buffer: 0,
            divisor: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VaoObj {
    pub attribs: [VertexAttribState; 16],
    pub element_array_buffer: u32,
}

impl Default for VaoObj {
    fn default() -> Self {
        Self {
            attribs: [VertexAttribState::default(); 16],
            element_array_buffer: 0,
        }
    }
}

#[derive(Debug)]
pub struct ShaderObj {
    pub stage: ShaderStage,
    pub source: String,
    pub compiled: Option<CompiledShader>,
    pub compile_log: String,
}

#[derive(Debug, Clone)]
pub struct UniformSlot {
    pub stage: ShaderStage,
    pub offset: u32,
    pub size: u32,
    pub is_sampler: bool,
    pub sampler_index: u32,
}

#[derive(Debug)]
pub struct ProgramObj {
    pub vertex_shader: Option<u32>,
    pub fragment_shader: Option<u32>,
    pub linked: bool,
    pub link_log: String,
    pub vs_uniform_shadow: Vec<u8>,
    pub fs_uniform_shadow: Vec<u8>,
    pub vs_dirty: bool,
    pub fs_dirty: bool,
    pub uniform_locations: FxHashMap<String, i32>,
    pub uniform_slots: Vec<UniformSlot>,
    pub sampler_units: FxHashMap<u32, i32>, // (stage<<16 | sampler_idx) -> texture unit
}

impl Default for ProgramObj {
    fn default() -> Self {
        Self {
            vertex_shader: None,
            fragment_shader: None,
            linked: false,
            link_log: String::new(),
            vs_uniform_shadow: Vec::new(),
            fs_uniform_shadow: Vec::new(),
            vs_dirty: true,
            fs_dirty: true,
            uniform_locations: FxHashMap::default(),
            uniform_slots: Vec::new(),
            sampler_units: FxHashMap::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PipelineKey {
    pub program: u32,
    pub topology: u32,
    pub blend_enabled: bool,
    pub blend_src_rgb: u32,
    pub blend_dst_rgb: u32,
    pub blend_src_a: u32,
    pub blend_dst_a: u32,
    pub blend_eq_rgb: u32,
    pub blend_eq_a: u32,
    pub depth_test: bool,
    pub depth_write: bool,
    pub depth_func: u32,
    pub cull_enabled: bool,
    pub cull_mode: u32,
    pub front_face: u32,
    pub color_mask: u8,
}

/// Complete CPU-side OpenGL 3.2 Core state tracker (zero GPU dependencies; 100% unit-testable).
pub struct GlState {
    pub next_id: u32,
    pub dirty: DirtyFlags,
    pub buffers: FxHashMap<u32, BufferObj>,
    pub textures: FxHashMap<u32, TextureObj>,
    pub vaos: FxHashMap<u32, VaoObj>,
    pub shaders: FxHashMap<u32, ShaderObj>,
    pub programs: FxHashMap<u32, ProgramObj>,

    pub active_texture: u32,
    pub bound_textures_2d: [u32; 32],
    pub bound_array_buffer: u32,
    pub bound_vao: u32,
    pub bound_program: u32,

    pub clear_color: [f32; 4],
    pub clear_depth: f64,
    pub clear_stencil: i32,
    pub viewport: [i32; 4],
    pub scissor: [i32; 4],
    pub scissor_enabled: bool,
    pub depth_range: [f64; 2],

    pub blend_enabled: bool,
    pub blend_src_rgb: u32,
    pub blend_dst_rgb: u32,
    pub blend_src_a: u32,
    pub blend_dst_a: u32,
    pub blend_eq_rgb: u32,
    pub blend_eq_a: u32,

    pub depth_test: bool,
    pub depth_write: bool,
    pub depth_func: u32,
    pub cull_enabled: bool,
    pub cull_mode: u32,
    pub front_face: u32,
    pub color_mask: u8,

    // Telemetry counters
    pub tex_param_redundant_skipped: u64,
    pub tex_param_applied: u64,
}

impl GlState {
    pub fn new(width: i32, height: i32) -> Self {
        let mut vaos = FxHashMap::default();
        vaos.insert(0, VaoObj::default());
        Self {
            next_id: 1,
            dirty: DirtyFlags::all(),
            buffers: FxHashMap::default(),
            textures: FxHashMap::default(),
            vaos,
            shaders: FxHashMap::default(),
            programs: FxHashMap::default(),
            active_texture: 0,
            bound_textures_2d: [0; 32],
            bound_array_buffer: 0,
            bound_vao: 0,
            bound_program: 0,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            clear_depth: 1.0,
            clear_stencil: 0,
            viewport: [0, 0, width, height],
            scissor: [0, 0, width, height],
            scissor_enabled: false,
            depth_range: [0.0, 1.0],
            blend_enabled: false,
            blend_src_rgb: GL_ONE,
            blend_dst_rgb: GL_ZERO,
            blend_src_a: GL_ONE,
            blend_dst_a: GL_ZERO,
            blend_eq_rgb: GL_FUNC_ADD,
            blend_eq_a: GL_FUNC_ADD,
            depth_test: false,
            depth_write: true,
            depth_func: GL_LESS,
            cull_enabled: false,
            cull_mode: GL_BACK,
            front_face: GL_CCW,
            color_mask: 0x0F,
            tex_param_redundant_skipped: 0,
            tex_param_applied: 0,
        }
    }

    pub fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Fast-path `glTexParameteri`: skips redundant writes (SimCity calls this ~178k/sec!).
    pub fn tex_parameter_i(&mut self, _target: u32, pname: u32, param: i32) {
        let unit = (self.active_texture as usize).min(31);
        let tex_id = self.bound_textures_2d[unit];
        let Some(tex) = self.textures.get_mut(&tex_id) else {
            return;
        };
        let p = param as u32;
        let slot = match pname {
            0x2801 => &mut tex.sampler.min_filter,   // GL_TEXTURE_MIN_FILTER
            0x2800 => &mut tex.sampler.mag_filter,   // GL_TEXTURE_MAG_FILTER
            0x2802 => &mut tex.sampler.wrap_s,       // GL_TEXTURE_WRAP_S
            0x2803 => &mut tex.sampler.wrap_t,       // GL_TEXTURE_WRAP_T
            0x8072 => &mut tex.sampler.wrap_r,       // GL_TEXTURE_WRAP_R
            0x884C => &mut tex.sampler.compare_mode, // GL_TEXTURE_COMPARE_MODE
            0x884D => &mut tex.sampler.compare_func, // GL_TEXTURE_COMPARE_FUNC
            0x8A48 => &mut tex.sampler.srgb_decode,  // GL_TEXTURE_SRGB_DECODE_EXT
            _ => return,
        };
        if *slot == p {
            self.tex_param_redundant_skipped += 1;
            return;
        }
        *slot = p;
        self.tex_param_applied += 1;
        self.dirty.insert(DirtyFlags::TEXTURES);
    }

    pub fn current_pipeline_key(&self, topology: u32) -> PipelineKey {
        PipelineKey {
            program: self.bound_program,
            topology,
            blend_enabled: self.blend_enabled,
            blend_src_rgb: self.blend_src_rgb,
            blend_dst_rgb: self.blend_dst_rgb,
            blend_src_a: self.blend_src_a,
            blend_dst_a: self.blend_dst_a,
            blend_eq_rgb: self.blend_eq_rgb,
            blend_eq_a: self.blend_eq_a,
            depth_test: self.depth_test,
            depth_write: self.depth_write,
            depth_func: self.depth_func,
            cull_enabled: self.cull_enabled,
            cull_mode: self.cull_mode,
            front_face: self.front_face,
            color_mask: self.color_mask,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redundant_tex_parameter_calls_are_skipped_without_dirtying() {
        let mut st = GlState::new(1280, 720);
        let tid = st.alloc_id();
        st.textures.insert(tid, TextureObj::default());
        st.bound_textures_2d[0] = tid;
        st.dirty.remove(DirtyFlags::TEXTURES);

        // Default wrap_s is GL_REPEAT -> redundant!
        st.tex_parameter_i(GL_TEXTURE_2D, 0x2802, GL_REPEAT as i32);
        assert_eq!(st.tex_param_redundant_skipped, 1);
        assert!(!st.dirty.contains(DirtyFlags::TEXTURES));

        // Changing to GL_CLAMP_TO_EDGE dirties once, then repeats are skipped
        st.tex_parameter_i(GL_TEXTURE_2D, 0x2802, GL_CLAMP_TO_EDGE as i32);
        assert_eq!(st.tex_param_applied, 1);
        assert!(st.dirty.contains(DirtyFlags::TEXTURES));
        st.dirty.remove(DirtyFlags::TEXTURES);

        st.tex_parameter_i(GL_TEXTURE_2D, 0x2802, GL_CLAMP_TO_EDGE as i32);
        assert_eq!(st.tex_param_redundant_skipped, 2);
        assert!(!st.dirty.contains(DirtyFlags::TEXTURES));
    }
}
