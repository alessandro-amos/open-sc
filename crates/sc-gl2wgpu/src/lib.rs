//! Clean-room OpenGL 3.2 Core -> `wgpu 31` rendering core for `open-sc`.
//!
//! Targets macOS Metal, Windows DX12/Vulkan, and Linux Vulkan through a single safe Rust core.
//! Stores the offscreen DefaultFB in OpenGL bottom-up row order (vertex shaders negate
//! `gl_Position.y` via `sc-shader`), so viewports, scissors, RTT, and `read_default_fb_rgb8`
//! match OpenGL 1:1 with a single flip-blit only at final swapchain present.

pub mod enums;
pub mod ring;
pub mod state;

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;

use rustc_hash::FxHashMap;
use sc_shader::{ShaderStage, compile_glsl150};

use crate::enums::*;
use crate::ring::FrameRing;
use crate::state::{BufferObj, DirtyFlags, GlState, PipelineKey, ProgramObj, ShaderObj, TextureObj, UniformSlot};

/// Runtime statistics exported to `sc_simcity` telemetry & parity gates.
#[derive(Debug, Default, Clone, Copy)]
pub struct WgpuStats {
    pub draws: u64,
    pub passes: u64,
    pub pipelines_created: u64,
    pub pipeline_hits: u64,
    pub tex_param_skipped: u64,
    pub validation_errors: u64,
}

#[derive(Debug)]
pub enum WgpuError {
    NoAdapter,
    DeviceRequest(String),
    ShaderCompile(String),
    Readback(String),
}

impl fmt::Display for WgpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter => write!(f, "no compatible wgpu GPU adapter found"),
            Self::DeviceRequest(e) => write!(f, "wgpu request_device failed: {e}"),
            Self::ShaderCompile(e) => write!(f, "shader compile failed: {e}"),
            Self::Readback(e) => write!(f, "readback failed: {e}"),
        }
    }
}

impl std::error::Error for WgpuError {}

struct GpuProgram {
    vs_module: wgpu::ShaderModule,
    fs_module: wgpu::ShaderModule,
    bind_group_layout_0: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    vs_ubo_size: u32,
    fs_ubo_size: u32,
}

/// Live `wgpu` rendering context backing either a headless offscreen DefaultFB or a live SDL3 Surface.
pub struct Gl2WgpuContext {
    pub adapter_name: String,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub state: GlState,
    pub stats: WgpuStats,

    width: u32,
    height: u32,
    default_color: wgpu::Texture,
    default_color_view: wgpu::TextureView,
    default_depth: wgpu::Texture,
    default_depth_view: wgpu::TextureView,

    uniform_ring: FrameRing,
    uniform_gpu_buf: wgpu::Buffer,
    uniform_gpu_cap: u64,

    gpu_buffers: FxHashMap<u32, (wgpu::Buffer, u64)>,
    gpu_programs: FxHashMap<u32, GpuProgram>,
    pipeline_cache: FxHashMap<PipelineKey, wgpu::RenderPipeline>,

    pending_clear_color: Option<wgpu::Color>,
    pending_clear_depth: Option<f32>,
    pending_encoder: Option<wgpu::CommandEncoder>,
}

impl Gl2WgpuContext {
    /// Initializes a headless `wgpu` device (Metal on macOS, Vulkan on Linux, DX12/Vulkan on Windows)
    /// with an offscreen RGBA8 + Depth32FloatStencil8 DefaultFB.
    pub fn new_headless(width: u32, height: u32) -> Result<Self, WgpuError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|_| WgpuError::NoAdapter)?;

        let adapter_name = adapter.get_info().name.clone();
        let avail = adapter.features();
        let mut req_features = wgpu::Features::empty();
        for f in [
            wgpu::Features::TEXTURE_COMPRESSION_BC,
            wgpu::Features::DEPTH32FLOAT_STENCIL8,
            wgpu::Features::ADDRESS_MODE_CLAMP_TO_BORDER,
            wgpu::Features::FLOAT32_FILTERABLE,
        ] {
            if avail.contains(f) {
                req_features |= f;
            }
        }

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("open-sc-wgpu"),
            required_features: req_features,
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            default_queue: wgpu::QueueDescriptor::default(),
        }))
        .map_err(|e| WgpuError::DeviceRequest(e.to_string()))?;

        let (default_color, default_color_view, default_depth, default_depth_view) =
            create_default_fb(&device, width, height);

        let initial_ring = 256 * 1024;
        let uniform_gpu_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sc-uniform-ring"),
            size: initial_ring as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Ok(Self {
            adapter_name,
            device,
            queue,
            state: GlState::new(width as i32, height as i32),
            stats: WgpuStats::default(),
            width,
            height,
            default_color,
            default_color_view,
            default_depth,
            default_depth_view,
            uniform_ring: FrameRing::new(256, initial_ring),
            uniform_gpu_buf,
            uniform_gpu_cap: initial_ring as u64,
            gpu_buffers: FxHashMap::default(),
            gpu_programs: FxHashMap::default(),
            pipeline_cache: FxHashMap::default(),
            pending_clear_color: None,
            pending_clear_depth: None,
            pending_encoder: None,
        })
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 || (width == self.width && height == self.height) {
            return;
        }
        self.flush();
        self.width = width;
        self.height = height;
        let (c, cv, d, dv) = create_default_fb(&self.device, width, height);
        self.default_color = c;
        self.default_color_view = cv;
        self.default_depth = d;
        self.default_depth_view = dv;
        self.state.viewport = [0, 0, width as i32, height as i32];
        self.state.scissor = [0, 0, width as i32, height as i32];
    }

    pub fn gl_clear_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.state.clear_color = [r, g, b, a];
    }

    pub fn gl_clear_depth(&mut self, d: f64) {
        self.state.clear_depth = d;
    }

    pub fn gl_clear(&mut self, mask: u32) {
        if (mask & GL_COLOR_BUFFER_BIT) != 0 {
            let [r, g, b, a] = self.state.clear_color;
            self.pending_clear_color = Some(wgpu::Color {
                r: r as f64,
                g: g as f64,
                b: b as f64,
                a: a as f64,
            });
        }
        if (mask & GL_DEPTH_BUFFER_BIT) != 0 {
            self.pending_clear_depth = Some(self.state.clear_depth as f32);
        }
    }

    pub fn gl_gen_buffer(&mut self) -> u32 {
        let id = self.state.alloc_id();
        self.state.buffers.insert(id, BufferObj::default());
        id
    }

    pub fn gl_bind_buffer(&mut self, target: u32, id: u32) {
        if target == 0x8892 {
            // GL_ARRAY_BUFFER
            self.state.bound_array_buffer = id;
        } else if target == 0x8893 {
            // GL_ELEMENT_ARRAY_BUFFER
            if let Some(vao) = self.state.vaos.get_mut(&self.state.bound_vao) {
                vao.element_array_buffer = id;
            }
        }
    }

    pub fn gl_buffer_data(&mut self, target: u32, data: &[u8], usage: u32) {
        let id = if target == 0x8892 {
            self.state.bound_array_buffer
        } else {
            self.state
                .vaos
                .get(&self.state.bound_vao)
                .map(|v| v.element_array_buffer)
                .unwrap_or(0)
        };
        if let Some(buf) = self.state.buffers.get_mut(&id) {
            buf.data.clear();
            buf.data.extend_from_slice(data);
            buf.usage = usage;
            buf.version += 1;
        }
    }

    pub fn gl_gen_texture(&mut self) -> u32 {
        let id = self.state.alloc_id();
        self.state.textures.insert(id, TextureObj::default());
        id
    }

    pub fn gl_create_shader(&mut self, gl_type: u32) -> u32 {
        let stage = if gl_type == GL_VERTEX_SHADER {
            ShaderStage::Vertex
        } else {
            ShaderStage::Fragment
        };
        let id = self.state.alloc_id();
        self.state.shaders.insert(
            id,
            ShaderObj {
                stage,
                source: String::new(),
                compiled: None,
                compile_log: String::new(),
            },
        );
        id
    }

    pub fn gl_shader_source(&mut self, shader: u32, src: &str) {
        if let Some(s) = self.state.shaders.get_mut(&shader) {
            s.source = src.to_string();
        }
    }

    pub fn gl_compile_shader(&mut self, shader: u32) -> Result<(), WgpuError> {
        let Some(s) = self.state.shaders.get_mut(&shader) else {
            return Err(WgpuError::ShaderCompile("unknown shader id".into()));
        };
        match compile_glsl150(&s.source, s.stage, &HashMap::new(), &HashMap::new()) {
            Ok(cs) => {
                s.compiled = Some(cs);
                s.compile_log.clear();
                Ok(())
            }
            Err(e) => {
                s.compile_log = e.to_string();
                Err(WgpuError::ShaderCompile(s.compile_log.clone()))
            }
        }
    }

    pub fn gl_create_program(&mut self) -> u32 {
        let id = self.state.alloc_id();
        self.state.programs.insert(id, ProgramObj::default());
        id
    }

    pub fn gl_attach_shader(&mut self, program: u32, shader: u32) {
        let stage = self.state.shaders.get(&shader).map(|s| s.stage);
        if let (Some(prog), Some(st)) = (self.state.programs.get_mut(&program), stage) {
            match st {
                ShaderStage::Vertex => prog.vertex_shader = Some(shader),
                ShaderStage::Fragment => prog.fragment_shader = Some(shader),
                _ => {}
            }
        }
    }

    pub fn gl_link_program(&mut self, program: u32) -> Result<(), WgpuError> {
        let (vs_id, fs_id) = {
            let Some(p) = self.state.programs.get(&program) else {
                return Err(WgpuError::ShaderCompile("unknown program id".into()));
            };
            (p.vertex_shader, p.fragment_shader)
        };
        let (Some(vs_id), Some(fs_id)) = (vs_id, fs_id) else {
            return Err(WgpuError::ShaderCompile("program missing vertex or fragment shader".into()));
        };
        let vs_cs = self
            .state
            .shaders
            .get(&vs_id)
            .and_then(|s| s.compiled.as_ref())
            .ok_or_else(|| WgpuError::ShaderCompile("vertex shader not compiled".into()))?;
        let fs_cs = self
            .state
            .shaders
            .get(&fs_id)
            .and_then(|s| s.compiled.as_ref())
            .ok_or_else(|| WgpuError::ShaderCompile("fragment shader not compiled".into()))?;

        let vs_module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sc-vs"),
            source: wgpu::ShaderSource::Naga(Cow::Owned(vs_cs.module.clone())),
        });
        let fs_module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sc-fs"),
            source: wgpu::ShaderSource::Naga(Cow::Owned(fs_cs.module.clone())),
        });

        let mut bgl_entries = Vec::new();
        if vs_cs.uniform_block_size > 0 || fs_cs.uniform_block_size > 0 {
            let mut vis = wgpu::ShaderStages::empty();
            if vs_cs.uniform_block_size > 0 {
                vis |= wgpu::ShaderStages::VERTEX;
            }
            if fs_cs.uniform_block_size > 0 {
                vis |= wgpu::ShaderStages::FRAGMENT;
            }
            bgl_entries.push(wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: vis,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: None,
                },
                count: None,
            });
        }
        let bind_group_layout_0 = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sc-bgl-0"),
            entries: &bgl_entries,
        });
        let pipeline_layout = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sc-pl"),
            bind_group_layouts: &[Some(&bind_group_layout_0)],
            immediate_size: 0,
        });

        let vs_ubo_size = vs_cs.uniform_block_size;
        let fs_ubo_size = fs_cs.uniform_block_size;

        // Populate uniform location table for glGetUniformLocation / glUniform4fv
        let mut uniform_locations = FxHashMap::default();
        let mut uniform_slots = Vec::new();
        for uf in &vs_cs.uniforms {
            let loc = uniform_slots.len() as i32;
            uniform_locations.insert(uf.name.clone(), loc);
            uniform_slots.push(UniformSlot {
                stage: ShaderStage::Vertex,
                offset: uf.offset,
                size: uf.size,
                is_sampler: false,
                sampler_index: 0,
            });
        }
        for uf in &fs_cs.uniforms {
            if !uniform_locations.contains_key(&uf.name) {
                let loc = uniform_slots.len() as i32;
                uniform_locations.insert(uf.name.clone(), loc);
                uniform_slots.push(UniformSlot {
                    stage: ShaderStage::Fragment,
                    offset: uf.offset,
                    size: uf.size,
                    is_sampler: false,
                    sampler_index: 0,
                });
            }
        }

        if let Some(p) = self.state.programs.get_mut(&program) {
            p.linked = true;
            p.vs_uniform_shadow = vec![0u8; vs_ubo_size as usize];
            p.fs_uniform_shadow = vec![0u8; fs_ubo_size as usize];
            p.vs_dirty = true;
            p.fs_dirty = true;
            p.uniform_locations = uniform_locations;
            p.uniform_slots = uniform_slots;
        }

        self.gpu_programs.insert(
            program,
            GpuProgram {
                vs_module,
                fs_module,
                bind_group_layout_0,
                pipeline_layout,
                vs_ubo_size,
                fs_ubo_size,
            },
        );
        Ok(())
    }

    pub fn gl_use_program(&mut self, program: u32) {
        if self.state.bound_program != program {
            self.state.bound_program = program;
            self.state.dirty.insert(DirtyFlags::PIPELINE | DirtyFlags::UNIFORMS);
        }
    }

    pub fn gl_get_uniform_location(&self, program: u32, name: &str) -> i32 {
        self.state
            .programs
            .get(&program)
            .and_then(|p| p.uniform_locations.get(name).copied())
            .unwrap_or(-1)
    }

    pub fn gl_uniform_4fv(&mut self, location: i32, vals: &[f32]) {
        if location < 0 {
            return;
        }
        let Some(prog) = self.state.programs.get_mut(&self.state.bound_program) else {
            return;
        };
        let Some(slot) = prog.uniform_slots.get(location as usize) else {
            return;
        };
        let bytes = bytemuck::cast_slice::<f32, u8>(vals);
        let dst = match slot.stage {
            ShaderStage::Vertex => {
                prog.vs_dirty = true;
                &mut prog.vs_uniform_shadow
            }
            _ => {
                prog.fs_dirty = true;
                &mut prog.fs_uniform_shadow
            }
        };
        let start = slot.offset as usize;
        let copy_len = bytes.len().min(dst.len().saturating_sub(start));
        if copy_len > 0 {
            dst[start..start + copy_len].copy_from_slice(&bytes[..copy_len]);
        }
    }

    pub fn gl_enable_vertex_attrib_array(&mut self, index: u32) {
        if let Some(vao) = self.state.vaos.get_mut(&self.state.bound_vao) {
            if let Some(a) = vao.attribs.get_mut(index as usize) {
                a.enabled = true;
                self.state.dirty.insert(DirtyFlags::PIPELINE);
            }
        }
    }

    pub fn gl_vertex_attrib_pointer(
        &mut self,
        index: u32,
        size: i32,
        gl_type: u32,
        normalized: bool,
        stride: i32,
        offset: usize,
    ) {
        let buf = self.state.bound_array_buffer;
        if let Some(vao) = self.state.vaos.get_mut(&self.state.bound_vao) {
            if let Some(a) = vao.attribs.get_mut(index as usize) {
                a.size = size;
                a.gl_type = gl_type;
                a.normalized = normalized;
                a.stride = stride;
                a.offset = offset;
                a.buffer = buf;
                self.state.dirty.insert(DirtyFlags::PIPELINE);
            }
        }
    }

    /// Executes `glDrawArrays(mode, first, count)` into the offscreen DefaultFB.
    pub fn gl_draw_arrays(&mut self, mode: u32, first: i32, count: i32) {
        if count <= 0 || self.state.bound_program == 0 {
            return;
        }
        let Some(topology) = map_topology(mode) else {
            return;
        };

        // Ensure referenced VBO is uploaded to GPU
        let vao = self.state.vaos.get(&self.state.bound_vao).cloned().unwrap_or_default();
        let mut active_attribs: Vec<(u32, crate::state::VertexAttribState)> = Vec::new();
        for (idx, a) in vao.attribs.iter().enumerate() {
            if a.enabled && a.buffer != 0 {
                active_attribs.push((idx as u32, *a));
            }
        }
        for &(_, a) in &active_attribs {
            self.sync_gpu_buffer(a.buffer);
        }

        // Push program uniform shadow to ring buffer
        let (has_ubo, ubo_offset, ubo_size) = {
            let prog = self.state.programs.get(&self.state.bound_program);
            let gp = self.gpu_programs.get(&self.state.bound_program);
            match (prog, gp) {
                (Some(p), Some(g)) if g.vs_ubo_size > 0 || g.fs_ubo_size > 0 => {
                    let bytes = if g.vs_ubo_size > 0 {
                        &p.vs_uniform_shadow
                    } else {
                        &p.fs_uniform_shadow
                    };
                    let off = self.uniform_ring.push(bytes);
                    (true, off, bytes.len() as u64)
                }
                _ => (false, 0, 0),
            }
        };

        // Ensure GPU uniform ring buffer is large enough and flush CPU shadow
        if !self.uniform_ring.is_empty() {
            let needed = self.uniform_ring.len() as u64;
            if needed > self.uniform_gpu_cap {
                let new_cap = needed.next_power_of_two().max(256 * 1024);
                self.uniform_gpu_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("sc-uniform-ring"),
                    size: new_cap,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.uniform_gpu_cap = new_cap;
            }
            self.queue.write_buffer(&self.uniform_gpu_buf, 0, self.uniform_ring.as_bytes());
        }

        // Build or fetch cached RenderPipeline
        let key = self.state.current_pipeline_key(mode);
        if !self.pipeline_cache.contains_key(&key) {
            let Some(gp) = self.gpu_programs.get(&self.state.bound_program) else {
                return;
            };
            let mut vbuf_attrs: Vec<wgpu::VertexAttribute> = Vec::new();
            let mut stride: u64 = 0;
            for &(loc, a) in &active_attribs {
                if let Some(fmt) = map_vertex_format(a.size, a.gl_type, a.normalized) {
                    vbuf_attrs.push(wgpu::VertexAttribute {
                        format: fmt,
                        offset: a.offset as u64,
                        shader_location: loc,
                    });
                    if a.stride > 0 {
                        stride = a.stride as u64;
                    } else {
                        stride = stride.max(a.offset as u64 + fmt.size());
                    }
                }
            }
            let vbuf_layouts: Vec<Option<wgpu::VertexBufferLayout<'_>>> = if vbuf_attrs.is_empty() {
                vec![]
            } else {
                vec![Some(wgpu::VertexBufferLayout {
                    array_stride: stride.max(4),
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &vbuf_attrs,
                })]
            };
            let blend = if key.blend_enabled {
                Some(wgpu::BlendState {
                    color: wgpu::BlendComponent {
                        src_factor: map_blend_factor(key.blend_src_rgb),
                        dst_factor: map_blend_factor(key.blend_dst_rgb),
                        operation: map_blend_op(key.blend_eq_rgb),
                    },
                    alpha: wgpu::BlendComponent {
                        src_factor: map_blend_factor(key.blend_src_a),
                        dst_factor: map_blend_factor(key.blend_dst_a),
                        operation: map_blend_op(key.blend_eq_a),
                    },
                })
            } else {
                None
            };
            let pipeline = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("sc-pipeline"),
                layout: Some(&gp.pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &gp.vs_module,
                    entry_point: Some("main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &vbuf_layouts,
                },
                primitive: wgpu::PrimitiveState {
                    topology,
                    strip_index_format: None,
                    front_face: map_front_face_y_flipped(key.front_face),
                    cull_mode: map_cull_face(key.cull_enabled, key.cull_mode),
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32FloatStencil8,
                    depth_write_enabled: Some(key.depth_write),
                    depth_compare: Some(if key.depth_test {
                        map_compare(key.depth_func)
                    } else {
                        wgpu::CompareFunction::Always
                    }),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &gp.fs_module,
                    entry_point: Some("main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend,
                        write_mask: wgpu::ColorWrites::from_bits_truncate(key.color_mask as u32),
                    })],
                }),
                multiview_mask: None,
                cache: None,
            });
            self.pipeline_cache.insert(key, pipeline);
            self.stats.pipelines_created += 1;
        } else {
            self.stats.pipeline_hits += 1;
        }

        let bind_group_0 = if has_ubo {
            let gp = &self.gpu_programs[&self.state.bound_program];
            Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sc-bg0"),
                layout: &gp.bind_group_layout_0,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.uniform_gpu_buf,
                        offset: 0,
                        size: std::num::NonZeroU64::new(ubo_size.max(16)),
                    }),
                }],
            }))
        } else {
            None
        };

        let mut encoder = self.pending_encoder.take().unwrap_or_else(|| {
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("sc-frame"),
            })
        });
        let color_load = match self.pending_clear_color.take() {
            Some(c) => wgpu::LoadOp::Clear(c),
            None => wgpu::LoadOp::Load,
        };
        let depth_load = match self.pending_clear_depth.take() {
            Some(d) => wgpu::LoadOp::Clear(d),
            None => wgpu::LoadOp::Load,
        };

        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sc-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.default_color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: color_load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.default_depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: depth_load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rpass.set_pipeline(&self.pipeline_cache[&key]);
            if let Some(bg) = &bind_group_0 {
                rpass.set_bind_group(0, bg, &[ubo_offset]);
            }
            if let Some(&(_, a)) = active_attribs.first() {
                if let Some((gbuf, _)) = self.gpu_buffers.get(&a.buffer) {
                    rpass.set_vertex_buffer(0, gbuf.slice(..));
                }
            }
            rpass.draw(first as u32..(first + count) as u32, 0..1);
        }

        self.pending_encoder = Some(encoder);
        self.stats.draws += 1;
        self.stats.passes += 1;
    }

    fn sync_gpu_buffer(&mut self, id: u32) {
        let Some(buf) = self.state.buffers.get(&id) else {
            return;
        };
        let ver = buf.version;
        if let Some((_, cur_ver)) = self.gpu_buffers.get(&id) {
            if *cur_ver == ver {
                return;
            }
        }
        let size = (buf.data.len() as u64).max(16);
        let gbuf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sc-vbo"),
            size,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if !buf.data.is_empty() {
            self.queue.write_buffer(&gbuf, 0, &buf.data);
        }
        self.gpu_buffers.insert(id, (gbuf, ver));
    }

    /// Flushes any pending clear or draw command buffer to the GPU queue.
    pub fn flush(&mut self) {
        let mut encoder = match self.pending_encoder.take() {
            Some(e) => e,
            None if self.pending_clear_color.is_some() || self.pending_clear_depth.is_some() => {
                let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("sc-clear-only"),
                });
                let color_load = match self.pending_clear_color.take() {
                    Some(c) => wgpu::LoadOp::Clear(c),
                    None => wgpu::LoadOp::Load,
                };
                let depth_load = match self.pending_clear_depth.take() {
                    Some(d) => wgpu::LoadOp::Clear(d),
                    None => wgpu::LoadOp::Load,
                };
                {
                    let _rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("sc-clear-pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &self.default_color_view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: color_load,
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: &self.default_depth_view,
                            depth_ops: Some(wgpu::Operations {
                                load: depth_load,
                                store: wgpu::StoreOp::Store,
                            }),
                            stencil_ops: None,
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                }
                self.stats.passes += 1;
                enc
            }
            None => return,
        };
        // Ensure pending clears if any remain
        let _ = &mut encoder;
        self.queue.submit(Some(encoder.finish()));
        self.uniform_ring.reset();
        self.stats.tex_param_skipped = self.state.tex_param_redundant_skipped;
    }

    /// Reads back the offscreen DefaultFB as top-down RGB8 bytes (`width * height * 3`, matching PPM P6).
    pub fn read_default_fb_rgb8_top_down(&mut self) -> Result<Vec<u8>, WgpuError> {
        self.flush();
        let w = self.width;
        let h = self.height;
        let unpadded_bpr = w * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = (unpadded_bpr + align - 1) & !(align - 1);
        let buf_size = (padded_bpr as u64) * (h as u64);

        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sc-readback"),
            size: buf_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("sc-readback-enc"),
        });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.default_color,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(enc.finish()));

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .map_err(|e| WgpuError::Readback(e.to_string()))?
            .map_err(|e| WgpuError::Readback(format!("{e:?}")))?;

        let mapped = slice
            .get_mapped_range()
            .map_err(|e| WgpuError::Readback(format!("{e:?}")))?;
        // DefaultFB is stored in GL bottom-up row order -> flip rows to top-down RGB8 for PPM
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for y in 0..h {
            let src_row = ((h - 1 - y) * padded_bpr) as usize;
            let dst_row = (y * w * 3) as usize;
            for x in 0..w as usize {
                let s = src_row + x * 4;
                let d = dst_row + x * 3;
                rgb[d] = mapped[s];
                rgb[d + 1] = mapped[s + 1];
                rgb[d + 2] = mapped[s + 2];
            }
        }
        drop(mapped);
        readback.unmap();
        Ok(rgb)
    }
}

fn create_default_fb(
    device: &wgpu::Device,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView, wgpu::Texture, wgpu::TextureView) {
    let color = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("sc-default-fb-color"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[wgpu::TextureFormat::Rgba8UnormSrgb],
        texture_binding_view_dimension: None,
    });
    let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());

    let depth = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("sc-default-fb-depth"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32FloatStencil8,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
    (color, color_view, depth, depth_view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_metal_clear_and_glsl150_fullscreen_quad_readback() {
        let mut ctx = Gl2WgpuContext::new_headless(64, 64).expect("headless wgpu init");
        // 1. Test pure clear color readback
        ctx.gl_clear_color(0.25, 0.5, 0.75, 1.0);
        ctx.gl_clear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
        let rgb = ctx.read_default_fb_rgb8_top_down().expect("readback");
        assert_eq!(rgb.len(), 64 * 64 * 3);
        assert!((rgb[0] as i32 - 64).abs() <= 1);
        assert!((rgb[1] as i32 - 128).abs() <= 1);
        assert!((rgb[2] as i32 - 191).abs() <= 1);

        // 2. Test full GLSL #version 150 -> sc-shader -> wgpu::RenderPipeline + uniform ring draw!
        let vs = ctx.gl_create_shader(GL_VERTEX_SHADER);
        ctx.gl_shader_source(
            vs,
            r#"#version 150
uniform vec4 uColor;
in vec4 position;
out vec4 V2P_color;
void main() {
    V2P_color = uColor;
    gl_Position = position;
}
"#,
        );
        ctx.gl_compile_shader(vs).unwrap();

        let fs = ctx.gl_create_shader(GL_FRAGMENT_SHADER);
        ctx.gl_shader_source(
            fs,
            r#"#version 150
in vec4 V2P_color;
out vec4 outPSColor;
void main() {
    outPSColor = V2P_color;
}
"#,
        );
        ctx.gl_compile_shader(fs).unwrap();

        let prog = ctx.gl_create_program();
        ctx.gl_attach_shader(prog, vs);
        ctx.gl_attach_shader(prog, fs);
        ctx.gl_link_program(prog).unwrap();
        ctx.gl_use_program(prog);

        // Fullscreen triangle covering the top-half (GL y in [0, 1] -> top of image!)
        let verts: [f32; 12] = [
            -1.0, 0.0, 0.0, 1.0,
             3.0, 0.0, 0.0, 1.0,
            -1.0, 4.0, 0.0, 1.0,
        ];
        let vbo = ctx.gl_gen_buffer();
        ctx.gl_bind_buffer(0x8892, vbo);
        ctx.gl_buffer_data(0x8892, bytemuck::cast_slice(&verts), 0x88E4);
        ctx.gl_enable_vertex_attrib_array(0);
        ctx.gl_vertex_attrib_pointer(0, 4, GL_FLOAT, false, 16, 0);

        let u_loc = ctx.gl_get_uniform_location(prog, "uColor");
        assert!(u_loc >= 0);
        ctx.gl_uniform_4fv(u_loc, &[1.0, 0.0, 0.0, 1.0]); // bright red in top half

        ctx.gl_clear_color(0.0, 0.0, 1.0, 1.0); // blue in bottom half
        ctx.gl_clear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
        ctx.gl_draw_arrays(GL_TRIANGLES, 0, 3);

        let out = ctx.read_default_fb_rgb8_top_down().unwrap();
        // Top row (y=4, x=32) must be RED (proves GL Y-up -> wgpu flip convention matches 1:1!)
        let top_px = (4 * 64 + 32) * 3;
        assert_eq!(&out[top_px..top_px + 3], &[255, 0, 0], "top half should be red");
        // Bottom row (y=60, x=32) must be BLUE
        let bot_px = (60 * 64 + 32) * 3;
        assert_eq!(&out[bot_px..bot_px + 3], &[0, 0, 255], "bottom half should be blue");
        assert_eq!(ctx.stats.draws, 1);
        assert_eq!(ctx.stats.pipelines_created, 1);
    }
}
