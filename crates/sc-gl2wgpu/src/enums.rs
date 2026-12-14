//! Pure OpenGL 3.2 Core enum constants and `wgpu` translation tables.

#![forbid(unsafe_code)]

use wgpu::{
    AddressMode, BlendFactor, BlendOperation, CompareFunction, Face, FilterMode, FrontFace,
    IndexFormat, MipmapFilterMode, PrimitiveTopology, StencilOperation, TextureFormat,
    VertexFormat,
};

// Primitive modes
pub const GL_POINTS: u32 = 0x0000;
pub const GL_LINES: u32 = 0x0001;
pub const GL_LINE_STRIP: u32 = 0x0003;
pub const GL_TRIANGLES: u32 = 0x0004;
pub const GL_TRIANGLE_STRIP: u32 = 0x0005;
pub const GL_TRIANGLE_FAN: u32 = 0x0006;

// Data types
pub const GL_BYTE: u32 = 0x1400;
pub const GL_UNSIGNED_BYTE: u32 = 0x1401;
pub const GL_SHORT: u32 = 0x1402;
pub const GL_UNSIGNED_SHORT: u32 = 0x1403;
pub const GL_INT: u32 = 0x1404;
pub const GL_UNSIGNED_INT: u32 = 0x1405;
pub const GL_FLOAT: u32 = 0x1406;
pub const GL_HALF_FLOAT: u32 = 0x140B;
pub const GL_UNSIGNED_INT_8_8_8_8_REV: u32 = 0x8367;

// Blend factors
pub const GL_ZERO: u32 = 0;
pub const GL_ONE: u32 = 1;
pub const GL_SRC_COLOR: u32 = 0x0300;
pub const GL_ONE_MINUS_SRC_COLOR: u32 = 0x0301;
pub const GL_SRC_ALPHA: u32 = 0x0302;
pub const GL_ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
pub const GL_DST_ALPHA: u32 = 0x0304;
pub const GL_ONE_MINUS_DST_ALPHA: u32 = 0x0305;
pub const GL_DST_COLOR: u32 = 0x0306;
pub const GL_ONE_MINUS_DST_COLOR: u32 = 0x0307;
pub const GL_SRC_ALPHA_SATURATE: u32 = 0x0308;
pub const GL_CONSTANT_COLOR: u32 = 0x8001;
pub const GL_ONE_MINUS_CONSTANT_COLOR: u32 = 0x8002;
pub const GL_CONSTANT_ALPHA: u32 = 0x8003;
pub const GL_ONE_MINUS_CONSTANT_ALPHA: u32 = 0x8004;

// Blend equations
pub const GL_FUNC_ADD: u32 = 0x8006;
pub const GL_MIN: u32 = 0x8007;
pub const GL_MAX: u32 = 0x8008;
pub const GL_FUNC_SUBTRACT: u32 = 0x800A;
pub const GL_FUNC_REVERSE_SUBTRACT: u32 = 0x800B;

// Compare functions
pub const GL_NEVER: u32 = 0x0200;
pub const GL_LESS: u32 = 0x0201;
pub const GL_EQUAL: u32 = 0x0202;
pub const GL_LEQUAL: u32 = 0x0203;
pub const GL_GREATER: u32 = 0x0204;
pub const GL_NOTEQUAL: u32 = 0x0205;
pub const GL_GEQUAL: u32 = 0x0206;
pub const GL_ALWAYS: u32 = 0x0207;

// Stencil ops
pub const GL_KEEP: u32 = 0x1E00;
pub const GL_REPLACE: u32 = 0x1E01;
pub const GL_INCR: u32 = 0x1E02;
pub const GL_DECR: u32 = 0x1E03;
pub const GL_INVERT: u32 = 0x150A;
pub const GL_INCR_WRAP: u32 = 0x8507;
pub const GL_DECR_WRAP: u32 = 0x8508;

// Cull / FrontFace
pub const GL_FRONT: u32 = 0x0404;
pub const GL_BACK: u32 = 0x0405;
pub const GL_CW: u32 = 0x0900;
pub const GL_CCW: u32 = 0x0901;

// Enable caps
pub const GL_CULL_FACE: u32 = 0x0B44;
pub const GL_DEPTH_TEST: u32 = 0x0B71;
pub const GL_STENCIL_TEST: u32 = 0x0B90;
pub const GL_BLEND: u32 = 0x0BE2;
pub const GL_SCISSOR_TEST: u32 = 0x0C11;
pub const GL_POLYGON_OFFSET_FILL: u32 = 0x8037;
pub const GL_FRAMEBUFFER_SRGB: u32 = 0x8DB9;

// Texture targets & filters & wrap
pub const GL_TEXTURE_2D: u32 = 0x0DE1;
pub const GL_TEXTURE_3D: u32 = 0x806F;
pub const GL_TEXTURE_CUBE_MAP: u32 = 0x8513;
pub const GL_NEAREST: u32 = 0x2600;
pub const GL_LINEAR: u32 = 0x2601;
pub const GL_NEAREST_MIPMAP_NEAREST: u32 = 0x2700;
pub const GL_LINEAR_MIPMAP_NEAREST: u32 = 0x2701;
pub const GL_NEAREST_MIPMAP_LINEAR: u32 = 0x2702;
pub const GL_LINEAR_MIPMAP_LINEAR: u32 = 0x2703;
pub const GL_REPEAT: u32 = 0x2901;
pub const GL_CLAMP_TO_EDGE: u32 = 0x812F;
pub const GL_CLAMP_TO_BORDER: u32 = 0x812D;
pub const GL_MIRRORED_REPEAT: u32 = 0x8370;

// Texture internal formats (SimCity retail set)
pub const GL_RGBA: u32 = 0x1908;
pub const GL_RGB: u32 = 0x1907;
pub const GL_BGRA: u32 = 0x80E1;
pub const GL_RGBA8: u32 = 0x8058;
pub const GL_SRGB8_ALPHA8: u32 = 0x8C43;
pub const GL_R8: u32 = 0x8229;
pub const GL_RG8: u32 = 0x822B;
pub const GL_R16F: u32 = 0x822D;
pub const GL_R32F: u32 = 0x822E;
pub const GL_RG16F: u32 = 0x822F;
pub const GL_RG32F: u32 = 0x8230;
pub const GL_RGBA16F: u32 = 0x881A;
pub const GL_RGBA32F: u32 = 0x8814;
pub const GL_DEPTH_COMPONENT16: u32 = 0x81A5;
pub const GL_DEPTH_COMPONENT24: u32 = 0x81A6;
pub const GL_DEPTH_COMPONENT32F: u32 = 0x8CAC;
pub const GL_DEPTH24_STENCIL8: u32 = 0x88F0;
pub const GL_DEPTH32F_STENCIL8: u32 = 0x8CAD;
pub const GL_COMPRESSED_RGBA_S3TC_DXT1_EXT: u32 = 0x83F1;
pub const GL_COMPRESSED_RGBA_S3TC_DXT3_EXT: u32 = 0x83F2;
pub const GL_COMPRESSED_RGBA_S3TC_DXT5_EXT: u32 = 0x83F3;
pub const GL_COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT: u32 = 0x8C4D;
pub const GL_COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT: u32 = 0x8C4E;
pub const GL_COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT: u32 = 0x8C4F;

// Shaders
pub const GL_FRAGMENT_SHADER: u32 = 0x8B30;
pub const GL_VERTEX_SHADER: u32 = 0x8B31;

// Clear bits
pub const GL_DEPTH_BUFFER_BIT: u32 = 0x0100;
pub const GL_STENCIL_BUFFER_BIT: u32 = 0x0400;
pub const GL_COLOR_BUFFER_BIT: u32 = 0x4000;

pub fn map_blend_factor(f: u32) -> BlendFactor {
    match f {
        GL_ZERO => BlendFactor::Zero,
        GL_ONE => BlendFactor::One,
        GL_SRC_COLOR => BlendFactor::Src,
        GL_ONE_MINUS_SRC_COLOR => BlendFactor::OneMinusSrc,
        GL_SRC_ALPHA => BlendFactor::SrcAlpha,
        GL_ONE_MINUS_SRC_ALPHA => BlendFactor::OneMinusSrcAlpha,
        GL_DST_ALPHA => BlendFactor::DstAlpha,
        GL_ONE_MINUS_DST_ALPHA => BlendFactor::OneMinusDstAlpha,
        GL_DST_COLOR => BlendFactor::Dst,
        GL_ONE_MINUS_DST_COLOR => BlendFactor::OneMinusDst,
        GL_SRC_ALPHA_SATURATE => BlendFactor::SrcAlphaSaturated,
        GL_CONSTANT_COLOR => BlendFactor::Constant,
        GL_ONE_MINUS_CONSTANT_COLOR => BlendFactor::OneMinusConstant,
        GL_CONSTANT_ALPHA => BlendFactor::Constant,
        GL_ONE_MINUS_CONSTANT_ALPHA => BlendFactor::OneMinusConstant,
        _ => BlendFactor::One,
    }
}

pub fn map_blend_op(op: u32) -> BlendOperation {
    match op {
        GL_FUNC_ADD => BlendOperation::Add,
        GL_FUNC_SUBTRACT => BlendOperation::Subtract,
        GL_FUNC_REVERSE_SUBTRACT => BlendOperation::ReverseSubtract,
        GL_MIN => BlendOperation::Min,
        GL_MAX => BlendOperation::Max,
        _ => BlendOperation::Add,
    }
}

pub fn map_compare(f: u32) -> CompareFunction {
    match f {
        GL_NEVER => CompareFunction::Never,
        GL_LESS => CompareFunction::Less,
        GL_EQUAL => CompareFunction::Equal,
        GL_LEQUAL => CompareFunction::LessEqual,
        GL_GREATER => CompareFunction::Greater,
        GL_NOTEQUAL => CompareFunction::NotEqual,
        GL_GEQUAL => CompareFunction::GreaterEqual,
        GL_ALWAYS => CompareFunction::Always,
        _ => CompareFunction::Less,
    }
}

pub fn map_stencil_op(op: u32) -> StencilOperation {
    match op {
        GL_ZERO => StencilOperation::Zero,
        GL_KEEP => StencilOperation::Keep,
        GL_REPLACE => StencilOperation::Replace,
        GL_INCR => StencilOperation::IncrementClamp,
        GL_DECR => StencilOperation::DecrementClamp,
        GL_INVERT => StencilOperation::Invert,
        GL_INCR_WRAP => StencilOperation::IncrementWrap,
        GL_DECR_WRAP => StencilOperation::DecrementWrap,
        _ => StencilOperation::Keep,
    }
}

pub fn map_cull_face(enabled: bool, mode: u32) -> Option<Face> {
    if !enabled {
        return None;
    }
    match mode {
        GL_FRONT => Some(Face::Front),
        GL_BACK => Some(Face::Back),
        _ => None,
    }
}

/// Because every vertex shader negates `gl_Position.y` to preserve GL row order in wgpu memory,
/// winding order is inverted (`GL_CCW` -> `FrontFace::Cw`, `GL_CW` -> `FrontFace::Ccw`).
pub fn map_front_face_y_flipped(mode: u32) -> FrontFace {
    match mode {
        GL_CW => FrontFace::Ccw,
        _ => FrontFace::Cw,
    }
}

pub fn map_topology(mode: u32) -> Option<PrimitiveTopology> {
    match mode {
        GL_POINTS => Some(PrimitiveTopology::PointList),
        GL_LINES => Some(PrimitiveTopology::LineList),
        GL_LINE_STRIP => Some(PrimitiveTopology::LineStrip),
        GL_TRIANGLES => Some(PrimitiveTopology::TriangleList),
        GL_TRIANGLE_STRIP => Some(PrimitiveTopology::TriangleStrip),
        // GL_TRIANGLE_FAN is expanded to TriangleList indices on the CPU before submission
        GL_TRIANGLE_FAN => Some(PrimitiveTopology::TriangleList),
        _ => None,
    }
}

pub fn map_index_format(gl_type: u32) -> Option<IndexFormat> {
    match gl_type {
        GL_UNSIGNED_SHORT => Some(IndexFormat::Uint16),
        GL_UNSIGNED_INT => Some(IndexFormat::Uint32),
        _ => None,
    }
}

pub fn map_address_mode(wrap: u32) -> AddressMode {
    match wrap {
        GL_CLAMP_TO_EDGE => AddressMode::ClampToEdge,
        GL_CLAMP_TO_BORDER => AddressMode::ClampToBorder,
        GL_MIRRORED_REPEAT => AddressMode::MirrorRepeat,
        _ => AddressMode::Repeat,
    }
}

pub fn map_min_filter(f: u32) -> (FilterMode, MipmapFilterMode) {
    match f {
        GL_NEAREST => (FilterMode::Nearest, MipmapFilterMode::Nearest),
        GL_LINEAR => (FilterMode::Linear, MipmapFilterMode::Nearest),
        GL_NEAREST_MIPMAP_NEAREST => (FilterMode::Nearest, MipmapFilterMode::Nearest),
        GL_LINEAR_MIPMAP_NEAREST => (FilterMode::Linear, MipmapFilterMode::Nearest),
        GL_NEAREST_MIPMAP_LINEAR => (FilterMode::Nearest, MipmapFilterMode::Linear),
        GL_LINEAR_MIPMAP_LINEAR => (FilterMode::Linear, MipmapFilterMode::Linear),
        _ => (FilterMode::Linear, MipmapFilterMode::Linear),
    }
}

pub fn map_mag_filter(f: u32) -> FilterMode {
    match f {
        GL_NEAREST => FilterMode::Nearest,
        _ => FilterMode::Linear,
    }
}

/// Maps a GL internal format to a `(wgpu::TextureFormat, optional_linear_or_srgb_view_twin)`.
pub fn map_texture_format(internal_format: u32) -> (TextureFormat, Option<TextureFormat>) {
    match internal_format {
        GL_RGBA | GL_RGBA8 | GL_RGB => (TextureFormat::Rgba8Unorm, Some(TextureFormat::Rgba8UnormSrgb)),
        GL_SRGB8_ALPHA8 => (TextureFormat::Rgba8UnormSrgb, Some(TextureFormat::Rgba8Unorm)),
        GL_R8 => (TextureFormat::R8Unorm, None),
        GL_RG8 => (TextureFormat::Rg8Unorm, None),
        GL_R16F => (TextureFormat::R16Float, None),
        GL_R32F => (TextureFormat::R32Float, None),
        GL_RG16F => (TextureFormat::Rg16Float, None),
        GL_RG32F => (TextureFormat::Rg32Float, None),
        GL_RGBA16F => (TextureFormat::Rgba16Float, None),
        GL_RGBA32F => (TextureFormat::Rgba32Float, None),
        GL_DEPTH_COMPONENT16 | GL_DEPTH_COMPONENT24 | GL_DEPTH_COMPONENT32F => {
            (TextureFormat::Depth32Float, None)
        }
        GL_DEPTH24_STENCIL8 | GL_DEPTH32F_STENCIL8 => (TextureFormat::Depth32FloatStencil8, None),
        GL_COMPRESSED_RGBA_S3TC_DXT1_EXT => (TextureFormat::Bc1RgbaUnorm, Some(TextureFormat::Bc1RgbaUnormSrgb)),
        GL_COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT => (TextureFormat::Bc1RgbaUnormSrgb, Some(TextureFormat::Bc1RgbaUnorm)),
        GL_COMPRESSED_RGBA_S3TC_DXT3_EXT => (TextureFormat::Bc2RgbaUnorm, Some(TextureFormat::Bc2RgbaUnormSrgb)),
        GL_COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT => (TextureFormat::Bc2RgbaUnormSrgb, Some(TextureFormat::Bc2RgbaUnorm)),
        GL_COMPRESSED_RGBA_S3TC_DXT5_EXT => (TextureFormat::Bc3RgbaUnorm, Some(TextureFormat::Bc3RgbaUnormSrgb)),
        GL_COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT => (TextureFormat::Bc3RgbaUnormSrgb, Some(TextureFormat::Bc3RgbaUnorm)),
        _ => (TextureFormat::Rgba8Unorm, Some(TextureFormat::Rgba8UnormSrgb)),
    }
}

/// Maps standard `glVertexAttribPointer(size, type, normalized)` to `wgpu::VertexFormat`.
/// Note: `size == GL_BGRA` (0x80E1) with `GL_UNSIGNED_BYTE` normalized maps to `Unorm8x4Bgra`.
pub fn map_vertex_format(size: i32, gl_type: u32, normalized: bool) -> Option<VertexFormat> {
    if size as u32 == GL_BGRA && gl_type == GL_UNSIGNED_BYTE && normalized {
        return Some(VertexFormat::Unorm8x4Bgra);
    }
    match (gl_type, size, normalized) {
        (GL_FLOAT, 1, _) => Some(VertexFormat::Float32),
        (GL_FLOAT, 2, _) => Some(VertexFormat::Float32x2),
        (GL_FLOAT, 3, _) => Some(VertexFormat::Float32x3),
        (GL_FLOAT, 4, _) => Some(VertexFormat::Float32x4),
        (GL_HALF_FLOAT, 2, _) => Some(VertexFormat::Float16x2),
        (GL_HALF_FLOAT, 4, _) => Some(VertexFormat::Float16x4),
        (GL_UNSIGNED_BYTE, 2, true) => Some(VertexFormat::Unorm8x2),
        (GL_UNSIGNED_BYTE, 4, true) => Some(VertexFormat::Unorm8x4),
        (GL_UNSIGNED_BYTE, 2, false) => Some(VertexFormat::Uint8x2),
        (GL_UNSIGNED_BYTE, 4, false) => Some(VertexFormat::Uint8x4),
        (GL_BYTE, 2, true) => Some(VertexFormat::Snorm8x2),
        (GL_BYTE, 4, true) => Some(VertexFormat::Snorm8x4),
        (GL_SHORT, 2, true) => Some(VertexFormat::Snorm16x2),
        (GL_SHORT, 4, true) => Some(VertexFormat::Snorm16x4),
        (GL_SHORT, 2, false) => Some(VertexFormat::Sint16x2),
        (GL_SHORT, 4, false) => Some(VertexFormat::Sint16x4),
        (GL_UNSIGNED_SHORT, 2, true) => Some(VertexFormat::Unorm16x2),
        (GL_UNSIGNED_SHORT, 4, true) => Some(VertexFormat::Unorm16x4),
        (GL_UNSIGNED_SHORT, 2, false) => Some(VertexFormat::Uint16x2),
        (GL_UNSIGNED_SHORT, 4, false) => Some(VertexFormat::Uint16x4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_core_enums_consistently() {
        assert_eq!(map_blend_factor(GL_SRC_ALPHA), BlendFactor::SrcAlpha);
        assert_eq!(map_blend_factor(GL_ONE_MINUS_SRC_ALPHA), BlendFactor::OneMinusSrcAlpha);
        assert_eq!(map_blend_op(GL_FUNC_ADD), BlendOperation::Add);
        assert_eq!(map_compare(GL_LEQUAL), CompareFunction::LessEqual);
        assert_eq!(map_stencil_op(GL_INCR_WRAP), StencilOperation::IncrementWrap);
        assert_eq!(map_front_face_y_flipped(GL_CCW), FrontFace::Cw);
        assert_eq!(map_front_face_y_flipped(GL_CW), FrontFace::Ccw);
        assert_eq!(
            map_texture_format(GL_COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT),
            (TextureFormat::Bc3RgbaUnormSrgb, Some(TextureFormat::Bc3RgbaUnorm))
        );
        assert_eq!(
            map_vertex_format(GL_BGRA as i32, GL_UNSIGNED_BYTE, true),
            Some(VertexFormat::Unorm8x4Bgra)
        );
    }
}
