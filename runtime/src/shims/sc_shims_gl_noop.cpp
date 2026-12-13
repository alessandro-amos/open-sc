// sc_shims_gl_noop.cpp — os 337 imports de OpenGL.framework do SimCitysub (gl* e CGL*) em modo
// headless (Fase 3, etapa 4/6; D8/D9).
//
// Não há GPU: cada função mantém só o estado necessário para o motor seguir o caminho "tudo certo":
//   - geradores de ID monotônicos por tipo de objeto (>= 1, thread-safe, zerados por sc_gl_noop_reset
//     para o determinismo de D9 — oráculo e runtime veem a mesma sequência);
//   - compilação/link/validação sempre OK, logs vazios, locations >= 0 estáveis por nome;
//   - buffers com armazenamento real (glBufferData/glBufferSubData/glMapBuffer*/glGetBufferSubData),
//     de modo que glMapBuffer* devolve sempre um ponteiro gravável;
//   - glGet* com limites coerentes de OpenGL 3.3 Core e os bindings/estados rastreados; consulta
//     desconhecida grava 0;
//   - CGL*: handles não nulos e kCGLNoError.
// O resto (draw, bind sem consulta, estado fixo, uniforms sem leitura) é no-op que só emula o `ret`.
//
// Os tipos GL são escalares de 32 bits (GLenum/GLuint/GLint/GLsizei/GLboolean promovido), ponteiros
// e GLintptr/GLsizeiptr de 64 bits; floats/doubles chegam em xmm (SysV). Nenhum header do OpenGL é
// incluído: o mesmo fonte compila em arm64/x86_64 e fora do macOS.
#include <algorithm>
#include <array>
#include <atomic>
#include <cstring>
#include <map>
#include <memory>
#include <mutex>
#include <set>
#include <string>
#include <unordered_map>
#include <vector>

#include "sc_shims_common.h"

namespace sc_shim {
namespace {

/* ---- constantes GL / CGL ------------------------------------------------------------------------ */

constexpr uint32_t GL_NO_ERROR = 0;
constexpr uint32_t GL_TRUE = 1;
constexpr uint32_t GL_FALSE = 0;
constexpr uint32_t GL_VENDOR = 0x1F00, GL_RENDERER = 0x1F01, GL_VERSION = 0x1F02, GL_EXTENSIONS = 0x1F03;
constexpr uint32_t GL_SHADING_LANGUAGE_VERSION = 0x8B8C;
constexpr uint32_t GL_FRAMEBUFFER_COMPLETE = 0x8CD5;
constexpr uint32_t GL_COMPILE_STATUS = 0x8B81, GL_LINK_STATUS = 0x8B82, GL_VALIDATE_STATUS = 0x8B83;
constexpr uint32_t GL_INFO_LOG_LENGTH = 0x8B84, GL_ATTACHED_SHADERS = 0x8B85, GL_SHADER_SOURCE_LENGTH = 0x8B88;
constexpr uint32_t GL_SHADER_TYPE = 0x8B4F, GL_DELETE_STATUS = 0x8B80;
constexpr uint32_t GL_BUFFER_SIZE = 0x8764, GL_BUFFER_USAGE = 0x8765, GL_BUFFER_ACCESS = 0x88BB, GL_BUFFER_MAPPED = 0x88BC;
constexpr uint32_t GL_BUFFER_MAP_POINTER = 0x88BD, GL_BUFFER_ACCESS_FLAGS = 0x911F, GL_BUFFER_MAP_LENGTH = 0x9120;
constexpr uint32_t GL_BUFFER_MAP_OFFSET = 0x9121, GL_READ_WRITE = 0x88BA, GL_STATIC_DRAW = 0x88E4;
constexpr uint32_t GL_ALREADY_SIGNALED = 0x911A, GL_OBJECT_TYPE = 0x9112, GL_SYNC_CONDITION = 0x9113;
constexpr uint32_t GL_SYNC_STATUS = 0x9114, GL_SYNC_FLAGS = 0x9115, GL_SYNC_FENCE = 0x9116;
constexpr uint32_t GL_SYNC_GPU_COMMANDS_COMPLETE = 0x9117, GL_SIGNALED = 0x9119;
constexpr uint32_t GL_QUERY_COUNTER_BITS = 0x8864, GL_QUERY_RESULT_AVAILABLE = 0x8867;
constexpr uint32_t GL_RENDERBUFFER_WIDTH = 0x8D42, GL_RENDERBUFFER_HEIGHT = 0x8D43, GL_RENDERBUFFER_INTERNAL_FORMAT = 0x8D44;
constexpr uint32_t GL_RENDERBUFFER_SAMPLES = 0x8CAB;
constexpr uint32_t GL_TEXTURE_WIDTH = 0x1000, GL_TEXTURE_HEIGHT = 0x1001, GL_TEXTURE_INTERNAL_FORMAT = 0x1003;
constexpr uint32_t GL_TEXTURE_DEPTH = 0x8071, GL_TEXTURE_COMPRESSED_IMAGE_SIZE = 0x86A0, GL_TEXTURE_COMPRESSED = 0x86A1;
constexpr uint32_t GL_TEXTURE_SAMPLES = 0x9106;
constexpr uint32_t GL_CURRENT_VERTEX_ATTRIB = 0x8626, GL_VERTEX_ATTRIB_ARRAY_ENABLED = 0x8622;
constexpr uint32_t GL_VERTEX_ATTRIB_ARRAY_SIZE = 0x8623, GL_VERTEX_ATTRIB_ARRAY_STRIDE = 0x8624;
constexpr uint32_t GL_VERTEX_ATTRIB_ARRAY_TYPE = 0x8625, GL_VERTEX_ATTRIB_ARRAY_NORMALIZED = 0x886A;
constexpr uint32_t GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING = 0x889F, GL_VERTEX_ATTRIB_ARRAY_INTEGER = 0x88FD;
constexpr uint32_t GL_VERTEX_ATTRIB_ARRAY_DIVISOR = 0x88FE, GL_VERTEX_ATTRIB_ARRAY_POINTER = 0x8645;
constexpr uint32_t GL_FLOAT = 0x1406, GL_FLOAT_VEC4 = 0x8B52;
constexpr uint32_t GL_TEXTURE0 = 0x84C0;
constexpr uint32_t GL_ARRAY_BUFFER = 0x8892, GL_ELEMENT_ARRAY_BUFFER = 0x8893;
constexpr uint32_t GL_FRAMEBUFFER = 0x8D40, GL_READ_FRAMEBUFFER = 0x8CA8, GL_DRAW_FRAMEBUFFER = 0x8CA9;
constexpr uint32_t GL_TEXTURE_2D = 0x0DE1, GL_TEXTURE_CUBE_MAP = 0x8513, GL_TEXTURE_CUBE_MAP_POSITIVE_X = 0x8515;
constexpr uint32_t GL_TEXTURE_CUBE_MAP_NEGATIVE_Z = 0x851A;
constexpr uint32_t GL_DITHER = 0x0BD0, GL_MULTISAMPLE = 0x809D;
constexpr uint32_t GL_UNPACK_ALIGNMENT = 0x0CF5, GL_PACK_ALIGNMENT = 0x0D05;
constexpr uint32_t GL_NUM_COMPRESSED_TEXTURE_FORMATS = 0x86A2, GL_COMPRESSED_TEXTURE_FORMATS = 0x86A3;

/* CGLRendererProperty / CGLContextParameter usados pelo motor (valores do SDK). */
constexpr uint32_t kCGLRPOffScreen = 53, kCGLRPFullScreen = 54, kCGLRPRendererID = 70, kCGLRPAccelerated = 73;
constexpr uint32_t kCGLRPRobust = 75, kCGLRPBackingStore = 76, kCGLRPMPSafe = 78, kCGLRPWindow = 80;
constexpr uint32_t kCGLRPMultiScreen = 81, kCGLRPCompliant = 83, kCGLRPDisplayMask = 84;
constexpr uint32_t kCGLRPMaxSampleBuffers = 108, kCGLRPMaxSamples = 109;
constexpr uint32_t kCGLRPVideoMemory = 120, kCGLRPTextureMemory = 121, kCGLRPGPUVertProcCapable = 122;
constexpr uint32_t kCGLRPGPUFragProcCapable = 123, kCGLRPRendererCount = 128, kCGLRPOnline = 129;
constexpr uint32_t kCGLRPVideoMemoryMegabytes = 131, kCGLRPTextureMemoryMegabytes = 132, kCGLRPMajorGLVersion = 133;
constexpr uint32_t kCGLCPSwapInterval = 222, kCGLCPSurfaceOpacity = 236, kCGLCPSurfaceBackingSize = 304;
constexpr uint32_t kCGLCPHasDrawable = 314, kCGLCPCurrentRendererID = 309, kCGLCPGPUVertexProcessing = 310;
constexpr uint32_t kCGLCPGPUFragmentProcessing = 311;
constexpr int32_t kCGLNoError = 0;

constexpr uint32_t kVirtualWidth = 1280, kVirtualHeight = 720;
constexpr uint32_t kRendererID = 0x00024600; /* id estável de "renderer virtual" */
constexpr uint64_t kVramMB = 1024;

/* ---- strings ------------------------------------------------------------------------------------ */

constexpr const char *kVendor = "SC Headless";
constexpr const char *kRenderer = "SC Headless OpenGL";
constexpr const char *kVersion = "3.3 Core Profile";
constexpr const char *kGlslVersion = "3.30";
constexpr const char *kExtensionList[] = {
    "GL_ARB_vertex_buffer_object", "GL_EXT_framebuffer_object",     "GL_ARB_shader_objects",
    "GL_ARB_vertex_shader",        "GL_ARB_fragment_shader",        "GL_ARB_texture_compression",
    "GL_EXT_texture_compression_s3tc", "GL_APPLE_vertex_array_object", "GL_ARB_half_float_pixel",
    "GL_ARB_texture_float",
};
constexpr uint32_t kNumExtensions = sizeof(kExtensionList) / sizeof(kExtensionList[0]);

const std::string &extensions_joined() {
    static const std::string s = [] {
        std::string r;
        for (const char *e : kExtensionList) {
            if (!r.empty()) r += ' ';
            r += e;
        }
        return r;
    }();
    return s;
}

/* ---- consultas glGet* de valor fixo ------------------------------------------------------------- */

struct FixedQuery {
    uint32_t pname;
    uint32_t count;
    double v[4];
};

constexpr FixedQuery kFixed[] = {
    {0x0D33, 1, {4096}},                       // GL_MAX_TEXTURE_SIZE
    {0x8073, 1, {512}},                        // GL_MAX_3D_TEXTURE_SIZE
    {0x851C, 1, {4096}},                       // GL_MAX_CUBE_MAP_TEXTURE_SIZE
    {0x84F8, 1, {4096}},                       // GL_MAX_RECTANGLE_TEXTURE_SIZE
    {0x88FF, 1, {2048}},                       // GL_MAX_ARRAY_TEXTURE_LAYERS
    {0x8872, 1, {16}},                         // GL_MAX_TEXTURE_IMAGE_UNITS
    {0x8B4C, 1, {16}},                         // GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS
    {0x8C29, 1, {16}},                         // GL_MAX_GEOMETRY_TEXTURE_IMAGE_UNITS
    {0x8B4D, 1, {48}},                         // GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS
    {0x8871, 1, {8}},                          // GL_MAX_TEXTURE_COORDS
    {0x8869, 1, {16}},                         // GL_MAX_VERTEX_ATTRIBS
    {0x8824, 1, {8}},                          // GL_MAX_DRAW_BUFFERS
    {0x8CDF, 1, {8}},                          // GL_MAX_COLOR_ATTACHMENTS
    {0x84E8, 1, {4096}},                       // GL_MAX_RENDERBUFFER_SIZE
    {0x0D3A, 2, {4096, 4096}},                 // GL_MAX_VIEWPORT_DIMS
    {0x8D57, 1, {8}},                          // GL_MAX_SAMPLES
    {0x910E, 1, {8}},                          // GL_MAX_COLOR_TEXTURE_SAMPLES
    {0x910F, 1, {8}},                          // GL_MAX_DEPTH_TEXTURE_SAMPLES
    {0x9110, 1, {8}},                          // GL_MAX_INTEGER_SAMPLES
    {0x8E59, 1, {1}},                          // GL_MAX_SAMPLE_MASK_WORDS
    {0x84FD, 1, {16}},                         // GL_MAX_TEXTURE_LOD_BIAS
    {0x84FF, 1, {16}},                         // GL_MAX_TEXTURE_MAX_ANISOTROPY_EXT
    {0x80E8, 1, {1048575}},                    // GL_MAX_ELEMENTS_VERTICES
    {0x80E9, 1, {150000}},                     // GL_MAX_ELEMENTS_INDICES
    {0x8B4A, 1, {4096}},                       // GL_MAX_VERTEX_UNIFORM_COMPONENTS
    {0x8B49, 1, {4096}},                       // GL_MAX_FRAGMENT_UNIFORM_COMPONENTS
    {0x8DDF, 1, {4096}},                       // GL_MAX_GEOMETRY_UNIFORM_COMPONENTS
    {0x8DFB, 1, {1024}},                       // GL_MAX_VERTEX_UNIFORM_VECTORS
    {0x8DFD, 1, {1024}},                       // GL_MAX_FRAGMENT_UNIFORM_VECTORS
    {0x8B4B, 1, {64}},                         // GL_MAX_VARYING_COMPONENTS
    {0x8DFC, 1, {16}},                         // GL_MAX_VARYING_VECTORS
    {0x9122, 1, {64}},                         // GL_MAX_VERTEX_OUTPUT_COMPONENTS
    {0x9125, 1, {128}},                        // GL_MAX_FRAGMENT_INPUT_COMPONENTS
    {0x8DE0, 1, {256}},                        // GL_MAX_GEOMETRY_OUTPUT_VERTICES
    {0x8DE1, 1, {1024}},                       // GL_MAX_GEOMETRY_TOTAL_OUTPUT_COMPONENTS
    {0x8A30, 1, {65536}},                      // GL_MAX_UNIFORM_BLOCK_SIZE
    {0x8A2F, 1, {36}},                         // GL_MAX_UNIFORM_BUFFER_BINDINGS
    {0x8A2B, 1, {12}},                         // GL_MAX_VERTEX_UNIFORM_BLOCKS
    {0x8A2C, 1, {12}},                         // GL_MAX_GEOMETRY_UNIFORM_BLOCKS
    {0x8A2D, 1, {12}},                         // GL_MAX_FRAGMENT_UNIFORM_BLOCKS
    {0x8A2E, 1, {36}},                         // GL_MAX_COMBINED_UNIFORM_BLOCKS
    {0x8A34, 1, {256}},                        // GL_UNIFORM_BUFFER_OFFSET_ALIGNMENT
    {0x8C2B, 1, {134217728}},                  // GL_MAX_TEXTURE_BUFFER_SIZE
    {0x0D32, 1, {8}},                          // GL_MAX_CLIP_DISTANCES
    {0x8C8A, 1, {64}},                         // GL_MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS
    {0x8C8B, 1, {4}},                          // GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS
    {0x8C80, 1, {4}},                          // GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS
    {0x8904, 1, {-8}},                         // GL_MIN_PROGRAM_TEXEL_OFFSET
    {0x8905, 1, {7}},                          // GL_MAX_PROGRAM_TEXEL_OFFSET
    {0x9111, 1, {0}},                          // GL_MAX_SERVER_WAIT_TIMEOUT
    {0x821B, 1, {3}},                          // GL_MAJOR_VERSION
    {0x821C, 1, {3}},                          // GL_MINOR_VERSION
    {0x821D, 1, {kNumExtensions}},             // GL_NUM_EXTENSIONS
    {0x9126, 1, {1}},                          // GL_CONTEXT_PROFILE_MASK = CORE
    {0x821E, 1, {0}},                          // GL_CONTEXT_FLAGS
    {0x846E, 2, {1, 1}},                       // GL_ALIASED_LINE_WIDTH_RANGE
    {0x0B22, 2, {1, 1}},                       // GL_SMOOTH_LINE_WIDTH_RANGE
    {0x0B12, 2, {1, 63}},                      // GL_POINT_SIZE_RANGE
    {0x0D50, 1, {4}},                          // GL_SUBPIXEL_BITS
    {0x0D52, 1, {8}},                          // GL_RED_BITS
    {0x0D53, 1, {8}},                          // GL_GREEN_BITS
    {0x0D54, 1, {8}},                          // GL_BLUE_BITS
    {0x0D55, 1, {8}},                          // GL_ALPHA_BITS
    {0x0D56, 1, {24}},                         // GL_DEPTH_BITS
    {0x0D57, 1, {8}},                          // GL_STENCIL_BITS
    {0x0C32, 1, {1}},                          // GL_DOUBLEBUFFER
    {0x80A8, 1, {0}},                          // GL_SAMPLE_BUFFERS
    {0x80A9, 1, {0}},                          // GL_SAMPLES
    {GL_NUM_COMPRESSED_TEXTURE_FORMATS, 1, {4}},
    {GL_COMPRESSED_TEXTURE_FORMATS, 4, {0x83F0, 0x83F1, 0x83F2, 0x83F3}}, // S3TC DXT1/DXT1A/DXT3/DXT5
    {0x8B8B, 1, {0x1102}},                     // GL_FRAGMENT_SHADER_DERIVATIVE_HINT = GL_DONT_CARE
};

const FixedQuery *find_fixed(uint32_t pname) {
    for (const FixedQuery &q : kFixed)
        if (q.pname == pname) return &q;
    return nullptr;
}

/* ---- estado ------------------------------------------------------------------------------------- */

enum Kind : unsigned { K_TEXTURE, K_BUFFER, K_FRAMEBUFFER, K_RENDERBUFFER, K_VAO, K_QUERY, K_SHADER_PROGRAM, K_FENCE, K_SYNC, K_COUNT };

struct Buffer {
    std::vector<uint8_t> data;
    uint32_t usage = GL_STATIC_DRAW;
    bool mapped = false;
    uint64_t map_offset = 0, map_length = 0;
    uint32_t map_access = 0;
};

struct ShaderObj {
    bool is_program = false;
    uint32_t type = 0;
    std::string source;
    std::vector<uint32_t> attached;
    std::map<std::string, int32_t> attrib_bindings;
};

struct TexLevel {
    int32_t w = 0, h = 0, d = 0;
    uint32_t internal_format = 0;
    int32_t compressed_size = 0;
    int32_t samples = 0;
};

struct Texture {
    uint32_t target = 0;
    std::map<uint32_t, TexLevel> levels;                 // chave = (face << 16) | level
    std::map<uint32_t, std::array<double, 4>> params;    // glTexParameter*
};

struct Renderbuffer {
    int32_t w = 0, h = 0, samples = 0;
    uint32_t internal_format = 0;
};

struct VertexAttrib {
    bool enabled = false;
    int32_t size = 4, stride = 0;
    uint32_t type = GL_FLOAT;
    bool normalized = false, integer = false;
    uint32_t buffer = 0, divisor = 0;
    uint64_t pointer = 0;
    std::array<double, 4> current{0, 0, 0, 1};
};

struct GlState {
    std::mutex mu;
    std::array<uint32_t, K_COUNT> next{};
    std::array<std::set<uint32_t>, K_COUNT> live;
    std::unordered_map<uint32_t, std::unique_ptr<Buffer>> buffers;
    std::unordered_map<uint32_t, ShaderObj> shaders;
    std::unordered_map<uint32_t, Texture> textures;
    std::unordered_map<uint32_t, Renderbuffer> renderbuffers;
    std::map<uint32_t, uint32_t> buffer_binding;                         // target → buffer
    std::map<std::pair<uint32_t, uint32_t>, uint32_t> texture_binding;   // (unit, target) → textura
    std::map<std::string, int32_t> uniform_names, attrib_names, block_names;
    std::map<std::pair<uint32_t, int32_t>, std::vector<uint32_t>> uniform_values; // (programa, location)
    std::map<uint32_t, bool> enabled;                                    // glEnable/glDisable
    std::set<std::pair<uint32_t, uint32_t>> enabled_indexed;             // glEnablei
    std::array<VertexAttrib, 16> attribs;
    std::map<uint32_t, int32_t> pixel_store;
    std::array<int32_t, 4> viewport{0, 0, static_cast<int32_t>(kVirtualWidth), static_cast<int32_t>(kVirtualHeight)};
    std::array<int32_t, 4> scissor{0, 0, static_cast<int32_t>(kVirtualWidth), static_cast<int32_t>(kVirtualHeight)};
    uint32_t program = 0, draw_fbo = 0, read_fbo = 0, renderbuffer = 0, vao = 0, active_texture = GL_TEXTURE0;
    std::vector<uint8_t> scratch; // glMapBuffer* sem buffer ligado (nunca devolve nullptr)

    void reset() {
        next.fill(0);
        for (auto &s : live) s.clear();
        buffers.clear();
        shaders.clear();
        textures.clear();
        renderbuffers.clear();
        buffer_binding.clear();
        texture_binding.clear();
        uniform_names.clear();
        attrib_names.clear();
        block_names.clear();
        uniform_values.clear();
        enabled.clear();
        enabled_indexed.clear();
        attribs = {};
        pixel_store.clear();
        viewport = {0, 0, static_cast<int32_t>(kVirtualWidth), static_cast<int32_t>(kVirtualHeight)};
        scissor = viewport;
        program = draw_fbo = read_fbo = renderbuffer = vao = 0;
        active_texture = GL_TEXTURE0;
        scratch.clear();
        scratch.shrink_to_fit();
    }
    uint32_t gen(Kind k) {
        uint32_t id = ++next[k];
        if (id == 0) id = ++next[k]; // nunca 0 (2^32 gerações)
        live[k].insert(id);
        return id;
    }
    bool is_live(Kind k, uint32_t id) const { return id != 0 && live[k].count(id) != 0; }
    Buffer *bound_buffer(uint32_t target) {
        auto it = buffer_binding.find(target);
        if (it == buffer_binding.end() || it->second == 0) return nullptr;
        auto b = buffers.find(it->second);
        return b == buffers.end() ? nullptr : b->second.get();
    }
    Buffer &buffer_obj(uint32_t id) {
        std::unique_ptr<Buffer> &b = buffers[id];
        if (!b) b = std::make_unique<Buffer>();
        return *b;
    }
    uint32_t bound_texture(uint32_t target) {
        // faces do cubemap consultam/alteram a textura ligada em GL_TEXTURE_CUBE_MAP
        if (target >= GL_TEXTURE_CUBE_MAP_POSITIVE_X && target <= GL_TEXTURE_CUBE_MAP_NEGATIVE_Z) target = GL_TEXTURE_CUBE_MAP;
        auto it = texture_binding.find({active_texture, target});
        return it == texture_binding.end() ? 0 : it->second;
    }
    Texture *bound_texture_obj(uint32_t target) {
        const uint32_t id = bound_texture(target);
        if (!id) return nullptr;
        return &textures[id];
    }
    bool is_enabled(uint32_t cap) const {
        auto it = enabled.find(cap);
        if (it != enabled.end()) return it->second;
        return cap == GL_DITHER || cap == GL_MULTISAMPLE; // ligados por padrão
    }
};

GlState &S() {
    static GlState *s = new GlState(); // nunca destruído (threads guest podem chamar GL no exit)
    return *s;
}

using Lock = std::lock_guard<std::mutex>;

/* ---- utilidades --------------------------------------------------------------------------------- */

inline void ret_u32(CpuCtx *ctx, uint32_t v) {
    ctx->rax = v;
    ret(ctx);
}
inline void ret_ptr(CpuCtx *ctx, uint64_t p) {
    ctx->rax = p;
    ret(ctx);
}

/* GLsizei n + GLuint* — lista de IDs. */
template <class F>
void for_ids(int32_t n, uint64_t ids, F &&f) {
    if (n <= 0 || !ids) return;
    for (int32_t i = 0; i < n; ++i) f(load<uint32_t>(ids + 4u * static_cast<uint32_t>(i)));
}

void gen_ids(CpuCtx *ctx, Kind k) {
    const int32_t n = i32(a0(ctx));
    const uint64_t ids = a1(ctx);
    if (n > 0 && ids) {
        Lock g(S().mu);
        for (int32_t i = 0; i < n; ++i) store<uint32_t>(ids + 4u * static_cast<uint32_t>(i), S().gen(k));
    }
    ret(ctx);
}

std::string read_name(uint64_t p) {
    if (!p) return {};
    return std::string(ptr<const char>(p));
}

int32_t intern(std::map<std::string, int32_t> &m, const std::string &name) {
    auto it = m.find(name);
    if (it != m.end()) return it->second;
    const int32_t v = static_cast<int32_t>(m.size());
    m.emplace(name, v);
    return v;
}

/* Grava string em (bufSize, *length, buf) como os glGet*Log/Name. */
void write_gl_string(int32_t buf_size, uint64_t length_ptr, uint64_t buf, std::string_view s) {
    int32_t n = 0;
    if (buf && buf_size > 0) {
        n = static_cast<int32_t>(std::min<size_t>(s.size(), static_cast<size_t>(buf_size - 1)));
        if (n) std::memcpy(ptr<void>(buf), s.data(), static_cast<size_t>(n));
        store<char>(buf + static_cast<uint64_t>(n), 0);
    }
    if (length_ptr) store<int32_t>(length_ptr, n);
}

/* Destino tipado de glGet*v. */
enum class Out { I32, I64, F32, F64, BOOL };

void put(Out o, uint64_t dst, uint32_t i, double v) {
    if (!dst) return;
    switch (o) {
    case Out::I32: store<int32_t>(dst + 4u * i, static_cast<int32_t>(v)); break;
    case Out::I64: store<int64_t>(dst + 8u * i, static_cast<int64_t>(v)); break;
    case Out::F32: store<float>(dst + 4u * i, static_cast<float>(v)); break;
    case Out::F64: store<double>(dst + 8u * i, v); break;
    case Out::BOOL: store<uint8_t>(dst + i, v != 0 ? 1 : 0); break;
    }
}

/* ---- glGet{Integer,Float,Boolean,Double,Integer64}v -------------------------------------------- */

void get_state(uint32_t pname, uint64_t dst, Out o) {
    if (const FixedQuery *q = find_fixed(pname)) {
        for (uint32_t i = 0; i < q->count; ++i) put(o, dst, i, q->v[i]);
        return;
    }
    GlState &s = S();
    Lock g(s.mu);
    auto buf_binding = [&](uint32_t target) -> double {
        auto it = s.buffer_binding.find(target);
        return it == s.buffer_binding.end() ? 0 : it->second;
    };
    auto tex_binding = [&](uint32_t target) -> double { return s.bound_texture(target); };
    switch (pname) {
    case 0x0BA2: // GL_VIEWPORT (padrão 0, 0, 1280, 720)
        for (uint32_t i = 0; i < 4; ++i) put(o, dst, i, s.viewport[i]);
        return;
    case 0x0C10: // GL_SCISSOR_BOX
        for (uint32_t i = 0; i < 4; ++i) put(o, dst, i, s.scissor[i]);
        return;
    case 0x0C22: // GL_COLOR_CLEAR_VALUE
    case 0x0C23: // GL_COLOR_WRITEMASK
        for (uint32_t i = 0; i < 4; ++i) put(o, dst, i, pname == 0x0C23 ? 1 : 0);
        return;
    case 0x0B70: // GL_DEPTH_RANGE
        put(o, dst, 0, 0);
        put(o, dst, 1, 1);
        return;
    case 0x0B73: put(o, dst, 0, 1); return;      // GL_DEPTH_CLEAR_VALUE
    case 0x0B72: put(o, dst, 0, 1); return;      // GL_DEPTH_WRITEMASK
    case 0x0B74: put(o, dst, 0, 0x0201); return; // GL_DEPTH_FUNC = GL_LESS
    case 0x0B98: put(o, dst, 0, -1); return;     // GL_STENCIL_WRITEMASK (todos os bits)
    case 0x0B21: put(o, dst, 0, 1); return;      // GL_LINE_WIDTH
    case 0x0B11: put(o, dst, 0, 1); return;      // GL_POINT_SIZE
    case 0x0C01: put(o, dst, 0, 0x0405); return; // GL_DRAW_BUFFER = GL_BACK
    case 0x0C02: put(o, dst, 0, 0x0405); return; // GL_READ_BUFFER = GL_BACK
    case 0x0B45: put(o, dst, 0, 0x0405); return; // GL_CULL_FACE_MODE = GL_BACK
    case 0x0B46: put(o, dst, 0, 0x0901); return; // GL_FRONT_FACE = GL_CCW
    case 0x0BE0: put(o, dst, 0, 0); return;      // GL_BLEND_DST = GL_ZERO (padrão)
    case 0x0BE1: put(o, dst, 0, 1); return;      // GL_BLEND_SRC = GL_ONE (padrão)
    case 0x8B8D: put(o, dst, 0, s.program); return;                  // GL_CURRENT_PROGRAM
    case 0x8894: put(o, dst, 0, buf_binding(GL_ARRAY_BUFFER)); return; // GL_ARRAY_BUFFER_BINDING
    case 0x8895: put(o, dst, 0, buf_binding(GL_ELEMENT_ARRAY_BUFFER)); return;
    case 0x88ED: put(o, dst, 0, buf_binding(0x88EB)); return;         // GL_PIXEL_PACK_BUFFER_BINDING
    case 0x88EF: put(o, dst, 0, buf_binding(0x88EC)); return;         // GL_PIXEL_UNPACK_BUFFER_BINDING
    case 0x8A28: put(o, dst, 0, buf_binding(0x8A11)); return;         // GL_UNIFORM_BUFFER_BINDING
    case 0x8C2C: put(o, dst, 0, buf_binding(0x8C2A)); return;         // GL_TEXTURE_BINDING_BUFFER (aprox.)
    case 0x8F36: put(o, dst, 0, buf_binding(0x8F36)); return;         // GL_COPY_READ_BUFFER
    case 0x8F37: put(o, dst, 0, buf_binding(0x8F37)); return;         // GL_COPY_WRITE_BUFFER
    case 0x8C8F: put(o, dst, 0, buf_binding(0x8C8E)); return;         // GL_TRANSFORM_FEEDBACK_BUFFER_BINDING
    case 0x8CA6: put(o, dst, 0, s.draw_fbo); return;                  // GL_(DRAW_)FRAMEBUFFER_BINDING
    case 0x8CAA: put(o, dst, 0, s.read_fbo); return;                  // GL_READ_FRAMEBUFFER_BINDING
    case 0x8CA7: put(o, dst, 0, s.renderbuffer); return;              // GL_RENDERBUFFER_BINDING
    case 0x85B5: put(o, dst, 0, s.vao); return;                       // GL_VERTEX_ARRAY_BINDING
    case 0x84E0: put(o, dst, 0, s.active_texture); return;            // GL_ACTIVE_TEXTURE
    case 0x8068: put(o, dst, 0, tex_binding(0x0DE0)); return;         // GL_TEXTURE_BINDING_1D
    case 0x8069: put(o, dst, 0, tex_binding(GL_TEXTURE_2D)); return;  // GL_TEXTURE_BINDING_2D
    case 0x806A: put(o, dst, 0, tex_binding(0x806F)); return;         // GL_TEXTURE_BINDING_3D
    case 0x8514: put(o, dst, 0, tex_binding(GL_TEXTURE_CUBE_MAP)); return;
    case 0x84F6: put(o, dst, 0, tex_binding(0x84F5)); return;         // GL_TEXTURE_BINDING_RECTANGLE
    case 0x8C1D: put(o, dst, 0, tex_binding(0x8C1A)); return;         // GL_TEXTURE_BINDING_2D_ARRAY
    case 0x9104: put(o, dst, 0, tex_binding(0x9100)); return;         // GL_TEXTURE_BINDING_2D_MULTISAMPLE
    case GL_UNPACK_ALIGNMENT:
    case GL_PACK_ALIGNMENT: {
        auto it = s.pixel_store.find(pname);
        put(o, dst, 0, it == s.pixel_store.end() ? 4 : it->second);
        return;
    }
    default: break;
    }
    if (s.pixel_store.count(pname)) { // demais GL_(UN)PACK_*: o último valor gravado
        put(o, dst, 0, s.pixel_store[pname]);
        return;
    }
    // capacidade (glEnable): GL_BLEND, GL_DEPTH_TEST…, consultável também por glGet*
    switch (pname) {
    case 0x0BE2: case 0x0B71: case 0x0B44: case 0x0C11: case 0x0B90: case 0x8037: case 0x809E: case 0x809F:
    case 0x80A0: case 0x864F: case 0x8DB9: case 0x8F9D: case 0x0BF2: case GL_DITHER: case GL_MULTISAMPLE:
        put(o, dst, 0, s.is_enabled(pname) ? 1 : 0);
        return;
    default: break;
    }
    put(o, dst, 0, 0); // desconhecida: 0 limpo (um elemento)
}

template <Out O>
void s_get_v(CpuCtx *ctx) {
    get_state(u32(a0(ctx)), a1(ctx), O);
    ret(ctx);
}

/* glGet*i_v(target, index, data): indexados (bindings de buffer, máscaras) → 0. */
template <Out O>
void s_get_i_v(CpuCtx *ctx) {
    put(O, a2(ctx), 0, 0);
    ret(ctx);
}

/* ---- strings ------------------------------------------------------------------------------------ */

void s_glGetString(CpuCtx *ctx) {
    switch (u32(a0(ctx))) {
    case GL_VENDOR: return ret_ptr(ctx, addr(kVendor));
    case GL_RENDERER: return ret_ptr(ctx, addr(kRenderer));
    case GL_VERSION: return ret_ptr(ctx, addr(kVersion));
    case GL_SHADING_LANGUAGE_VERSION: return ret_ptr(ctx, addr(kGlslVersion));
    case GL_EXTENSIONS: return ret_ptr(ctx, addr(extensions_joined().c_str()));
    default: return ret_ptr(ctx, 0); // GL_INVALID_ENUM no GL real
    }
}

void s_glGetStringi(CpuCtx *ctx) {
    const uint32_t name = u32(a0(ctx)), index = u32(a1(ctx));
    if (name == GL_EXTENSIONS && index < kNumExtensions) return ret_ptr(ctx, addr(kExtensionList[index]));
    if (name != GL_EXTENSIONS && index == 0) {
        ctx->rdi = name;
        return s_glGetString(ctx);
    }
    ret_ptr(ctx, 0);
}

/* ---- erros / framebuffer ------------------------------------------------------------------------ */

void s_glGetError(CpuCtx *ctx) { ret_u32(ctx, GL_NO_ERROR); }
void s_glCheckFramebufferStatus(CpuCtx *ctx) { ret_u32(ctx, GL_FRAMEBUFFER_COMPLETE); }

/* ---- geradores / delete / is ------------------------------------------------------------------- */

void s_glGenTextures(CpuCtx *ctx) { gen_ids(ctx, K_TEXTURE); }
void s_glGenBuffers(CpuCtx *ctx) { gen_ids(ctx, K_BUFFER); }
void s_glGenFramebuffers(CpuCtx *ctx) { gen_ids(ctx, K_FRAMEBUFFER); }
void s_glGenRenderbuffers(CpuCtx *ctx) { gen_ids(ctx, K_RENDERBUFFER); }
void s_glGenVertexArrays(CpuCtx *ctx) { gen_ids(ctx, K_VAO); }
void s_glGenQueries(CpuCtx *ctx) { gen_ids(ctx, K_QUERY); }
void s_glGenFencesAPPLE(CpuCtx *ctx) { gen_ids(ctx, K_FENCE); }

void s_glCreateShader(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    const uint32_t id = s.gen(K_SHADER_PROGRAM);
    ShaderObj &o = s.shaders[id];
    o.is_program = false;
    o.type = u32(a0(ctx));
    ret_u32(ctx, id);
}

void s_glCreateProgram(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    const uint32_t id = s.gen(K_SHADER_PROGRAM);
    s.shaders[id].is_program = true;
    ret_u32(ctx, id);
}

/* GLsync glFenceSync(GLenum condition, GLbitfield flags): ponteiro opaco não nulo. */
void s_glFenceSync(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    ret_ptr(ctx, s.gen(K_SYNC));
}

void s_glDeleteTextures(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    for_ids(i32(a0(ctx)), a1(ctx), [&](uint32_t id) {
        s.live[K_TEXTURE].erase(id);
        s.textures.erase(id);
        for (auto &kv : s.texture_binding)
            if (kv.second == id) kv.second = 0;
    });
    ret(ctx);
}

void s_glDeleteBuffers(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    for_ids(i32(a0(ctx)), a1(ctx), [&](uint32_t id) {
        if (!id) return;
        s.live[K_BUFFER].erase(id);
        s.buffers.erase(id);
        for (auto &kv : s.buffer_binding)
            if (kv.second == id) kv.second = 0;
        for (VertexAttrib &a : s.attribs)
            if (a.buffer == id) a.buffer = 0;
    });
    ret(ctx);
}

void s_glDeleteFramebuffers(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    for_ids(i32(a0(ctx)), a1(ctx), [&](uint32_t id) {
        s.live[K_FRAMEBUFFER].erase(id);
        if (s.draw_fbo == id) s.draw_fbo = 0;
        if (s.read_fbo == id) s.read_fbo = 0;
    });
    ret(ctx);
}

void s_glDeleteRenderbuffers(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    for_ids(i32(a0(ctx)), a1(ctx), [&](uint32_t id) {
        s.live[K_RENDERBUFFER].erase(id);
        s.renderbuffers.erase(id);
        if (s.renderbuffer == id) s.renderbuffer = 0;
    });
    ret(ctx);
}

void s_glDeleteVertexArrays(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    for_ids(i32(a0(ctx)), a1(ctx), [&](uint32_t id) {
        s.live[K_VAO].erase(id);
        if (s.vao == id) s.vao = 0;
    });
    ret(ctx);
}

void s_glDeleteQueries(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    for_ids(i32(a0(ctx)), a1(ctx), [&](uint32_t id) { s.live[K_QUERY].erase(id); });
    ret(ctx);
}

void s_glDeleteFencesAPPLE(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    for_ids(i32(a0(ctx)), a1(ctx), [&](uint32_t id) { s.live[K_FENCE].erase(id); });
    ret(ctx);
}

void delete_shader_or_program(CpuCtx *ctx, bool program) {
    GlState &s = S();
    const uint32_t id = u32(a0(ctx));
    Lock g(s.mu);
    auto it = s.shaders.find(id);
    if (it != s.shaders.end() && it->second.is_program == program) {
        s.shaders.erase(it);
        s.live[K_SHADER_PROGRAM].erase(id);
        if (program) {
            if (s.program == id) s.program = 0;
            for (auto u = s.uniform_values.begin(); u != s.uniform_values.end();)
                u = u->first.first == id ? s.uniform_values.erase(u) : std::next(u);
        }
    }
    ret(ctx);
}
void s_glDeleteShader(CpuCtx *ctx) { delete_shader_or_program(ctx, false); }
void s_glDeleteProgram(CpuCtx *ctx) { delete_shader_or_program(ctx, true); }

void s_glDeleteSync(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    if (a0(ctx) <= 0xFFFFFFFFull) s.live[K_SYNC].erase(u32(a0(ctx)));
    ret(ctx);
}

template <Kind K>
void s_is(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    ret_u32(ctx, s.is_live(K, u32(a0(ctx))) ? GL_TRUE : GL_FALSE);
}

void s_is_shader_kind(CpuCtx *ctx, bool program) {
    GlState &s = S();
    Lock g(s.mu);
    auto it = s.shaders.find(u32(a0(ctx)));
    ret_u32(ctx, it != s.shaders.end() && it->second.is_program == program ? GL_TRUE : GL_FALSE);
}
void s_glIsShader(CpuCtx *ctx) { s_is_shader_kind(ctx, false); }
void s_glIsProgram(CpuCtx *ctx) { s_is_shader_kind(ctx, true); }

void s_glIsSync(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    ret_u32(ctx, a0(ctx) <= 0xFFFFFFFFull && s.is_live(K_SYNC, u32(a0(ctx))) ? GL_TRUE : GL_FALSE);
}

/* ---- bind ---------------------------------------------------------------------------------------- */

void s_glBindBuffer(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t target = u32(a0(ctx)), id = u32(a1(ctx));
    Lock g(s.mu);
    s.buffer_binding[target] = id;
    if (id) {
        s.live[K_BUFFER].insert(id);
        s.buffer_obj(id);
    }
    ret(ctx);
}

/* glBindBufferBase(target, index, buffer) / glBindBufferRange(target, index, buffer, off, size):
 * também mudam o binding genérico do target. */
void s_glBindBufferIndexed(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t target = u32(a0(ctx)), id = u32(a2(ctx));
    Lock g(s.mu);
    s.buffer_binding[target] = id;
    if (id) {
        s.live[K_BUFFER].insert(id);
        s.buffer_obj(id);
    }
    ret(ctx);
}

void s_glBindTexture(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t target = u32(a0(ctx)), id = u32(a1(ctx));
    Lock g(s.mu);
    s.texture_binding[{s.active_texture, target}] = id;
    if (id) {
        s.live[K_TEXTURE].insert(id);
        Texture &t = s.textures[id];
        if (!t.target) t.target = target;
    }
    ret(ctx);
}

void s_glActiveTexture(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    s.active_texture = u32(a0(ctx));
    ret(ctx);
}

void s_glBindFramebuffer(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t target = u32(a0(ctx)), id = u32(a1(ctx));
    Lock g(s.mu);
    if (target == GL_FRAMEBUFFER || target == GL_DRAW_FRAMEBUFFER) s.draw_fbo = id;
    if (target == GL_FRAMEBUFFER || target == GL_READ_FRAMEBUFFER) s.read_fbo = id;
    if (id) s.live[K_FRAMEBUFFER].insert(id);
    ret(ctx);
}

void s_glBindRenderbuffer(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t id = u32(a1(ctx));
    Lock g(s.mu);
    s.renderbuffer = id;
    if (id) {
        s.live[K_RENDERBUFFER].insert(id);
        s.renderbuffers[id];
    }
    ret(ctx);
}

void s_glBindVertexArray(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t id = u32(a0(ctx));
    Lock g(s.mu);
    s.vao = id;
    if (id) s.live[K_VAO].insert(id);
    ret(ctx);
}

void s_glUseProgram(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    s.program = u32(a0(ctx));
    ret(ctx);
}

/* glBeginQuery(target, id): um id de glGenQueries passa a existir (glIsQuery). */
void s_glBeginQuery(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    if (u32(a1(ctx))) s.live[K_QUERY].insert(u32(a1(ctx)));
    ret(ctx);
}

/* glSetFenceAPPLE(fence) */
void s_glSetFenceAPPLE(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    if (u32(a0(ctx))) s.live[K_FENCE].insert(u32(a0(ctx)));
    ret(ctx);
}

/* ---- enable / disable --------------------------------------------------------------------------- */

void s_glEnable(CpuCtx *ctx) {
    Lock g(S().mu);
    S().enabled[u32(a0(ctx))] = true;
    ret(ctx);
}
void s_glDisable(CpuCtx *ctx) {
    Lock g(S().mu);
    S().enabled[u32(a0(ctx))] = false;
    ret(ctx);
}
void s_glIsEnabled(CpuCtx *ctx) {
    Lock g(S().mu);
    ret_u32(ctx, S().is_enabled(u32(a0(ctx))) ? GL_TRUE : GL_FALSE);
}
void s_glEnablei(CpuCtx *ctx) {
    Lock g(S().mu);
    S().enabled_indexed.insert({u32(a0(ctx)), u32(a1(ctx))});
    ret(ctx);
}
void s_glDisablei(CpuCtx *ctx) {
    Lock g(S().mu);
    S().enabled_indexed.erase({u32(a0(ctx)), u32(a1(ctx))});
    ret(ctx);
}
void s_glIsEnabledi(CpuCtx *ctx) {
    Lock g(S().mu);
    ret_u32(ctx, S().enabled_indexed.count({u32(a0(ctx)), u32(a1(ctx))}) ? GL_TRUE : GL_FALSE);
}

/* glViewport / glScissor(GLint x, GLint y, GLsizei w, GLsizei h) */
void s_glViewport(CpuCtx *ctx) {
    Lock g(S().mu);
    S().viewport = {i32(a0(ctx)), i32(a1(ctx)), i32(a2(ctx)), i32(a3(ctx))};
    ret(ctx);
}
void s_glScissor(CpuCtx *ctx) {
    Lock g(S().mu);
    S().scissor = {i32(a0(ctx)), i32(a1(ctx)), i32(a2(ctx)), i32(a3(ctx))};
    ret(ctx);
}

void s_glPixelStorei(CpuCtx *ctx) {
    Lock g(S().mu);
    S().pixel_store[u32(a0(ctx))] = i32(a1(ctx));
    ret(ctx);
}
void s_glPixelStoref(CpuCtx *ctx) {
    Lock g(S().mu);
    S().pixel_store[u32(a0(ctx))] = static_cast<int32_t>(f32_arg(ctx, 0));
    ret(ctx);
}

/* ---- buffers ------------------------------------------------------------------------------------ */

/* Teto de um armazenamento de buffer headless (proteção contra tamanho absurdo vindo do guest). */
constexpr uint64_t kMaxBufferBytes = 1ull << 30;

bool resize_buffer(Buffer &b, uint64_t size) {
    if (size > kMaxBufferBytes) {
        log_once("gl-buffer-teto", "GL no-op: glBufferData de %llu B acima do teto de %llu B; armazenamento truncado",
                 static_cast<unsigned long long>(size), static_cast<unsigned long long>(kMaxBufferBytes));
        size = kMaxBufferBytes;
    }
    b.data.assign(static_cast<size_t>(size), 0);
    return true;
}

/* void glBufferData(GLenum target, GLsizeiptr size, const void *data, GLenum usage) */
void s_glBufferData(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t target = u32(a0(ctx));
    const int64_t size = static_cast<int64_t>(a1(ctx));
    const uint64_t data = a2(ctx);
    Lock g(s.mu);
    if (Buffer *b = s.bound_buffer(target); b && size >= 0) {
        resize_buffer(*b, static_cast<uint64_t>(size));
        if (data && !b->data.empty()) std::memcpy(b->data.data(), ptr<const void>(data), b->data.size());
        b->usage = u32(a3(ctx));
        b->mapped = false; // re-especificar desmapeia
    }
    ret(ctx);
}

/* void glBufferSubData(GLenum target, GLintptr offset, GLsizeiptr size, const void *data) */
void s_glBufferSubData(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t target = u32(a0(ctx));
    const uint64_t off = a1(ctx), size = a2(ctx), data = a3(ctx);
    Lock g(s.mu);
    if (Buffer *b = s.bound_buffer(target); b && data && off <= b->data.size() && size <= b->data.size() - off && size)
        std::memcpy(b->data.data() + off, ptr<const void>(data), static_cast<size_t>(size));
    ret(ctx);
}

/* void glGetBufferSubData(GLenum target, GLintptr offset, GLsizeiptr size, void *data) */
void s_glGetBufferSubData(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t target = u32(a0(ctx));
    const uint64_t off = a1(ctx), size = a2(ctx), data = a3(ctx);
    Lock g(s.mu);
    if (Buffer *b = s.bound_buffer(target); b && data && off <= b->data.size() && size <= b->data.size() - off && size)
        std::memcpy(ptr<void>(data), b->data.data() + off, static_cast<size_t>(size));
    ret(ctx);
}

/* void glCopyBufferSubData(GLenum readTarget, GLenum writeTarget, GLintptr readOffset,
 *                          GLintptr writeOffset, GLsizeiptr size) */
void s_glCopyBufferSubData(CpuCtx *ctx) {
    GlState &s = S();
    const uint64_t ro = a2(ctx), wo = a3(ctx), size = a4(ctx);
    Lock g(s.mu);
    Buffer *r = s.bound_buffer(u32(a0(ctx)));
    Buffer *w = s.bound_buffer(u32(a1(ctx)));
    if (r && w && size && ro <= r->data.size() && size <= r->data.size() - ro && wo <= w->data.size() &&
        size <= w->data.size() - wo)
        std::memmove(w->data.data() + wo, r->data.data() + ro, static_cast<size_t>(size));
    ret(ctx);
}

/* Ponteiro de escrita para [offset, offset+length) do buffer ligado; cresce o armazenamento se
 * preciso e nunca devolve nullptr (sem buffer ligado → área de rascunho de 1 MB). */
uint64_t map_range(GlState &s, uint32_t target, uint64_t offset, uint64_t length, uint32_t access) {
    Buffer *b = s.bound_buffer(target);
    if (!b) {
        log_once("gl-map-sem-buffer", "GL no-op: glMapBuffer* sem buffer ligado ao target 0x%x; área de rascunho", target);
        if (s.scratch.empty()) s.scratch.assign(1u << 20, 0);
        return addr(s.scratch.data());
    }
    const uint64_t end = offset + length;
    if (end < offset || end > kMaxBufferBytes) {
        if (s.scratch.empty()) s.scratch.assign(1u << 20, 0);
        return addr(s.scratch.data());
    }
    if (b->data.size() < std::max<uint64_t>(end, 16)) b->data.resize(static_cast<size_t>(std::max<uint64_t>(end, 16)), 0);
    b->mapped = true;
    b->map_offset = offset;
    b->map_length = length;
    b->map_access = access;
    return addr(b->data.data() + offset);
}

/* void *glMapBuffer(GLenum target, GLenum access) */
void s_glMapBuffer(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t target = u32(a0(ctx));
    Lock g(s.mu);
    Buffer *b = s.bound_buffer(target);
    const uint64_t len = b ? b->data.size() : 0;
    ret_ptr(ctx, map_range(s, target, 0, len, u32(a1(ctx))));
}

/* void *glMapBufferRange(GLenum target, GLintptr offset, GLsizeiptr length, GLbitfield access) */
void s_glMapBufferRange(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    ret_ptr(ctx, map_range(s, u32(a0(ctx)), a1(ctx), a2(ctx), u32(a3(ctx))));
}

/* GLboolean glUnmapBuffer(GLenum target) */
void s_glUnmapBuffer(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    if (Buffer *b = s.bound_buffer(u32(a0(ctx)))) b->mapped = false;
    ret_u32(ctx, GL_TRUE);
}

void get_buffer_param(CpuCtx *ctx, Out o) {
    GlState &s = S();
    const uint32_t pname = u32(a1(ctx));
    const uint64_t dst = a2(ctx);
    Lock g(s.mu);
    const Buffer *b = s.bound_buffer(u32(a0(ctx)));
    double v = 0;
    if (b) {
        switch (pname) {
        case GL_BUFFER_SIZE: v = static_cast<double>(b->data.size()); break;
        case GL_BUFFER_USAGE: v = b->usage; break;
        case GL_BUFFER_ACCESS: v = GL_READ_WRITE; break;
        case GL_BUFFER_MAPPED: v = b->mapped ? 1 : 0; break;
        case GL_BUFFER_ACCESS_FLAGS: v = b->mapped ? b->map_access : 0; break;
        case GL_BUFFER_MAP_LENGTH: v = b->mapped ? static_cast<double>(b->map_length) : 0; break;
        case GL_BUFFER_MAP_OFFSET: v = b->mapped ? static_cast<double>(b->map_offset) : 0; break;
        default: break;
        }
    }
    put(o, dst, 0, v);
    ret(ctx);
}
void s_glGetBufferParameteriv(CpuCtx *ctx) { get_buffer_param(ctx, Out::I32); }
void s_glGetBufferParameteri64v(CpuCtx *ctx) { get_buffer_param(ctx, Out::I64); }

/* void glGetBufferPointerv(GLenum target, GLenum pname, void **params) */
void s_glGetBufferPointerv(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    uint64_t p = 0;
    if (Buffer *b = s.bound_buffer(u32(a0(ctx))); b && b->mapped && u32(a1(ctx)) == GL_BUFFER_MAP_POINTER)
        p = addr(b->data.data() + b->map_offset);
    if (a2(ctx)) store<uint64_t>(a2(ctx), p);
    ret(ctx);
}

/* ---- shaders / programas ------------------------------------------------------------------------ */

/* void glShaderSource(GLuint shader, GLsizei count, const GLchar *const *string, const GLint *length) */
void s_glShaderSource(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t id = u32(a0(ctx));
    const int32_t count = i32(a1(ctx));
    const uint64_t strs = a2(ctx), lens = a3(ctx);
    std::string src;
    if (strs && count > 0) {
        for (int32_t i = 0; i < count; ++i) {
            const uint64_t p = load<uint64_t>(strs + 8u * static_cast<uint32_t>(i));
            if (!p) continue;
            const int32_t len = lens ? load<int32_t>(lens + 4u * static_cast<uint32_t>(i)) : -1;
            if (len < 0) src += ptr<const char>(p);
            else src.append(ptr<const char>(p), static_cast<size_t>(len));
        }
    }
    Lock g(s.mu);
    auto it = s.shaders.find(id);
    if (it != s.shaders.end() && !it->second.is_program) it->second.source = std::move(src);
    ret(ctx);
}

/* void glGetShaderSource(GLuint shader, GLsizei bufSize, GLsizei *length, GLchar *source) */
void s_glGetShaderSource(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    auto it = s.shaders.find(u32(a0(ctx)));
    const std::string empty;
    const std::string &src = it != s.shaders.end() ? it->second.source : empty;
    write_gl_string(i32(a1(ctx)), a2(ctx), a3(ctx), src);
    ret(ctx);
}

void s_glAttachShader(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    auto it = s.shaders.find(u32(a0(ctx)));
    if (it != s.shaders.end() && it->second.is_program) {
        auto &v = it->second.attached;
        if (std::find(v.begin(), v.end(), u32(a1(ctx))) == v.end()) v.push_back(u32(a1(ctx)));
    }
    ret(ctx);
}

void s_glDetachShader(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    auto it = s.shaders.find(u32(a0(ctx)));
    if (it != s.shaders.end()) {
        auto &v = it->second.attached;
        v.erase(std::remove(v.begin(), v.end(), u32(a1(ctx))), v.end());
    }
    ret(ctx);
}

/* void glGetAttachedShaders(GLuint program, GLsizei maxCount, GLsizei *count, GLuint *shaders) */
void s_glGetAttachedShaders(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    auto it = s.shaders.find(u32(a0(ctx)));
    int32_t n = 0;
    if (it != s.shaders.end() && a3(ctx)) {
        const int32_t maxc = i32(a1(ctx));
        for (uint32_t sh : it->second.attached) {
            if (n >= maxc) break;
            store<uint32_t>(a3(ctx) + 4u * static_cast<uint32_t>(n++), sh);
        }
    }
    if (a2(ctx)) store<int32_t>(a2(ctx), n);
    ret(ctx);
}

/* void glGetShaderiv(GLuint shader, GLenum pname, GLint *params) */
void s_glGetShaderiv(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t pname = u32(a1(ctx));
    int32_t v = 0;
    {
        Lock g(s.mu);
        auto it = s.shaders.find(u32(a0(ctx)));
        switch (pname) {
        case GL_COMPILE_STATUS: v = GL_TRUE; break;
        case GL_INFO_LOG_LENGTH: v = 0; break;
        case GL_DELETE_STATUS: v = GL_FALSE; break;
        case GL_SHADER_TYPE: v = it != s.shaders.end() ? static_cast<int32_t>(it->second.type) : 0; break;
        case GL_SHADER_SOURCE_LENGTH:
            v = it != s.shaders.end() && !it->second.source.empty() ? static_cast<int32_t>(it->second.source.size() + 1) : 0;
            break;
        default: v = 0; break;
        }
    }
    if (a2(ctx)) store<int32_t>(a2(ctx), v);
    ret(ctx);
}

/* void glGetProgramiv(GLuint program, GLenum pname, GLint *params) */
void s_glGetProgramiv(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t pname = u32(a1(ctx));
    int32_t v = 0;
    {
        Lock g(s.mu);
        auto it = s.shaders.find(u32(a0(ctx)));
        switch (pname) {
        case GL_LINK_STATUS:
        case GL_VALIDATE_STATUS: v = GL_TRUE; break;
        case GL_INFO_LOG_LENGTH: v = 0; break;
        case GL_DELETE_STATUS: v = GL_FALSE; break;
        case GL_ATTACHED_SHADERS: v = it != s.shaders.end() ? static_cast<int32_t>(it->second.attached.size()) : 0; break;
        case 0x8E89: v = 0x8B89; break; // GL_TRANSFORM_FEEDBACK_BUFFER_MODE = GL_INTERLEAVED_ATTRIBS (aprox.)
        default: v = 0; break;          // GL_ACTIVE_UNIFORMS/ATTRIBUTES/…: nenhum ativo
        }
    }
    if (a2(ctx)) store<int32_t>(a2(ctx), v);
    ret(ctx);
}

/* void glGet{Shader,Program}InfoLog(GLuint obj, GLsizei bufSize, GLsizei *length, GLchar *infoLog) */
void s_glGetInfoLog(CpuCtx *ctx) {
    write_gl_string(i32(a1(ctx)), a2(ctx), a3(ctx), "");
    ret(ctx);
}

/* void glBindAttribLocation(GLuint program, GLuint index, const GLchar *name) */
void s_glBindAttribLocation(CpuCtx *ctx) {
    GlState &s = S();
    const std::string name = read_name(a2(ctx));
    Lock g(s.mu);
    auto it = s.shaders.find(u32(a0(ctx)));
    if (it != s.shaders.end() && it->second.is_program && !name.empty()) it->second.attrib_bindings[name] = i32(a1(ctx));
    ret(ctx);
}

/* GLint glGetUniformLocation(GLuint program, const GLchar *name): índice estável >= 0 por nome. */
void s_glGetUniformLocation(CpuCtx *ctx) {
    GlState &s = S();
    const std::string name = read_name(a1(ctx));
    Lock g(s.mu);
    ret_u32(ctx, static_cast<uint32_t>(intern(s.uniform_names, name)));
}

/* GLint glGetAttribLocation(GLuint program, const GLchar *name): glBindAttribLocation tem
 * precedência; senão índice estável em [0, GL_MAX_VERTEX_ATTRIBS). */
void s_glGetAttribLocation(CpuCtx *ctx) {
    GlState &s = S();
    const std::string name = read_name(a1(ctx));
    Lock g(s.mu);
    auto it = s.shaders.find(u32(a0(ctx)));
    if (it != s.shaders.end()) {
        auto b = it->second.attrib_bindings.find(name);
        if (b != it->second.attrib_bindings.end()) return ret_u32(ctx, static_cast<uint32_t>(b->second));
    }
    ret_u32(ctx, static_cast<uint32_t>(intern(s.attrib_names, name) % 16));
}

/* GLint glGetFragDataLocation(GLuint program, const GLchar *name) */
void s_glGetFragDataLocation(CpuCtx *ctx) { ret_u32(ctx, 0); }

/* GLuint glGetUniformBlockIndex(GLuint program, const GLchar *name) */
void s_glGetUniformBlockIndex(CpuCtx *ctx) {
    GlState &s = S();
    const std::string name = read_name(a1(ctx));
    Lock g(s.mu);
    ret_u32(ctx, static_cast<uint32_t>(intern(s.block_names, name)));
}

/* void glGetUniformIndices(GLuint program, GLsizei count, const GLchar *const *names, GLuint *indices) */
void s_glGetUniformIndices(CpuCtx *ctx) {
    GlState &s = S();
    const int32_t n = i32(a1(ctx));
    const uint64_t names = a2(ctx), out = a3(ctx);
    Lock g(s.mu);
    if (names && out)
        for (int32_t i = 0; i < n; ++i) {
            const std::string nm = read_name(load<uint64_t>(names + 8u * static_cast<uint32_t>(i)));
            store<uint32_t>(out + 4u * static_cast<uint32_t>(i), static_cast<uint32_t>(intern(s.uniform_names, nm)));
        }
    ret(ctx);
}

/* void glGetActive{Attrib,Uniform}/glGetTransformFeedbackVarying(GLuint program, GLuint index,
 *     GLsizei bufSize, GLsizei *length, GLint *size, GLenum *type, GLchar *name) */
void s_glGetActiveVar(CpuCtx *ctx) {
    ArgCursor c(ctx);
    (void)c.next_gp();
    (void)c.next_gp();
    const int32_t buf_size = i32(c.next_gp());
    const uint64_t length = c.next_gp(), size = c.next_gp(), type = c.next_gp(), name = c.next_gp();
    write_gl_string(buf_size, length, name, "");
    if (size) store<int32_t>(size, 1);
    if (type) store<uint32_t>(type, GL_FLOAT_VEC4);
    ret(ctx);
}

/* void glGetActiveUniformBlockName / glGetActiveUniformName(GLuint program, GLuint index,
 *     GLsizei bufSize, GLsizei *length, GLchar *name) */
void s_glGetActiveName(CpuCtx *ctx) {
    write_gl_string(i32(a2(ctx)), a3(ctx), a4(ctx), "");
    ret(ctx);
}

/* void glGetActiveUniformBlockiv(GLuint program, GLuint index, GLenum pname, GLint *params) */
void s_glGetActiveUniformBlockiv(CpuCtx *ctx) {
    if (a3(ctx)) store<int32_t>(a3(ctx), 0);
    ret(ctx);
}

/* void glGetActiveUniformsiv(GLuint program, GLsizei count, const GLuint *indices, GLenum pname, GLint *params) */
void s_glGetActiveUniformsiv(CpuCtx *ctx) {
    const int32_t n = i32(a1(ctx));
    if (a4(ctx))
        for (int32_t i = 0; i < n; ++i) store<int32_t>(a4(ctx) + 4u * static_cast<uint32_t>(i), 0);
    ret(ctx);
}

/* ---- uniforms: valores gravados por (programa atual, location) para glGetUniform* -------------- */

void store_uniform(int32_t loc, const uint32_t *words, size_t n) {
    GlState &s = S();
    Lock g(s.mu);
    if (loc < 0 || !s.program) return;
    s.uniform_values[{s.program, loc}].assign(words, words + n);
}

/* glUniform{N}f(GLint location, GLfloat v0..): floats em xmm0.. */
template <unsigned N>
void s_glUniformNf(CpuCtx *ctx) {
    uint32_t w[4];
    for (unsigned i = 0; i < N; ++i) w[i] = ctx->xmm[i].u32[0];
    store_uniform(i32(a0(ctx)), w, N);
    ret(ctx);
}
/* glUniform{N}i/ui(GLint location, GLint v0..): inteiros em rsi, rdx, rcx, r8. */
template <unsigned N>
void s_glUniformNi(CpuCtx *ctx) {
    const uint64_t r[4] = {a1(ctx), a2(ctx), a3(ctx), a4(ctx)};
    uint32_t w[4];
    for (unsigned i = 0; i < N; ++i) w[i] = u32(r[i]);
    store_uniform(i32(a0(ctx)), w, N);
    ret(ctx);
}
/* glUniform{N}{f,i,ui}v(GLint location, GLsizei count, const T *value) */
template <unsigned N>
void s_glUniformNv(CpuCtx *ctx) {
    const int32_t count = i32(a1(ctx));
    const uint64_t v = a2(ctx);
    if (v && count > 0 && count <= 4096) {
        std::vector<uint32_t> w(static_cast<size_t>(count) * N);
        std::memcpy(w.data(), ptr<const void>(v), w.size() * 4);
        store_uniform(i32(a0(ctx)), w.data(), w.size());
    }
    ret(ctx);
}
/* glUniformMatrix{C}x{R}fv(GLint location, GLsizei count, GLboolean transpose, const GLfloat *value) */
template <unsigned E>
void s_glUniformMatrixv(CpuCtx *ctx) {
    const int32_t count = i32(a1(ctx));
    const uint64_t v = a3(ctx);
    if (v && count > 0 && count <= 4096) {
        std::vector<uint32_t> w(static_cast<size_t>(count) * E);
        std::memcpy(w.data(), ptr<const void>(v), w.size() * 4);
        store_uniform(i32(a0(ctx)), w.data(), w.size());
    }
    ret(ctx);
}

/* glGetUniform{f,i,ui}v(GLuint program, GLint location, T *params) */
template <bool Float>
void s_glGetUniformv(CpuCtx *ctx) {
    GlState &s = S();
    const uint64_t dst = a2(ctx);
    Lock g(s.mu);
    auto it = s.uniform_values.find({u32(a0(ctx)), i32(a1(ctx))});
    if (dst) {
        if (it == s.uniform_values.end()) store<uint32_t>(dst, 0);
        else std::memcpy(ptr<void>(dst), it->second.data(), it->second.size() * 4);
    }
    (void)Float; // palavras de 32 bits copiadas como gravadas (o motor lê no tipo com que gravou)
    ret(ctx);
}

/* ---- texturas / renderbuffers ------------------------------------------------------------------- */

uint32_t face_key(uint32_t target, int32_t level) {
    uint32_t face = 0;
    if (target >= GL_TEXTURE_CUBE_MAP_POSITIVE_X && target <= GL_TEXTURE_CUBE_MAP_NEGATIVE_Z) face = target - GL_TEXTURE_CUBE_MAP_POSITIVE_X + 1;
    return (face << 16) | (static_cast<uint32_t>(level) & 0xFFFF);
}

void record_level(uint32_t target, int32_t level, TexLevel lv) {
    GlState &s = S();
    Lock g(s.mu);
    if (Texture *t = s.bound_texture_obj(target)) t->levels[face_key(target, level)] = lv;
}

/* glTexImage1D(target, level, internalformat, width, border, format, type, pixels) */
void s_glTexImage1D(CpuCtx *ctx) {
    record_level(u32(a0(ctx)), i32(a1(ctx)), TexLevel{i32(a3(ctx)), 1, 1, u32(a2(ctx)), 0, 0});
    ret(ctx);
}
/* glTexImage2D(target, level, internalformat, width, height, border, format, type, pixels) */
void s_glTexImage2D(CpuCtx *ctx) {
    record_level(u32(a0(ctx)), i32(a1(ctx)), TexLevel{i32(a3(ctx)), i32(a4(ctx)), 1, u32(a2(ctx)), 0, 0});
    ret(ctx);
}
/* glTexImage3D(target, level, internalformat, width, height, depth, border, format, type, pixels) */
void s_glTexImage3D(CpuCtx *ctx) {
    record_level(u32(a0(ctx)), i32(a1(ctx)), TexLevel{i32(a3(ctx)), i32(a4(ctx)), i32(a5(ctx)), u32(a2(ctx)), 0, 0});
    ret(ctx);
}
/* glTexImage2DMultisample(target, samples, internalformat, width, height, fixedsamplelocations) */
void s_glTexImage2DMultisample(CpuCtx *ctx) {
    record_level(u32(a0(ctx)), 0, TexLevel{i32(a3(ctx)), i32(a4(ctx)), 1, u32(a2(ctx)), 0, i32(a1(ctx))});
    ret(ctx);
}
/* glTexImage3DMultisample(target, samples, internalformat, width, height, depth, fixedsamplelocations) */
void s_glTexImage3DMultisample(CpuCtx *ctx) {
    record_level(u32(a0(ctx)), 0, TexLevel{i32(a3(ctx)), i32(a4(ctx)), i32(a5(ctx)), u32(a2(ctx)), 0, i32(a1(ctx))});
    ret(ctx);
}
/* glCompressedTexImage1D(target, level, internalformat, width, border, imageSize, data) */
void s_glCompressedTexImage1D(CpuCtx *ctx) {
    record_level(u32(a0(ctx)), i32(a1(ctx)), TexLevel{i32(a3(ctx)), 1, 1, u32(a2(ctx)), i32(a5(ctx)), 0});
    ret(ctx);
}
/* glCompressedTexImage2D(target, level, internalformat, width, height, border, imageSize, data) */
void s_glCompressedTexImage2D(CpuCtx *ctx) {
    ArgCursor c(ctx, 6);
    const int32_t image_size = i32(c.next_gp());
    record_level(u32(a0(ctx)), i32(a1(ctx)), TexLevel{i32(a3(ctx)), i32(a4(ctx)), 1, u32(a2(ctx)), image_size, 0});
    ret(ctx);
}
/* glCompressedTexImage3D(target, level, internalformat, width, height, depth, border, imageSize, data) */
void s_glCompressedTexImage3D(CpuCtx *ctx) {
    ArgCursor c(ctx, 6);
    (void)c.next_gp(); // border
    const int32_t image_size = i32(c.next_gp());
    record_level(u32(a0(ctx)), i32(a1(ctx)), TexLevel{i32(a3(ctx)), i32(a4(ctx)), i32(a5(ctx)), u32(a2(ctx)), image_size, 0});
    ret(ctx);
}
/* glCopyTexImage1D(target, level, internalformat, x, y, width, border) */
void s_glCopyTexImage1D(CpuCtx *ctx) {
    record_level(u32(a0(ctx)), i32(a1(ctx)), TexLevel{i32(a5(ctx)), 1, 1, u32(a2(ctx)), 0, 0});
    ret(ctx);
}
/* glCopyTexImage2D(target, level, internalformat, x, y, width, height, border) */
void s_glCopyTexImage2D(CpuCtx *ctx) {
    ArgCursor c(ctx, 6);
    const int32_t h = i32(c.next_gp());
    record_level(u32(a0(ctx)), i32(a1(ctx)), TexLevel{i32(a5(ctx)), h, 1, u32(a2(ctx)), 0, 0});
    ret(ctx);
}

/* glGetTexLevelParameter{i,f}v(GLenum target, GLint level, GLenum pname, T *params) */
template <Out O>
void s_glGetTexLevelParameterv(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t target = u32(a0(ctx)), pname = u32(a2(ctx));
    double v = 0;
    {
        Lock g(s.mu);
        if (Texture *t = s.bound_texture_obj(target)) {
            auto it = t->levels.find(face_key(target, i32(a1(ctx))));
            if (it != t->levels.end()) {
                const TexLevel &l = it->second;
                switch (pname) {
                case GL_TEXTURE_WIDTH: v = l.w; break;
                case GL_TEXTURE_HEIGHT: v = l.h; break;
                case GL_TEXTURE_DEPTH: v = l.d; break;
                case GL_TEXTURE_INTERNAL_FORMAT: v = l.internal_format; break;
                case GL_TEXTURE_COMPRESSED: v = l.compressed_size > 0 ? 1 : 0; break;
                case GL_TEXTURE_COMPRESSED_IMAGE_SIZE: v = l.compressed_size; break;
                case GL_TEXTURE_SAMPLES: v = l.samples; break;
                default: break;
                }
            }
        }
    }
    put(O, a3(ctx), 0, v);
    ret(ctx);
}

/* void glGetCompressedTexImage(GLenum target, GLint lod, void *img): zeros do tamanho gravado. */
void s_glGetCompressedTexImage(CpuCtx *ctx) {
    GlState &s = S();
    int32_t n = 0;
    {
        Lock g(s.mu);
        if (Texture *t = s.bound_texture_obj(u32(a0(ctx)))) {
            auto it = t->levels.find(face_key(u32(a0(ctx)), i32(a1(ctx))));
            if (it != t->levels.end()) n = it->second.compressed_size;
        }
    }
    if (a2(ctx) && n > 0) std::memset(ptr<void>(a2(ctx)), 0, static_cast<size_t>(n));
    ret(ctx);
}

double default_tex_param(uint32_t pname) {
    switch (pname) {
    case 0x2801: return 0x2702;  // GL_TEXTURE_MIN_FILTER = GL_NEAREST_MIPMAP_LINEAR
    case 0x2800: return 0x2601;  // GL_TEXTURE_MAG_FILTER = GL_LINEAR
    case 0x2802: case 0x2803: case 0x8072: return 0x2901; // GL_TEXTURE_WRAP_* = GL_REPEAT
    case 0x813D: return 1000;    // GL_TEXTURE_MAX_LEVEL
    case 0x813A: return -1000;   // GL_TEXTURE_MIN_LOD
    case 0x813B: return 1000;    // GL_TEXTURE_MAX_LOD
    case 0x884D: return 0x0203;  // GL_TEXTURE_COMPARE_FUNC = GL_LEQUAL
    case 0x84FE: return 1;       // GL_TEXTURE_MAX_ANISOTROPY_EXT
    case 0x8E42: return 0x1903;  // GL_TEXTURE_SWIZZLE_R = GL_RED
    case 0x8E43: return 0x1904;  // GL_TEXTURE_SWIZZLE_G
    case 0x8E44: return 0x1905;  // GL_TEXTURE_SWIZZLE_B
    case 0x8E45: return 0x1906;  // GL_TEXTURE_SWIZZLE_A
    default: return 0;
    }
}

void set_tex_param(uint32_t target, uint32_t pname, const double *v, unsigned n) {
    GlState &s = S();
    Lock g(s.mu);
    if (Texture *t = s.bound_texture_obj(target)) {
        std::array<double, 4> a{};
        for (unsigned i = 0; i < n && i < 4; ++i) a[i] = v[i];
        t->params[pname] = a;
    }
}
unsigned tex_param_count(uint32_t pname) { return pname == 0x1004 /* GL_TEXTURE_BORDER_COLOR */ || pname == 0x8E46 ? 4 : 1; }

/* glTexParameteri(target, pname, GLint) / glTexParameterf(target, pname, GLfloat em xmm0) */
void s_glTexParameteri(CpuCtx *ctx) {
    const double v = i32(a2(ctx));
    set_tex_param(u32(a0(ctx)), u32(a1(ctx)), &v, 1);
    ret(ctx);
}
void s_glTexParameterf(CpuCtx *ctx) {
    const double v = f32_arg(ctx, 0);
    set_tex_param(u32(a0(ctx)), u32(a1(ctx)), &v, 1);
    ret(ctx);
}
/* glTexParameter{iv,fv,Iiv,Iuiv}(target, pname, const T *params) */
template <class T>
void s_glTexParameterv(CpuCtx *ctx) {
    const uint32_t pname = u32(a1(ctx));
    double v[4] = {0, 0, 0, 0};
    const unsigned n = tex_param_count(pname);
    if (a2(ctx))
        for (unsigned i = 0; i < n; ++i) v[i] = static_cast<double>(load<T>(a2(ctx) + sizeof(T) * i));
    set_tex_param(u32(a0(ctx)), pname, v, n);
    ret(ctx);
}
/* glGetTexParameter{iv,fv,Iiv,Iuiv}(target, pname, T *params) */
template <Out O>
void s_glGetTexParameterv(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t pname = u32(a1(ctx));
    std::array<double, 4> v{default_tex_param(pname), 0, 0, 0};
    {
        Lock g(s.mu);
        if (Texture *t = s.bound_texture_obj(u32(a0(ctx)))) {
            auto it = t->params.find(pname);
            if (it != t->params.end()) v = it->second;
        }
    }
    const unsigned n = tex_param_count(pname);
    for (unsigned i = 0; i < n; ++i) put(O, a2(ctx), i, v[i]);
    ret(ctx);
}

/* glRenderbufferStorage(target, internalformat, width, height) */
void s_glRenderbufferStorage(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    if (s.renderbuffer) s.renderbuffers[s.renderbuffer] = Renderbuffer{i32(a2(ctx)), i32(a3(ctx)), 0, u32(a1(ctx))};
    ret(ctx);
}
/* glRenderbufferStorageMultisample(target, samples, internalformat, width, height) */
void s_glRenderbufferStorageMultisample(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    if (s.renderbuffer) s.renderbuffers[s.renderbuffer] = Renderbuffer{i32(a3(ctx)), i32(a4(ctx)), i32(a1(ctx)), u32(a2(ctx))};
    ret(ctx);
}
/* glGetRenderbufferParameteriv(target, pname, GLint *params) */
void s_glGetRenderbufferParameteriv(CpuCtx *ctx) {
    GlState &s = S();
    int32_t v = 0;
    {
        Lock g(s.mu);
        auto it = s.renderbuffers.find(s.renderbuffer);
        if (it != s.renderbuffers.end()) {
            switch (u32(a1(ctx))) {
            case GL_RENDERBUFFER_WIDTH: v = it->second.w; break;
            case GL_RENDERBUFFER_HEIGHT: v = it->second.h; break;
            case GL_RENDERBUFFER_INTERNAL_FORMAT: v = static_cast<int32_t>(it->second.internal_format); break;
            case GL_RENDERBUFFER_SAMPLES: v = it->second.samples; break;
            default: break;
            }
        }
    }
    if (a2(ctx)) store<int32_t>(a2(ctx), v);
    ret(ctx);
}

/* glGetFramebufferAttachmentParameteriv(target, attachment, pname, GLint *params) → 0 (GL_NONE) */
void s_glGetFramebufferAttachmentParameteriv(CpuCtx *ctx) {
    if (a3(ctx)) store<int32_t>(a3(ctx), 0);
    ret(ctx);
}

/* ---- atributos de vértice ----------------------------------------------------------------------- */

VertexAttrib *attrib(uint32_t index) { return index < 16 ? &S().attribs[index] : nullptr; }

void s_glEnableVertexAttribArray(CpuCtx *ctx) {
    Lock g(S().mu);
    if (VertexAttrib *a = attrib(u32(a0(ctx)))) a->enabled = true;
    ret(ctx);
}
void s_glDisableVertexAttribArray(CpuCtx *ctx) {
    Lock g(S().mu);
    if (VertexAttrib *a = attrib(u32(a0(ctx)))) a->enabled = false;
    ret(ctx);
}

/* glVertexAttribPointer(index, size, type, normalized, stride, pointer) */
void s_glVertexAttribPointer(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    if (VertexAttrib *a = attrib(u32(a0(ctx)))) {
        a->size = i32(a1(ctx));
        a->type = u32(a2(ctx));
        a->normalized = (a3(ctx) & 0xFF) != 0;
        a->stride = i32(a4(ctx));
        a->pointer = a5(ctx);
        a->integer = false;
        auto it = s.buffer_binding.find(GL_ARRAY_BUFFER);
        a->buffer = it == s.buffer_binding.end() ? 0 : it->second;
    }
    ret(ctx);
}
/* glVertexAttribIPointer(index, size, type, stride, pointer) */
void s_glVertexAttribIPointer(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    if (VertexAttrib *a = attrib(u32(a0(ctx)))) {
        a->size = i32(a1(ctx));
        a->type = u32(a2(ctx));
        a->normalized = false;
        a->stride = i32(a3(ctx));
        a->pointer = a4(ctx);
        a->integer = true;
        auto it = s.buffer_binding.find(GL_ARRAY_BUFFER);
        a->buffer = it == s.buffer_binding.end() ? 0 : it->second;
    }
    ret(ctx);
}
/* glVertexAttribDivisorARB(index, divisor) */
void s_glVertexAttribDivisor(CpuCtx *ctx) {
    Lock g(S().mu);
    if (VertexAttrib *a = attrib(u32(a0(ctx)))) a->divisor = u32(a1(ctx));
    ret(ctx);
}

/* glGetVertexAttrib{d,f,i,Ii,Iui}v(GLuint index, GLenum pname, T *params) */
template <Out O>
void s_glGetVertexAttribv(CpuCtx *ctx) {
    GlState &s = S();
    const uint32_t pname = u32(a1(ctx));
    const uint64_t dst = a2(ctx);
    Lock g(s.mu);
    const VertexAttrib *a = attrib(u32(a0(ctx)));
    if (!a) {
        put(O, dst, 0, 0);
        return ret(ctx);
    }
    switch (pname) {
    case GL_CURRENT_VERTEX_ATTRIB:
        for (uint32_t i = 0; i < 4; ++i) put(O, dst, i, a->current[i]);
        break;
    case GL_VERTEX_ATTRIB_ARRAY_ENABLED: put(O, dst, 0, a->enabled ? 1 : 0); break;
    case GL_VERTEX_ATTRIB_ARRAY_SIZE: put(O, dst, 0, a->size); break;
    case GL_VERTEX_ATTRIB_ARRAY_STRIDE: put(O, dst, 0, a->stride); break;
    case GL_VERTEX_ATTRIB_ARRAY_TYPE: put(O, dst, 0, a->type); break;
    case GL_VERTEX_ATTRIB_ARRAY_NORMALIZED: put(O, dst, 0, a->normalized ? 1 : 0); break;
    case GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING: put(O, dst, 0, a->buffer); break;
    case GL_VERTEX_ATTRIB_ARRAY_INTEGER: put(O, dst, 0, a->integer ? 1 : 0); break;
    case GL_VERTEX_ATTRIB_ARRAY_DIVISOR: put(O, dst, 0, a->divisor); break;
    default: put(O, dst, 0, 0); break;
    }
    ret(ctx);
}

/* void glGetVertexAttribPointerv(GLuint index, GLenum pname, void **pointer) */
void s_glGetVertexAttribPointerv(CpuCtx *ctx) {
    GlState &s = S();
    Lock g(s.mu);
    const VertexAttrib *a = attrib(u32(a0(ctx)));
    if (a2(ctx)) store<uint64_t>(a2(ctx), a && u32(a1(ctx)) == GL_VERTEX_ATTRIB_ARRAY_POINTER ? a->pointer : 0);
    ret(ctx);
}

/* ---- sync / fences / queries -------------------------------------------------------------------- */

/* GLenum glClientWaitSync(GLsync, GLbitfield, GLuint64) */
void s_glClientWaitSync(CpuCtx *ctx) { ret_u32(ctx, GL_ALREADY_SIGNALED); }

/* void glGetSynciv(GLsync sync, GLenum pname, GLsizei bufSize, GLsizei *length, GLint *values) */
void s_glGetSynciv(CpuCtx *ctx) {
    int32_t v = 0;
    switch (u32(a1(ctx))) {
    case GL_OBJECT_TYPE: v = GL_SYNC_FENCE; break;
    case GL_SYNC_STATUS: v = GL_SIGNALED; break;
    case GL_SYNC_CONDITION: v = GL_SYNC_GPU_COMMANDS_COMPLETE; break;
    case GL_SYNC_FLAGS: v = 0; break;
    default: v = 0; break;
    }
    const bool room = a4(ctx) && i32(a2(ctx)) >= 1;
    if (room) store<int32_t>(a4(ctx), v);
    if (a3(ctx)) store<int32_t>(a3(ctx), room ? 1 : 0);
    ret(ctx);
}

/* GLboolean glTestFenceAPPLE(GLuint) / glTestObjectAPPLE(GLenum, GLuint): já concluído. */
void s_gl_true(CpuCtx *ctx) { ret_u32(ctx, GL_TRUE); }

/* glGetQueryObject{iv,uiv,i64v,ui64v}(GLuint id, GLenum pname, T *params) */
template <Out O>
void s_glGetQueryObjectv(CpuCtx *ctx) {
    put(O, a2(ctx), 0, u32(a1(ctx)) == GL_QUERY_RESULT_AVAILABLE ? 1 : 0); // GL_QUERY_RESULT → 0
    ret(ctx);
}
/* glGetQueryiv(GLenum target, GLenum pname, GLint *params) */
void s_glGetQueryiv(CpuCtx *ctx) {
    put(Out::I32, a2(ctx), 0, u32(a1(ctx)) == GL_QUERY_COUNTER_BITS ? 64 : 0);
    ret(ctx);
}

/* void glGetMultisamplefv(GLenum pname, GLuint index, GLfloat *val) */
void s_glGetMultisamplefv(CpuCtx *ctx) {
    put(Out::F32, a2(ctx), 0, 0.5);
    put(Out::F32, a2(ctx), 1, 0.5);
    ret(ctx);
}

/* ---- CGL ---------------------------------------------------------------------------------------- */

struct CglObjects {
    alignas(16) uint8_t context[256]{};
    alignas(16) uint8_t renderer_info[64]{};
    alignas(16) uint8_t pixel_format[64]{};
    std::atomic<uint64_t> current{0};
    std::atomic<int32_t> swap_interval{1};
};
CglObjects &cgl() {
    static CglObjects *o = new CglObjects();
    return *o;
}

/* CGLError CGLQueryRendererInfo(GLuint display_mask, CGLRendererInfoObj *rend, GLint *nrend) */
void s_CGLQueryRendererInfo(CpuCtx *ctx) {
    if (a1(ctx)) store<uint64_t>(a1(ctx), addr(cgl().renderer_info));
    if (a2(ctx)) store<int32_t>(a2(ctx), 1);
    ret_u32(ctx, kCGLNoError);
}

/* CGLError CGLDescribeRenderer(CGLRendererInfoObj obj, GLint rend_num, CGLRendererProperty prop, GLint *value) */
void s_CGLDescribeRenderer(CpuCtx *ctx) {
    int32_t v = 0;
    switch (u32(a2(ctx))) {
    case kCGLRPRendererCount: v = 1; break;
    case kCGLRPRendererID: v = static_cast<int32_t>(kRendererID); break;
    case kCGLRPAccelerated: case kCGLRPOnline: case kCGLRPCompliant: case kCGLRPWindow: case kCGLRPBackingStore:
    case kCGLRPMPSafe: case kCGLRPMultiScreen: case kCGLRPGPUVertProcCapable: case kCGLRPGPUFragProcCapable:
    case kCGLRPOffScreen: case kCGLRPFullScreen: v = 1; break;
    case kCGLRPRobust: v = 0; break;
    case kCGLRPDisplayMask: v = 1; break;
    case kCGLRPVideoMemory: case kCGLRPTextureMemory: v = static_cast<int32_t>(std::min<uint64_t>(kVramMB << 20, 0x7FFFFFFF)); break;
    case kCGLRPVideoMemoryMegabytes: case kCGLRPTextureMemoryMegabytes: v = static_cast<int32_t>(kVramMB); break;
    case kCGLRPMajorGLVersion: v = 3; break;
    case kCGLRPMaxSampleBuffers: v = 1; break;
    case kCGLRPMaxSamples: v = 8; break;
    default: v = 0; break;
    }
    if (a3(ctx)) store<int32_t>(a3(ctx), v);
    ret_u32(ctx, kCGLNoError);
}

void s_CGLDestroyRendererInfo(CpuCtx *ctx) { ret_u32(ctx, kCGLNoError); }
void s_CGLFlushDrawable(CpuCtx *ctx) { ret_u32(ctx, kCGLNoError); }
void s_CGLLockContext(CpuCtx *ctx) { ret_u32(ctx, kCGLNoError); }
void s_CGLUnlockContext(CpuCtx *ctx) { ret_u32(ctx, kCGLNoError); }

/* CGLContextObj CGLGetCurrentContext(void): o último ligado ou o contexto virtual (nunca nulo). */
void s_CGLGetCurrentContext(CpuCtx *ctx) {
    const uint64_t c = cgl().current.load();
    ret_ptr(ctx, c ? c : addr(cgl().context));
}
/* CGLError CGLSetCurrentContext(CGLContextObj ctx) */
void s_CGLSetCurrentContext(CpuCtx *ctx) {
    cgl().current.store(a0(ctx));
    ret_u32(ctx, kCGLNoError);
}
/* CGLError CGLGetParameter(CGLContextObj ctx, CGLContextParameter pname, GLint *params) */
void s_CGLGetParameter(CpuCtx *ctx) {
    const uint64_t p = a2(ctx);
    if (p) {
        switch (u32(a1(ctx))) {
        case kCGLCPSwapInterval: store<int32_t>(p, cgl().swap_interval.load()); break;
        case kCGLCPSurfaceBackingSize:
            store<int32_t>(p, static_cast<int32_t>(kVirtualWidth));
            store<int32_t>(p + 4, static_cast<int32_t>(kVirtualHeight));
            break;
        case kCGLCPHasDrawable: case kCGLCPSurfaceOpacity: case kCGLCPGPUVertexProcessing: case kCGLCPGPUFragmentProcessing:
            store<int32_t>(p, 1);
            break;
        case kCGLCPCurrentRendererID: store<int32_t>(p, static_cast<int32_t>(kRendererID)); break;
        default: store<int32_t>(p, 0); break;
        }
    }
    ret_u32(ctx, kCGLNoError);
}

/* ---- no-op genérico ----------------------------------------------------------------------------- */

void s_gl_noop(CpuCtx *ctx) { ret(ctx); }

constexpr Entry kGl[] = {
    // CGL
    SC_SHIM("_CGLDescribeRenderer", s_CGLDescribeRenderer),
    SC_SHIM("_CGLDestroyRendererInfo", s_CGLDestroyRendererInfo),
    SC_SHIM("_CGLFlushDrawable", s_CGLFlushDrawable),
    SC_SHIM("_CGLGetCurrentContext", s_CGLGetCurrentContext),
    SC_SHIM("_CGLGetParameter", s_CGLGetParameter),
    SC_SHIM("_CGLLockContext", s_CGLLockContext),
    SC_SHIM("_CGLQueryRendererInfo", s_CGLQueryRendererInfo),
    SC_SHIM("_CGLSetCurrentContext", s_CGLSetCurrentContext),
    SC_SHIM("_CGLUnlockContext", s_CGLUnlockContext),
    // erros, strings, consultas de estado
    SC_SHIM("_glGetError", s_glGetError),
    SC_SHIM("_glCheckFramebufferStatus", s_glCheckFramebufferStatus),
    SC_SHIM("_glGetString", s_glGetString),
    SC_SHIM("_glGetStringi", s_glGetStringi),
    SC_SHIM("_glGetIntegerv", s_get_v<Out::I32>),
    SC_SHIM("_glGetInteger64v", s_get_v<Out::I64>),
    SC_SHIM("_glGetFloatv", s_get_v<Out::F32>),
    SC_SHIM("_glGetDoublev", s_get_v<Out::F64>),
    SC_SHIM("_glGetBooleanv", s_get_v<Out::BOOL>),
    SC_SHIM("_glGetIntegeri_v", s_get_i_v<Out::I32>),
    SC_SHIM("_glGetInteger64i_v", s_get_i_v<Out::I64>),
    SC_SHIM("_glGetBooleani_v", s_get_i_v<Out::BOOL>),
    SC_SHIM("_glGetMultisamplefv", s_glGetMultisamplefv),
    // geradores / delete / is
    SC_SHIM("_glGenTextures", s_glGenTextures),
    SC_SHIM("_glGenBuffers", s_glGenBuffers),
    SC_SHIM("_glGenFramebuffers", s_glGenFramebuffers),
    SC_SHIM("_glGenRenderbuffers", s_glGenRenderbuffers),
    SC_SHIM("_glGenVertexArrays", s_glGenVertexArrays),
    SC_SHIM("_glGenQueries", s_glGenQueries),
    SC_SHIM("_glGenFencesAPPLE", s_glGenFencesAPPLE),
    SC_SHIM("_glCreateShader", s_glCreateShader),
    SC_SHIM("_glCreateProgram", s_glCreateProgram),
    SC_SHIM("_glFenceSync", s_glFenceSync),
    SC_SHIM("_glDeleteTextures", s_glDeleteTextures),
    SC_SHIM("_glDeleteBuffers", s_glDeleteBuffers),
    SC_SHIM("_glDeleteFramebuffers", s_glDeleteFramebuffers),
    SC_SHIM("_glDeleteRenderbuffers", s_glDeleteRenderbuffers),
    SC_SHIM("_glDeleteVertexArrays", s_glDeleteVertexArrays),
    SC_SHIM("_glDeleteQueries", s_glDeleteQueries),
    SC_SHIM("_glDeleteFencesAPPLE", s_glDeleteFencesAPPLE),
    SC_SHIM("_glDeleteShader", s_glDeleteShader),
    SC_SHIM("_glDeleteProgram", s_glDeleteProgram),
    SC_SHIM("_glDeleteSync", s_glDeleteSync),
    SC_SHIM("_glIsTexture", s_is<K_TEXTURE>),
    SC_SHIM("_glIsBuffer", s_is<K_BUFFER>),
    SC_SHIM("_glIsFramebuffer", s_is<K_FRAMEBUFFER>),
    SC_SHIM("_glIsRenderbuffer", s_is<K_RENDERBUFFER>),
    SC_SHIM("_glIsVertexArray", s_is<K_VAO>),
    SC_SHIM("_glIsQuery", s_is<K_QUERY>),
    SC_SHIM("_glIsFenceAPPLE", s_is<K_FENCE>),
    SC_SHIM("_glIsShader", s_glIsShader),
    SC_SHIM("_glIsProgram", s_glIsProgram),
    SC_SHIM("_glIsSync", s_glIsSync),
    // bind / enable
    SC_SHIM("_glBindBuffer", s_glBindBuffer),
    SC_SHIM("_glBindBufferBase", s_glBindBufferIndexed),
    SC_SHIM("_glBindBufferRange", s_glBindBufferIndexed),
    SC_SHIM("_glBindTexture", s_glBindTexture),
    SC_SHIM("_glActiveTexture", s_glActiveTexture),
    SC_SHIM("_glBindFramebuffer", s_glBindFramebuffer),
    SC_SHIM("_glBindRenderbuffer", s_glBindRenderbuffer),
    SC_SHIM("_glBindVertexArray", s_glBindVertexArray),
    SC_SHIM("_glUseProgram", s_glUseProgram),
    SC_SHIM("_glBeginQuery", s_glBeginQuery),
    SC_SHIM("_glSetFenceAPPLE", s_glSetFenceAPPLE),
    SC_SHIM("_glEnable", s_glEnable),
    SC_SHIM("_glDisable", s_glDisable),
    SC_SHIM("_glIsEnabled", s_glIsEnabled),
    SC_SHIM("_glEnablei", s_glEnablei),
    SC_SHIM("_glDisablei", s_glDisablei),
    SC_SHIM("_glIsEnabledi", s_glIsEnabledi),
    SC_SHIM("_glPixelStorei", s_glPixelStorei),
    SC_SHIM("_glPixelStoref", s_glPixelStoref),
    SC_SHIM("_glViewport", s_glViewport),
    SC_SHIM("_glScissor", s_glScissor),
    // buffers
    SC_SHIM("_glBufferData", s_glBufferData),
    SC_SHIM("_glBufferSubData", s_glBufferSubData),
    SC_SHIM("_glGetBufferSubData", s_glGetBufferSubData),
    SC_SHIM("_glCopyBufferSubData", s_glCopyBufferSubData),
    SC_SHIM("_glMapBuffer", s_glMapBuffer),
    SC_SHIM("_glMapBufferRange", s_glMapBufferRange),
    SC_SHIM("_glUnmapBuffer", s_glUnmapBuffer),
    SC_SHIM("_glGetBufferParameteriv", s_glGetBufferParameteriv),
    SC_SHIM("_glGetBufferParameteri64v", s_glGetBufferParameteri64v),
    SC_SHIM("_glGetBufferPointerv", s_glGetBufferPointerv),
    // shaders / programas
    SC_SHIM("_glShaderSource", s_glShaderSource),
    SC_SHIM("_glGetShaderSource", s_glGetShaderSource),
    SC_SHIM("_glAttachShader", s_glAttachShader),
    SC_SHIM("_glDetachShader", s_glDetachShader),
    SC_SHIM("_glGetAttachedShaders", s_glGetAttachedShaders),
    SC_SHIM("_glGetShaderiv", s_glGetShaderiv),
    SC_SHIM("_glGetProgramiv", s_glGetProgramiv),
    SC_SHIM("_glGetShaderInfoLog", s_glGetInfoLog),
    SC_SHIM("_glGetProgramInfoLog", s_glGetInfoLog),
    SC_SHIM("_glBindAttribLocation", s_glBindAttribLocation),
    SC_SHIM("_glGetUniformLocation", s_glGetUniformLocation),
    SC_SHIM("_glGetAttribLocation", s_glGetAttribLocation),
    SC_SHIM("_glGetFragDataLocation", s_glGetFragDataLocation),
    SC_SHIM("_glGetUniformBlockIndex", s_glGetUniformBlockIndex),
    SC_SHIM("_glGetUniformIndices", s_glGetUniformIndices),
    SC_SHIM("_glGetActiveAttrib", s_glGetActiveVar),
    SC_SHIM("_glGetActiveUniform", s_glGetActiveVar),
    SC_SHIM("_glGetTransformFeedbackVarying", s_glGetActiveVar),
    SC_SHIM("_glGetActiveUniformBlockName", s_glGetActiveName),
    SC_SHIM("_glGetActiveUniformName", s_glGetActiveName),
    SC_SHIM("_glGetActiveUniformBlockiv", s_glGetActiveUniformBlockiv),
    SC_SHIM("_glGetActiveUniformsiv", s_glGetActiveUniformsiv),
    // uniforms
    SC_SHIM("_glUniform1f", s_glUniformNf<1>),
    SC_SHIM("_glUniform2f", s_glUniformNf<2>),
    SC_SHIM("_glUniform3f", s_glUniformNf<3>),
    SC_SHIM("_glUniform4f", s_glUniformNf<4>),
    SC_SHIM("_glUniform1i", s_glUniformNi<1>),
    SC_SHIM("_glUniform2i", s_glUniformNi<2>),
    SC_SHIM("_glUniform3i", s_glUniformNi<3>),
    SC_SHIM("_glUniform4i", s_glUniformNi<4>),
    SC_SHIM("_glUniform1ui", s_glUniformNi<1>),
    SC_SHIM("_glUniform2ui", s_glUniformNi<2>),
    SC_SHIM("_glUniform3ui", s_glUniformNi<3>),
    SC_SHIM("_glUniform4ui", s_glUniformNi<4>),
    SC_SHIM("_glUniform1fv", s_glUniformNv<1>),
    SC_SHIM("_glUniform2fv", s_glUniformNv<2>),
    SC_SHIM("_glUniform3fv", s_glUniformNv<3>),
    SC_SHIM("_glUniform4fv", s_glUniformNv<4>),
    SC_SHIM("_glUniform1iv", s_glUniformNv<1>),
    SC_SHIM("_glUniform2iv", s_glUniformNv<2>),
    SC_SHIM("_glUniform3iv", s_glUniformNv<3>),
    SC_SHIM("_glUniform4iv", s_glUniformNv<4>),
    SC_SHIM("_glUniform1uiv", s_glUniformNv<1>),
    SC_SHIM("_glUniform2uiv", s_glUniformNv<2>),
    SC_SHIM("_glUniform3uiv", s_glUniformNv<3>),
    SC_SHIM("_glUniform4uiv", s_glUniformNv<4>),
    SC_SHIM("_glUniformMatrix2fv", s_glUniformMatrixv<4>),
    SC_SHIM("_glUniformMatrix3fv", s_glUniformMatrixv<9>),
    SC_SHIM("_glUniformMatrix4fv", s_glUniformMatrixv<16>),
    SC_SHIM("_glUniformMatrix2x3fv", s_glUniformMatrixv<6>),
    SC_SHIM("_glUniformMatrix3x2fv", s_glUniformMatrixv<6>),
    SC_SHIM("_glUniformMatrix2x4fv", s_glUniformMatrixv<8>),
    SC_SHIM("_glUniformMatrix4x2fv", s_glUniformMatrixv<8>),
    SC_SHIM("_glUniformMatrix3x4fv", s_glUniformMatrixv<12>),
    SC_SHIM("_glUniformMatrix4x3fv", s_glUniformMatrixv<12>),
    SC_SHIM("_glGetUniformfv", s_glGetUniformv<true>),
    SC_SHIM("_glGetUniformiv", s_glGetUniformv<false>),
    SC_SHIM("_glGetUniformuiv", s_glGetUniformv<false>),
    // texturas / renderbuffers / framebuffers
    SC_SHIM("_glTexImage1D", s_glTexImage1D),
    SC_SHIM("_glTexImage2D", s_glTexImage2D),
    SC_SHIM("_glTexImage3D", s_glTexImage3D),
    SC_SHIM("_glTexImage2DMultisample", s_glTexImage2DMultisample),
    SC_SHIM("_glTexImage3DMultisample", s_glTexImage3DMultisample),
    SC_SHIM("_glCompressedTexImage1D", s_glCompressedTexImage1D),
    SC_SHIM("_glCompressedTexImage2D", s_glCompressedTexImage2D),
    SC_SHIM("_glCompressedTexImage3D", s_glCompressedTexImage3D),
    SC_SHIM("_glCopyTexImage1D", s_glCopyTexImage1D),
    SC_SHIM("_glCopyTexImage2D", s_glCopyTexImage2D),
    SC_SHIM("_glGetTexLevelParameteriv", s_glGetTexLevelParameterv<Out::I32>),
    SC_SHIM("_glGetTexLevelParameterfv", s_glGetTexLevelParameterv<Out::F32>),
    SC_SHIM("_glGetCompressedTexImage", s_glGetCompressedTexImage),
    SC_SHIM("_glTexParameteri", s_glTexParameteri),
    SC_SHIM("_glTexParameterf", s_glTexParameterf),
    SC_SHIM("_glTexParameteriv", s_glTexParameterv<int32_t>),
    SC_SHIM("_glTexParameterfv", s_glTexParameterv<float>),
    SC_SHIM("_glTexParameterIiv", s_glTexParameterv<int32_t>),
    SC_SHIM("_glTexParameterIuiv", s_glTexParameterv<uint32_t>),
    SC_SHIM("_glGetTexParameteriv", s_glGetTexParameterv<Out::I32>),
    SC_SHIM("_glGetTexParameterfv", s_glGetTexParameterv<Out::F32>),
    SC_SHIM("_glGetTexParameterIiv", s_glGetTexParameterv<Out::I32>),
    SC_SHIM("_glGetTexParameterIuiv", s_glGetTexParameterv<Out::I32>),
    SC_SHIM("_glRenderbufferStorage", s_glRenderbufferStorage),
    SC_SHIM("_glRenderbufferStorageMultisample", s_glRenderbufferStorageMultisample),
    SC_SHIM("_glGetRenderbufferParameteriv", s_glGetRenderbufferParameteriv),
    SC_SHIM("_glGetFramebufferAttachmentParameteriv", s_glGetFramebufferAttachmentParameteriv),
    // atributos de vértice
    SC_SHIM("_glEnableVertexAttribArray", s_glEnableVertexAttribArray),
    SC_SHIM("_glDisableVertexAttribArray", s_glDisableVertexAttribArray),
    SC_SHIM("_glVertexAttribPointer", s_glVertexAttribPointer),
    SC_SHIM("_glVertexAttribIPointer", s_glVertexAttribIPointer),
    SC_SHIM("_glVertexAttribDivisorARB", s_glVertexAttribDivisor),
    SC_SHIM("_glGetVertexAttribdv", s_glGetVertexAttribv<Out::F64>),
    SC_SHIM("_glGetVertexAttribfv", s_glGetVertexAttribv<Out::F32>),
    SC_SHIM("_glGetVertexAttribiv", s_glGetVertexAttribv<Out::I32>),
    SC_SHIM("_glGetVertexAttribIiv", s_glGetVertexAttribv<Out::I32>),
    SC_SHIM("_glGetVertexAttribIuiv", s_glGetVertexAttribv<Out::I32>),
    SC_SHIM("_glGetVertexAttribPointerv", s_glGetVertexAttribPointerv),
    // sync / fences / queries
    SC_SHIM("_glClientWaitSync", s_glClientWaitSync),
    SC_SHIM("_glGetSynciv", s_glGetSynciv),
    SC_SHIM("_glTestFenceAPPLE", s_gl_true),
    SC_SHIM("_glTestObjectAPPLE", s_gl_true),
    SC_SHIM("_glGetQueryObjectiv", s_glGetQueryObjectv<Out::I32>),
    SC_SHIM("_glGetQueryObjectuiv", s_glGetQueryObjectv<Out::I32>),
    SC_SHIM("_glGetQueryObjecti64v", s_glGetQueryObjectv<Out::I64>),
    SC_SHIM("_glGetQueryObjectui64v", s_glGetQueryObjectv<Out::I64>),
    SC_SHIM("_glGetQueryiv", s_glGetQueryiv),
    // no-op (draw, estado fixo, cópias para a GPU, leituras sem dados): só o `ret`
    SC_SHIM("_glBeginConditionalRender", s_gl_noop),
    SC_SHIM("_glBeginTransformFeedback", s_gl_noop),
    SC_SHIM("_glBindFragDataLocation", s_gl_noop),
    SC_SHIM("_glBlendColor", s_gl_noop),
    SC_SHIM("_glBlendEquation", s_gl_noop),
    SC_SHIM("_glBlendEquationSeparate", s_gl_noop),
    SC_SHIM("_glBlendFunc", s_gl_noop),
    SC_SHIM("_glBlendFuncSeparate", s_gl_noop),
    SC_SHIM("_glBlitFramebuffer", s_gl_noop),
    SC_SHIM("_glClampColor", s_gl_noop),
    SC_SHIM("_glClear", s_gl_noop),
    SC_SHIM("_glClearBufferfi", s_gl_noop),
    SC_SHIM("_glClearBufferfv", s_gl_noop),
    SC_SHIM("_glClearBufferiv", s_gl_noop),
    SC_SHIM("_glClearBufferuiv", s_gl_noop),
    SC_SHIM("_glClearColor", s_gl_noop),
    SC_SHIM("_glClearDepth", s_gl_noop),
    SC_SHIM("_glClearStencil", s_gl_noop),
    SC_SHIM("_glColorMask", s_gl_noop),
    SC_SHIM("_glColorMaski", s_gl_noop),
    SC_SHIM("_glCompileShader", s_gl_noop),
    SC_SHIM("_glCompressedTexSubImage1D", s_gl_noop),
    SC_SHIM("_glCompressedTexSubImage2D", s_gl_noop),
    SC_SHIM("_glCompressedTexSubImage3D", s_gl_noop),
    SC_SHIM("_glCopyTexSubImage1D", s_gl_noop),
    SC_SHIM("_glCopyTexSubImage2D", s_gl_noop),
    SC_SHIM("_glCopyTexSubImage3D", s_gl_noop),
    SC_SHIM("_glCullFace", s_gl_noop),
    SC_SHIM("_glDepthFunc", s_gl_noop),
    SC_SHIM("_glDepthMask", s_gl_noop),
    SC_SHIM("_glDepthRange", s_gl_noop),
    SC_SHIM("_glDrawArrays", s_gl_noop),
    SC_SHIM("_glDrawArraysInstanced", s_gl_noop),
    SC_SHIM("_glDrawBuffer", s_gl_noop),
    SC_SHIM("_glDrawBuffers", s_gl_noop),
    SC_SHIM("_glDrawElements", s_gl_noop),
    SC_SHIM("_glDrawElementsBaseVertex", s_gl_noop),
    SC_SHIM("_glDrawElementsInstanced", s_gl_noop),
    SC_SHIM("_glDrawElementsInstancedBaseVertex", s_gl_noop),
    SC_SHIM("_glDrawRangeElements", s_gl_noop),
    SC_SHIM("_glDrawRangeElementsBaseVertex", s_gl_noop),
    SC_SHIM("_glEndConditionalRender", s_gl_noop),
    SC_SHIM("_glEndQuery", s_gl_noop),
    SC_SHIM("_glEndTransformFeedback", s_gl_noop),
    SC_SHIM("_glFinish", s_gl_noop),
    SC_SHIM("_glFinishFenceAPPLE", s_gl_noop),
    SC_SHIM("_glFinishObjectAPPLE", s_gl_noop),
    SC_SHIM("_glFlush", s_gl_noop),
    SC_SHIM("_glFlushMappedBufferRange", s_gl_noop),
    SC_SHIM("_glFramebufferRenderbuffer", s_gl_noop),
    SC_SHIM("_glFramebufferTexture", s_gl_noop),
    SC_SHIM("_glFramebufferTexture1D", s_gl_noop),
    SC_SHIM("_glFramebufferTexture2D", s_gl_noop),
    SC_SHIM("_glFramebufferTexture3D", s_gl_noop),
    SC_SHIM("_glFramebufferTextureLayer", s_gl_noop),
    SC_SHIM("_glFrontFace", s_gl_noop),
    SC_SHIM("_glGenerateMipmap", s_gl_noop),
    SC_SHIM("_glGetTexImage", s_gl_noop),
    SC_SHIM("_glHint", s_gl_noop),
    SC_SHIM("_glLineWidth", s_gl_noop),
    SC_SHIM("_glLinkProgram", s_gl_noop),
    SC_SHIM("_glLogicOp", s_gl_noop),
    SC_SHIM("_glMultiDrawArrays", s_gl_noop),
    SC_SHIM("_glMultiDrawElements", s_gl_noop),
    SC_SHIM("_glMultiDrawElementsBaseVertex", s_gl_noop),
    SC_SHIM("_glPointParameterf", s_gl_noop),
    SC_SHIM("_glPointParameterfv", s_gl_noop),
    SC_SHIM("_glPointParameteri", s_gl_noop),
    SC_SHIM("_glPointParameteriv", s_gl_noop),
    SC_SHIM("_glPointSize", s_gl_noop),
    SC_SHIM("_glPolygonMode", s_gl_noop),
    SC_SHIM("_glPolygonOffset", s_gl_noop),
    SC_SHIM("_glPrimitiveRestartIndex", s_gl_noop),
    SC_SHIM("_glProvokingVertex", s_gl_noop),
    SC_SHIM("_glQueryCounter", s_gl_noop),
    SC_SHIM("_glReadBuffer", s_gl_noop),
    SC_SHIM("_glReadPixels", s_gl_noop),
    SC_SHIM("_glSampleCoverage", s_gl_noop),
    SC_SHIM("_glSampleMaski", s_gl_noop),
    SC_SHIM("_glStencilFunc", s_gl_noop),
    SC_SHIM("_glStencilFuncSeparate", s_gl_noop),
    SC_SHIM("_glStencilMask", s_gl_noop),
    SC_SHIM("_glStencilMaskSeparate", s_gl_noop),
    SC_SHIM("_glStencilOp", s_gl_noop),
    SC_SHIM("_glStencilOpSeparate", s_gl_noop),
    SC_SHIM("_glTexBuffer", s_gl_noop),
    SC_SHIM("_glTexSubImage1D", s_gl_noop),
    SC_SHIM("_glTexSubImage2D", s_gl_noop),
    SC_SHIM("_glTexSubImage3D", s_gl_noop),
    SC_SHIM("_glTransformFeedbackVaryings", s_gl_noop),
    SC_SHIM("_glUniformBlockBinding", s_gl_noop),
    SC_SHIM("_glValidateProgram", s_gl_noop),
    SC_SHIM("_glVertexAttrib1d", s_gl_noop),
    SC_SHIM("_glVertexAttrib1dv", s_gl_noop),
    SC_SHIM("_glVertexAttrib1f", s_gl_noop),
    SC_SHIM("_glVertexAttrib1fv", s_gl_noop),
    SC_SHIM("_glVertexAttrib1s", s_gl_noop),
    SC_SHIM("_glVertexAttrib1sv", s_gl_noop),
    SC_SHIM("_glVertexAttrib2d", s_gl_noop),
    SC_SHIM("_glVertexAttrib2dv", s_gl_noop),
    SC_SHIM("_glVertexAttrib2f", s_gl_noop),
    SC_SHIM("_glVertexAttrib2fv", s_gl_noop),
    SC_SHIM("_glVertexAttrib2s", s_gl_noop),
    SC_SHIM("_glVertexAttrib2sv", s_gl_noop),
    SC_SHIM("_glVertexAttrib3d", s_gl_noop),
    SC_SHIM("_glVertexAttrib3dv", s_gl_noop),
    SC_SHIM("_glVertexAttrib3f", s_gl_noop),
    SC_SHIM("_glVertexAttrib3fv", s_gl_noop),
    SC_SHIM("_glVertexAttrib3s", s_gl_noop),
    SC_SHIM("_glVertexAttrib3sv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4Nbv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4Niv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4Nsv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4Nub", s_gl_noop),
    SC_SHIM("_glVertexAttrib4Nubv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4Nuiv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4Nusv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4bv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4d", s_gl_noop),
    SC_SHIM("_glVertexAttrib4dv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4f", s_gl_noop),
    SC_SHIM("_glVertexAttrib4fv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4iv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4s", s_gl_noop),
    SC_SHIM("_glVertexAttrib4sv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4ubv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4uiv", s_gl_noop),
    SC_SHIM("_glVertexAttrib4usv", s_gl_noop),
    SC_SHIM("_glVertexAttribI1i", s_gl_noop),
    SC_SHIM("_glVertexAttribI1iv", s_gl_noop),
    SC_SHIM("_glVertexAttribI1ui", s_gl_noop),
    SC_SHIM("_glVertexAttribI1uiv", s_gl_noop),
    SC_SHIM("_glVertexAttribI2i", s_gl_noop),
    SC_SHIM("_glVertexAttribI2iv", s_gl_noop),
    SC_SHIM("_glVertexAttribI2ui", s_gl_noop),
    SC_SHIM("_glVertexAttribI2uiv", s_gl_noop),
    SC_SHIM("_glVertexAttribI3i", s_gl_noop),
    SC_SHIM("_glVertexAttribI3iv", s_gl_noop),
    SC_SHIM("_glVertexAttribI3ui", s_gl_noop),
    SC_SHIM("_glVertexAttribI3uiv", s_gl_noop),
    SC_SHIM("_glVertexAttribI4bv", s_gl_noop),
    SC_SHIM("_glVertexAttribI4i", s_gl_noop),
    SC_SHIM("_glVertexAttribI4iv", s_gl_noop),
    SC_SHIM("_glVertexAttribI4sv", s_gl_noop),
    SC_SHIM("_glVertexAttribI4ubv", s_gl_noop),
    SC_SHIM("_glVertexAttribI4ui", s_gl_noop),
    SC_SHIM("_glVertexAttribI4uiv", s_gl_noop),
    SC_SHIM("_glVertexAttribI4usv", s_gl_noop),
    SC_SHIM("_glWaitSync", s_gl_noop),
};

} // namespace

std::span<const Entry> table_gl() { return kGl; }

} // namespace sc_shim

void sc_gl_noop_reset() {
    using namespace sc_shim;
    {
        Lock g(S().mu);
        S().reset();
    }
    cgl().current.store(0);
    cgl().swap_interval.store(1);
}
