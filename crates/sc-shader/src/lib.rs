//! Clean-room GLSL 150 -> Vulkan GLSL 450 canonicalizer + `naga` validator + uniform reflector.
//!
//! Converts SimCity's runtime-generated OpenGL 3.2 Core (`#version 150`) vertex and fragment shaders
//! into valid `naga::Module` IR (and optional WGSL text) suitable for `wgpu` on Metal, Vulkan, and DX12.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::fmt;

pub use naga::ShaderStage;

/// Binding information for a uniform member inside the gathered `_ScUniforms` std140 UBO (`set=0, binding=0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniformField {
    pub name: String,
    pub offset: u32,
    pub size: u32,
}

/// Binding information for a texture+sampler pair in `set=1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplerBinding {
    pub name: String,
    pub glsl_type: String,
    pub texture_binding: u32,
    pub sampler_binding: u32,
}

/// Complete compiled & reflected shader artifact ready for `wgpu::Device::create_shader_module`.
#[derive(Debug)]
pub struct CompiledShader {
    pub stage: ShaderStage,
    pub canonical_glsl: String,
    pub module: naga::Module,
    pub info: naga::valid::ModuleInfo,
    pub uniform_block_size: u32,
    pub uniforms: Vec<UniformField>,
    pub samplers: Vec<SamplerBinding>,
    pub attrib_locations: BTreeMap<String, u32>,
    pub frag_outputs: BTreeMap<String, u32>,
}

impl CompiledShader {
    /// Emits human-readable WGSL for debugging (`--dump-wgsl`) or verification.
    pub fn to_wgsl(&self) -> Result<String, ShaderError> {
        naga::back::wgsl::write_string(&self.module, &self.info, naga::back::wgsl::WriterFlags::empty())
            .map_err(|e| ShaderError::WgslWrite(e.to_string()))
    }
}

#[derive(Debug, Clone)]
pub enum ShaderError {
    Parse { errors: String, canonical_glsl: String },
    Validate { error: String, canonical_glsl: String },
    WgslWrite(String),
}

impl fmt::Display for ShaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse { errors, .. } => write!(f, "naga GLSL parse error:\n{errors}"),
            Self::Validate { error, .. } => write!(f, "naga validate error:\n{error}"),
            Self::WgslWrite(e) => write!(f, "WGSL write error: {e}"),
        }
    }
}

impl std::error::Error for ShaderError {}

/// Standard deterministic location assignments for SimCity vertex attributes & varyings.
fn default_vertex_in_loc(name: &str, next: &mut u32) -> u32 {
    match name {
        "position" => 0,
        "normal" => 1,
        "tangent" => 2,
        "tangent1" => 3,
        "color" => 4,
        "color1" => 5,
        "indices" => 6,
        "weights" => 7,
        "texcoord0" => 8,
        "texcoord1" => 9,
        "texcoord2" => 10,
        "texcoord3" => 11,
        "texcoord4" => 12,
        _ => {
            let loc = (*next).max(13);
            *next = loc + 1;
            loc
        }
    }
}

fn default_varying_loc(name: &str, next: &mut u32) -> u32 {
    match name {
        "V2P_color" => 0,
        "V2P_texcoord0" => 1,
        "V2P_texcoord1" => 2,
        "V2P_texcoord2" => 3,
        "V2P_texcoord3" => 4,
        "V2P_texcoord4" => 5,
        _ => {
            let loc = (*next).max(6);
            *next = loc + 1;
            loc
        }
    }
}

fn default_frag_out_loc(name: &str, next: &mut u32) -> u32 {
    match name {
        "outPSColor" => 0,
        "outPSColor1" => 1,
        "outPSColor2" => 2,
        "outPSColor3" => 3,
        _ => {
            let loc = (*next).max(4);
            *next = loc + 1;
            loc
        }
    }
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Replaces whole-word occurrences of `ident` in `code` with `replacement`, skipping member access (`.ident`).
fn replace_ident_whole_word(code: &str, ident: &str, replacement: &str) -> String {
    let bytes = code.as_bytes();
    let needle = ident.as_bytes();
    let nlen = needle.len();
    if nlen == 0 || bytes.len() < nlen {
        return code.to_string();
    }
    let mut out = String::with_capacity(code.len() + 64);
    let mut i = 0usize;
    while i < bytes.len() {
        if i + nlen <= bytes.len() && &bytes[i..i + nlen] == needle {
            let prev_ok = i == 0 || (!is_ident_char(bytes[i - 1]) && bytes[i - 1] != b'.');
            let next_ok = i + nlen == bytes.len() || !is_ident_char(bytes[i + nlen]);
            if prev_ok && next_ok {
                out.push_str(replacement);
                i += nlen;
                continue;
            }
        }
        // Safe because we only split at ASCII ident boundaries; advance by UTF-8 char
        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Splits top-level statements/declarations (at brace depth 0) preserving original structure.
/// Returns `(canonical_glsl, samplers, attrib_locations, frag_outputs)`.
pub fn canonicalize_glsl150(
    src: &str,
    stage: ShaderStage,
    explicit_attribs: &HashMap<String, u32>,
    explicit_frags: &HashMap<String, u32>,
) -> (String, Vec<SamplerBinding>, BTreeMap<String, u32>, BTreeMap<String, u32>) {
    let mut header_structs: Vec<String> = Vec::new();
    let mut ubo_members: Vec<String> = Vec::new();
    let mut ubo_member_names: Vec<String> = Vec::new();
    let mut samplers: Vec<SamplerBinding> = Vec::new();
    let mut sampler_decls: Vec<String> = Vec::new();
    let mut attrib_locations: BTreeMap<String, u32> = BTreeMap::new();
    let mut frag_outputs: BTreeMap<String, u32> = BTreeMap::new();

    let mut next_in_loc = 13u32;
    let mut next_var_loc = 6u32;
    let mut next_out_loc = 4u32;
    let mut anon_struct_idx = 0u32;

    let mut body_lines: Vec<String> = Vec::new();
    let mut brace_depth: i32 = 0;

    // Normalize line endings and process line-by-line (SimCity's shader generator puts all
    // uniform/in/out declarations on single top-level lines; multi-line uniform structs are joined).
    let raw_lines: Vec<&str> = src.lines().collect();
    let mut idx = 0usize;
    while idx < raw_lines.len() {
        let line = raw_lines[idx];
        let trimmed = line.trim();

        if trimmed.starts_with("#version ") {
            idx += 1;
            continue;
        }

        if brace_depth == 0 {
            // Check for top-level `uniform ...;`
            if let Some(rest) = trimmed.strip_prefix("uniform").filter(|r| r.starts_with(char::is_whitespace)) {
                // Accumulate until ';' at matching brace depth
                let mut decl = rest.trim().to_string();
                while !decl.ends_with(';') && idx + 1 < raw_lines.len() {
                    idx += 1;
                    decl.push(' ');
                    decl.push_str(raw_lines[idx].trim());
                }
                let decl_no_semi = decl.trim_end_matches(';').trim();

                // Check sampler uniforms
                if let Some((sty, sname)) = parse_sampler_uniform(decl_no_semi) {
                    let tex_ty = match sty {
                        "sampler2D" => "texture2D",
                        "sampler2DShadow" => "texture2D",
                        "samplerCube" => "textureCube",
                        "sampler3D" => "texture3D",
                        _ => "texture2D",
                    };
                    let smp_ty = if sty == "sampler2DShadow" { "samplerShadow" } else { "sampler" };
                    let b_idx = samplers.len() as u32;
                    let tex_b = b_idx * 2;
                    let smp_b = b_idx * 2 + 1;
                    sampler_decls.push(format!(
                        "layout(set = 1, binding = {tex_b}) uniform {tex_ty} _sc_t_{sname};\n\
                         layout(set = 1, binding = {smp_b}) uniform {smp_ty} _sc_s_{sname};"
                    ));
                    samplers.push(SamplerBinding {
                        name: sname.to_string(),
                        glsl_type: sty.to_string(),
                        texture_binding: tex_b,
                        sampler_binding: smp_b,
                    });
                    idx += 1;
                    continue;
                }

                // Check `uniform struct [Tag] { ... } varName[N];`
                if let Some(after_struct) = decl_no_semi.strip_prefix("struct").filter(|r| {
                    r.starts_with(char::is_whitespace) || r.starts_with('{')
                }) {
                    if let (Some(lbrace), Some(rbrace)) = (after_struct.find('{'), after_struct.rfind('}')) {
                        let tag_raw = after_struct[..lbrace].trim();
                        let fields = after_struct[lbrace + 1..rbrace].trim();
                        let var_part = after_struct[rbrace + 1..].trim();
                        let struct_name = if tag_raw.is_empty() {
                            anon_struct_idx += 1;
                            format!("_ScUniformStruct{anon_struct_idx}")
                        } else {
                            tag_raw.to_string()
                        };
                        header_structs.push(format!("struct {struct_name} {{ {fields} }};"));
                        let var_ident = var_part.split('[').next().unwrap_or(var_part).trim();
                        ubo_member_names.push(var_ident.to_string());
                        ubo_members.push(format!("    {struct_name} {var_part};"));
                        idx += 1;
                        continue;
                    }
                }

                // Plain uniform: `<type> <name>[...]`
                if let Some(var_ident) = extract_decl_ident(decl_no_semi) {
                    ubo_member_names.push(var_ident.to_string());
                    ubo_members.push(format!("    {decl_no_semi};"));
                    idx += 1;
                    continue;
                }
            }

            // Check top-level `in <type> <name>;` or `out <type> <name>;` (not inside function params)
            if trimmed.ends_with(';') && !trimmed.contains('(') {
                if let Some(rest) = trimmed.strip_prefix("in").filter(|r| r.starts_with(char::is_whitespace)) {
                    let decl = rest.trim().trim_end_matches(';').trim();
                    if let Some(ident) = extract_decl_ident(decl) {
                        let loc = match stage {
                            ShaderStage::Vertex => explicit_attribs
                                .get(ident)
                                .copied()
                                .unwrap_or_else(|| default_vertex_in_loc(ident, &mut next_in_loc)),
                            ShaderStage::Fragment => default_varying_loc(ident, &mut next_var_loc),
                            _ => default_varying_loc(ident, &mut next_var_loc),
                        };
                        if stage == ShaderStage::Vertex {
                            attrib_locations.insert(ident.to_string(), loc);
                        }
                        body_lines.push(format!("layout(location = {loc}) in {decl};"));
                        idx += 1;
                        continue;
                    }
                }
                if let Some(rest) = trimmed.strip_prefix("out").filter(|r| r.starts_with(char::is_whitespace)) {
                    let decl = rest.trim().trim_end_matches(';').trim();
                    if let Some(ident) = extract_decl_ident(decl) {
                        let loc = match stage {
                            ShaderStage::Vertex => default_varying_loc(ident, &mut next_var_loc),
                            ShaderStage::Fragment => explicit_frags
                                .get(ident)
                                .copied()
                                .unwrap_or_else(|| default_frag_out_loc(ident, &mut next_out_loc)),
                            _ => default_varying_loc(ident, &mut next_var_loc),
                        };
                        if stage == ShaderStage::Fragment {
                            frag_outputs.insert(ident.to_string(), loc);
                        }
                        body_lines.push(format!("layout(location = {loc}) out {decl};"));
                        idx += 1;
                        continue;
                    }
                }
            }
        }

        // Update brace depth ignoring `//` comments
        let code_part = line.split("//").next().unwrap_or(line);
        for ch in code_part.bytes() {
            if ch == b'{' {
                brace_depth += 1;
            } else if ch == b'}' {
                brace_depth -= 1;
            }
        }
        body_lines.push(line.to_string());
        idx += 1;
    }

    let mut body = body_lines.join("\n");

    // 0. GLSL 450 reserved keywords used as identifiers in GLSL 150 (e.g. `vec4 sample = ...`)
    body = replace_ident_whole_word(&body, "sample", "_sc_kw_sample");

    // 0b. Implicitly sized arrays `T name [] = T[](a, b, ...);` -> `T name[N] = T[N](a, b, ...);`
    body = fix_implicitly_sized_arrays(&body);

    // 0c. Hoist top-level global variable runtime initializers (e.g. ternary `?:`) to the start of `main()`
    body = hoist_global_runtime_inits(&body);

    // 0d. Rewrite `mat4(mat3x4_expr, vec4_col3)` (not supported by naga's Compose validator)
    if body.contains("mat4(") && (body.contains("transpose(") || body.contains("modelToTexture")) {
        body = rewrite_mat4_from_mat3x4(&body);
    }

    // 1. Replace HLSL prelude `tex2Dlod` function (naga forbids combined `sampler2D` params) with macro
    body = body.replace(
        "vec4 tex2Dlod(in sampler2D s, in vec4 tc) { return textureLod(s, tc.xy, tc.w); }",
        "#define tex2Dlod(s, tc) textureLod((s), (tc).xy, (tc).w)",
    );

    // 2. Rewrite helper functions that take combined sampler parameters (single- or multi-line headers)
    body = split_sampler_function_params(&body);

    // 3. Rewrite references to gathered UBO uniform names -> `_sc_u.<name>`
    for uname in &ubo_member_names {
        let repl = format!("_sc_u.{uname}");
        body = replace_ident_whole_word_unshadowed(&body, uname, &repl);
    }

    // 4. Rewrite sampler global identifier references -> `sampler2D(_sc_t_<name>, _sc_s_<name>)`
    for s in &samplers {
        let ctor = format!("{} (_sc_t_{}, _sc_s_{})", s.glsl_type, s.name, s.name);
        body = replace_ident_whole_word_unshadowed(&body, &s.name, &ctor);
    }

    // 5. Unpack `samplerXD(_sc_t_A, _sc_s_A)` passed to any rewritten helper function -> `_sc_t_A, _sc_s_A`
    body = unpack_sampler_call_args(&body);

    // Vertex stage epilogue: keep GL row order (negate clip-space Y) & remap GL Z [-w,w] -> wgpu [0,w]
    if stage == ShaderStage::Vertex {
        if let Some(last_brace) = body.rfind('}') {
            let epilogue = "\n    gl_Position.y = -gl_Position.y;\n    gl_Position.z = (gl_Position.z + gl_Position.w) * 0.5;\n";
            body.insert_str(last_brace, epilogue);
        }
    }

    let mut out = String::with_capacity(body.len() + 2048);
    out.push_str("#version 450\n");
    for s in &header_structs {
        out.push_str(s);
        out.push('\n');
    }
    if !ubo_members.is_empty() {
        out.push_str("layout(set = 0, binding = 0, std140) uniform _ScUniforms {\n");
        for m in &ubo_members {
            out.push_str(m);
            out.push('\n');
        }
        out.push_str("} _sc_u;\n");
    }
    for sd in &sampler_decls {
        out.push_str(sd);
        out.push('\n');
    }
    out.push_str(&body);
    out.push('\n');

    (out, samplers, attrib_locations, frag_outputs)
}

fn parse_sampler_uniform(decl: &str) -> Option<(&str, &str)> {
    let mut it = decl.split_whitespace();
    let ty = it.next()?;
    if matches!(ty, "sampler2D" | "sampler2DShadow" | "samplerCube" | "sampler3D") {
        let name = it.next()?;
        if it.next().is_none() {
            return Some((ty, name));
        }
    }
    None
}

fn extract_decl_ident(decl: &str) -> Option<&str> {
    // Strip array suffix `[...]` from the end if present
    let base = decl.split('[').next()?.trim();
    let ident = base.split_whitespace().last()?;
    if ident.bytes().all(is_ident_char) && !ident.is_empty() {
        Some(ident)
    } else {
        None
    }
}

/// Rewrites GLSL 150 implicitly sized arrays `name [] = T[](e1, e2, ...)` into explicit `[N]`.
fn fix_implicitly_sized_arrays(code: &str) -> String {
    let mut out = String::with_capacity(code.len() + 64);
    let mut i = 0usize;
    let bytes = code.as_bytes();
    while i < bytes.len() {
        if i + 2 <= bytes.len() && &bytes[i..i + 2] == b"[]" {
            // Look ahead for `= <Type>[] (` on same statement (up to ';')
            let rest = &code[i + 2..];
            if let Some(semi) = rest.find(';') {
                let stmt = &rest[..semi];
                if let Some(eq_pos) = stmt.find('=') {
                    let rhs = &stmt[eq_pos + 1..];
                    if let Some(ctor_brackets) = rhs.find("[]") {
                        let after_ctor = &rhs[ctor_brackets + 2..];
                        if let Some(lp) = after_ctor.find('(') {
                            // Count top-level comma-separated elements inside `(...)`
                            let mut pdepth = 0i32;
                            let mut count = 0usize;
                            let mut has_token = false;
                            let mut end_rel = None;
                            for (off, ch) in after_ctor[lp..].char_indices() {
                                match ch {
                                    '(' => {
                                        if pdepth > 0 {
                                            has_token = true;
                                        }
                                        pdepth += 1;
                                    }
                                    ')' => {
                                        pdepth -= 1;
                                        if pdepth == 0 {
                                            if has_token {
                                                count += 1;
                                            }
                                            end_rel = Some(lp + off);
                                            break;
                                        }
                                    }
                                    ',' if pdepth == 1 => {
                                        count += 1;
                                        has_token = false;
                                    }
                                    c if !c.is_whitespace() && pdepth >= 1 => {
                                        has_token = true;
                                    }
                                    _ => {}
                                }
                            }
                            if let (Some(er), true) = (end_rel, count > 0) {
                                // Emit `[count]`, then copy up to ctor `[]`, emit `[count]`, copy through `)`
                                out.push_str(&format!("[{count}]"));
                                let ctor_abs = eq_pos + 1 + ctor_brackets;
                                out.push_str(&stmt[..ctor_abs]);
                                out.push_str(&format!("[{count}]"));
                                out.push_str(&after_ctor[..=er]);
                                i = i + 2 + ctor_abs + 2 + er + 1;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_glsl_type_keyword(tok: &str) -> bool {
    matches!(
        tok,
        "float" | "int" | "uint" | "bool" | "void"
            | "vec2" | "vec3" | "vec4"
            | "ivec2" | "ivec3" | "ivec4"
            | "uvec2" | "uvec3" | "uvec4"
            | "bvec2" | "bvec3" | "bvec4"
            | "mat2" | "mat3" | "mat4" | "mat4x3" | "mat3x4" | "mat4x2" | "mat2x4" | "mat3x2" | "mat2x3"
            | "sampler2D" | "sampler2DShadow" | "samplerCube" | "sampler3D"
            | "texture2D" | "textureCube" | "texture3D" | "sampler" | "samplerShadow"
    )
}

/// Replaces whole-word occurrences of `ident` with `replacement`, respecting lexical shadowing
/// by function parameters or local variable declarations (e.g. `vec4 color;` inside a function
/// when a global `uniform sampler2D color;` also exists).
fn replace_ident_whole_word_unshadowed(code: &str, ident: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(code.len() + 128);
    let mut depth: i32 = 0;
    let mut shadow_depths: Vec<i32> = Vec::new();
    let mut pending_fn_shadow = false;

    for line in code.lines() {
        let code_part = line.split("//").next().unwrap_or(line);
        let trimmed = code_part.trim();

        // Check if this line declares a local variable `Type <ident> [;=,]` or struct field
        if depth > 0 && !trimmed.is_empty() {
            let toks: Vec<&str> = trimmed
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .filter(|t| !t.is_empty())
                .collect();
            if toks.len() >= 2 {
                // Skip qualifiers like const/in/out/inout/highp
                let mut ti = 0;
                while ti < toks.len() && matches!(toks[ti], "const" | "in" | "out" | "inout") {
                    ti += 1;
                }
                if ti + 1 < toks.len() && is_glsl_type_keyword(toks[ti]) && toks[ti + 1] == ident {
                    if !shadow_depths.contains(&depth) {
                        shadow_depths.push(depth);
                    }
                }
            }
        }

        // Check if a top-level function parameter list shadows `ident`
        if depth == 0 && trimmed.contains('(') && !trimmed.ends_with(';') && !trimmed.starts_with('#') {
            if let Some(lp) = trimmed.find('(') {
                let params = &trimmed[lp + 1..];
                for part in params.split(|c| c == ',' || c == ')') {
                    let toks: Vec<&str> = part.split_whitespace().collect();
                    if toks.len() >= 2 && *toks.last().unwrap() == ident {
                        pending_fn_shadow = true;
                    }
                }
            }
        }
        // Also handle multi-line function parameter lines at depth 0 (`Type ident,`)
        if depth == 0 && !trimmed.contains('(') && !trimmed.ends_with(';') && !trimmed.starts_with('#') {
            for part in trimmed.split(|c| c == ',' || c == ')') {
                let toks: Vec<&str> = part.split_whitespace().collect();
                if toks.len() >= 2 && is_glsl_type_keyword(toks[toks.len() - 2]) && *toks.last().unwrap() == ident {
                    pending_fn_shadow = true;
                }
            }
        }

        let is_shadowed = !shadow_depths.is_empty() || pending_fn_shadow;
        if is_shadowed {
            out.push_str(line);
        } else {
            out.push_str(&replace_ident_whole_word(line, ident, replacement));
        }
        out.push('\n');

        for ch in code_part.bytes() {
            if ch == b'{' {
                depth += 1;
                if pending_fn_shadow {
                    shadow_depths.push(depth);
                    pending_fn_shadow = false;
                }
            } else if ch == b'}' {
                shadow_depths.retain(|&d| d < depth);
                depth -= 1;
            }
        }
    }
    out
}

fn split_sampler_type(sty: &str) -> Option<(&'static str, &'static str)> {
    match sty {
        "sampler2D" => Some(("texture2D", "sampler")),
        "sampler2DShadow" => Some(("texture2D", "samplerShadow")),
        "samplerCube" => Some(("textureCube", "sampler")),
        "sampler3D" => Some(("texture3D", "sampler")),
        _ => None,
    }
}

/// Rewrites helper function declarations (including multi-line headers) that take combined sampler
/// parameters (`sampler2D foo`) into `(texture2D _sc_pt_foo, sampler _sc_ps_foo)` pairs.
fn split_sampler_function_params(code: &str) -> String {
    let lines: Vec<&str> = code.lines().collect();
    let mut out = String::with_capacity(code.len() + 256);
    let mut depth: i32 = 0;
    let mut active_params: Vec<(String, String)> = Vec::new();
    let mut active_start_depth: i32 = 0;
    let mut rewritten_fns: Vec<String> = Vec::new();

    let mut idx = 0usize;
    while idx < lines.len() {
        let line = lines[idx];
        let code_part = line.split("//").next().unwrap_or(line);

        // Detect start of a top-level function header (may span multiple lines with `//` comments until `)`)
        let code_trimmed = code_part.trim();
        if depth == 0 && active_params.is_empty() && code_trimmed.contains('(') && !code_trimmed.starts_with('#') && !code_trimmed.ends_with(';') {
            let mut combined = code_part.to_string();
            let mut end_idx = idx;
            while !combined.contains(')') && end_idx + 1 < lines.len() {
                end_idx += 1;
                let next_code = lines[end_idx].split("//").next().unwrap_or(lines[end_idx]).trim();
                if !next_code.is_empty() {
                    combined.push(' ');
                    combined.push_str(next_code);
                }
            }
            let comb_trimmed = combined.trim();
            if !comb_trimmed.ends_with(';') {
                if let (Some(lp), Some(rp)) = (combined.find('('), combined.rfind(')')) {
                    let before = &combined[..lp];
                    let params_str = &combined[lp + 1..rp];
                    let after = &combined[rp + 1..];
                    let mut new_params: Vec<String> = Vec::new();
                    let mut found: Vec<(String, String)> = Vec::new();
                    for p in params_str.split(',') {
                        let toks: Vec<&str> = p.split_whitespace().collect();
                        let mut matched = false;
                        if toks.len() >= 2 {
                            let pname = toks[toks.len() - 1];
                            let sty = toks[toks.len() - 2];
                            if let Some((tex_ty, smp_ty)) = split_sampler_type(sty) {
                                new_params.push(format!("{tex_ty} _sc_pt_{pname}, {smp_ty} _sc_ps_{pname}"));
                                found.push((
                                    pname.to_string(),
                                    format!("{sty} (_sc_pt_{pname}, _sc_ps_{pname})"),
                                ));
                                matched = true;
                            }
                        }
                        if !matched {
                            new_params.push(p.trim().to_string());
                        }
                    }
                    if !found.is_empty() {
                        if let Some(fname) = before.split_whitespace().last() {
                            rewritten_fns.push(fname.to_string());
                        }
                        out.push_str(before);
                        out.push('(');
                        out.push_str(&new_params.join(", "));
                        out.push(')');
                        let mut after_s = after.to_string();
                        for (pn, ctor) in &found {
                            after_s = replace_ident_whole_word(&after_s, pn, ctor);
                        }
                        out.push_str(&after_s);
                        out.push('\n');
                        active_params = found;
                        active_start_depth = depth;
                        let mut saw_brace = false;
                        for ch in combined.split("//").next().unwrap_or(&combined).bytes() {
                            if ch == b'{' {
                                depth += 1;
                                saw_brace = true;
                            } else if ch == b'}' {
                                depth -= 1;
                                saw_brace = true;
                            }
                        }
                        if saw_brace && depth <= active_start_depth {
                            active_params.clear();
                        }
                        idx = end_idx + 1;
                        continue;
                    }
                }
            }
        }

        if !active_params.is_empty() {
            let mut l = line.to_string();
            for (pn, ctor) in &active_params {
                l = replace_ident_whole_word(&l, pn, ctor);
            }
            out.push_str(&l);
        } else {
            out.push_str(line);
        }
        out.push('\n');

        let mut saw_brace = false;
        for ch in code_part.bytes() {
            if ch == b'{' {
                depth += 1;
                saw_brace = true;
            } else if ch == b'}' {
                depth -= 1;
                saw_brace = true;
            }
        }
        if !active_params.is_empty() && saw_brace && depth <= active_start_depth {
            active_params.clear();
        }
        idx += 1;
    }

    if rewritten_fns.is_empty() {
        out
    } else {
        format!("// _SC_SPLIT_FNS:{}\n{out}", rewritten_fns.join(","))
    }
}

/// For any function whose sampler parameter was split into `(texture, sampler)`,
/// rewrites call arguments `samplerXD (_sc_t_X, _sc_s_X)` -> `_sc_t_X, _sc_s_X`.
fn unpack_sampler_call_args(code: &str) -> String {
    let Some(first_line) = code.lines().next() else {
        return code.to_string();
    };
    let Some(fn_list) = first_line.strip_prefix("// _SC_SPLIT_FNS:") else {
        return code.to_string();
    };
    let fns: Vec<&str> = fn_list.split(',').filter(|s| !s.is_empty()).collect();
    let mut s = code[first_line.len()..].trim_start_matches('\n').to_string();
    for fname in fns {
        // Find calls `fname (` and inside their arg list strip `samplerXD (` ... `)` wrapper
        let mut res = String::with_capacity(s.len());
        let bytes = s.as_bytes();
        let needle = fname.as_bytes();
        let nlen = needle.len();
        let mut i = 0usize;
        while i < bytes.len() {
            if i + nlen <= bytes.len() && &bytes[i..i + nlen] == needle {
                let prev_ok = i == 0 || !is_ident_char(bytes[i - 1]);
                let mut j = i + nlen;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if prev_ok && j < bytes.len() && bytes[j] == b'(' {
                    // Find matching ')'
                    let mut pdepth = 0i32;
                    let mut k = j;
                    while k < bytes.len() {
                        if bytes[k] == b'(' {
                            pdepth += 1;
                        } else if bytes[k] == b')' {
                            pdepth -= 1;
                            if pdepth == 0 {
                                break;
                            }
                        }
                        k += 1;
                    }
                    if k < bytes.len() {
                        let args = &s[j + 1..k];
                        // Only rewrite calls (skip function definition headers which contain type + `_sc_pt_`)
                        let is_fn_decl = args.contains("texture2D _sc_pt_")
                            || args.contains("textureCube _sc_pt_")
                            || args.contains("texture3D _sc_pt_");
                        if !is_fn_decl {
                            let mut rewritten_args = args.to_string();
                            for sty in ["sampler2DShadow", "sampler2D", "samplerCube", "sampler3D"] {
                                let pat = format!("{sty} (");
                                while let Some(pos) = rewritten_args.find(&pat) {
                                    let inner_start = pos + pat.len();
                                    if let Some(rel_end) = rewritten_args[inner_start..].find(')') {
                                        let inner = rewritten_args[inner_start..inner_start + rel_end].to_string();
                                        rewritten_args.replace_range(pos..inner_start + rel_end + 1, &inner);
                                    } else {
                                        break;
                                    }
                                }
                            }
                            res.push_str(&s[i..=j]);
                            res.push_str(&rewritten_args);
                            res.push(')');
                            i = k + 1;
                            continue;
                        }
                    }
                }
            }
            let ch = s[i..].chars().next().unwrap();
            res.push(ch);
            i += ch.len_utf8();
        }
        s = res;
    }
    s
}

/// Hoists top-level non-const global initializers containing ternary `?:` (unsupported in naga
/// global initializers) into default-initialized globals assigned at the entry of `main()`.
fn hoist_global_runtime_inits(code: &str) -> String {
    let mut decl_lines: Vec<String> = Vec::new();
    let mut init_stmts: Vec<String> = Vec::new();
    let mut depth = 0i32;

    for line in code.lines() {
        let code_part = line.split("//").next().unwrap_or(line);
        let trimmed = code_part.trim();
        let mut hoisted = false;
        if depth == 0
            && trimmed.ends_with(';')
            && trimmed.contains('=')
            && trimmed.contains('?')
            && !trimmed.starts_with("const ")
            && !trimmed.contains('{')
        {
            if let Some(eq_pos) = trimmed.find('=') {
                let lhs = trimmed[..eq_pos].trim();
                let rhs = trimmed[eq_pos + 1..].trim();
                let toks: Vec<&str> = lhs.split_whitespace().collect();
                if toks.len() == 2 && is_glsl_type_keyword(toks[0]) && toks[1].bytes().all(is_ident_char) {
                    decl_lines.push(format!("{} {};", toks[0], toks[1]));
                    init_stmts.push(format!("    {} = {}", toks[1], rhs));
                    hoisted = true;
                }
            }
        }
        if !hoisted {
            decl_lines.push(line.to_string());
        }
        for ch in code_part.bytes() {
            if ch == b'{' {
                depth += 1;
            } else if ch == b'}' {
                depth -= 1;
            }
        }
    }

    let mut joined = decl_lines.join("\n");
    if !init_stmts.is_empty() {
        if let Some(mpos) = joined.find("void main()") {
            if let Some(rel_brace) = joined[mpos..].find('{') {
                let ins = mpos + rel_brace + 1;
                let block = format!("\n{}\n", init_stmts.join("\n"));
                joined.insert_str(ins, &block);
            }
        }
    }
    joined
}

/// Rewrites GLSL 150 `mat4(mat3x4_expr, vec4_col3)` constructors via a helper function
/// `mat4 _sc_mat4_from_3x4(mat3x4 m, vec4 c3)` that naga validates cleanly.
fn rewrite_mat4_from_mat3x4(code: &str) -> String {
    let helper = "mat4 _sc_mat4_from_3x4(mat3x4 m, vec4 c3) { return mat4(m[0], m[1], m[2], c3); }\n";
    let mut s = code.to_string();
    let mut changed = false;
    // Match `mat4( transpose( ... ), ... )` and `mat4( modelToTexture, ... )`
    for pat in ["mat4( transpose(", "mat4( modelToTexture,"] {
        while let Some(pos) = s.find(pat) {
            s.replace_range(pos..pos + 4, "_sc_mat4_from_3x4");
            changed = true;
        }
    }
    if changed {
        format!("{helper}{s}")
    } else {
        s
    }
}

/// Canonicalizes, parses with `naga::front::glsl`, validates, and extracts uniform layout reflection.
pub fn compile_glsl150(
    src: &str,
    stage: ShaderStage,
    explicit_attribs: &HashMap<String, u32>,
    explicit_frags: &HashMap<String, u32>,
) -> Result<CompiledShader, ShaderError> {
    let (canonical_glsl, samplers, attrib_locations, frag_outputs) =
        canonicalize_glsl150(src, stage, explicit_attribs, explicit_frags);

    let mut frontend = naga::front::glsl::Frontend::default();
    let options = naga::front::glsl::Options::from(stage);
    let module = frontend.parse(&options, &canonical_glsl).map_err(|e| ShaderError::Parse {
        errors: e.emit_to_string(&canonical_glsl),
        canonical_glsl: canonical_glsl.clone(),
    })?;

    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    );
    let info = validator.validate(&module).map_err(|e| ShaderError::Validate {
        error: e.emit_to_string(&canonical_glsl),
        canonical_glsl: canonical_glsl.clone(),
    })?;

    // Extract std140 uniform block layout directly from naga's type arena
    let mut uniform_block_size = 0u32;
    let mut uniforms = Vec::new();
    for (_h, gv) in module.global_variables.iter() {
        if gv.space == naga::AddressSpace::Uniform {
            if let Some(binding) = &gv.binding {
                if binding.group == 0 && binding.binding == 0 {
                    if let naga::TypeInner::Struct { members, span } = &module.types[gv.ty].inner {
                        uniform_block_size = *span;
                        for m in members {
                            if let Some(name) = &m.name {
                                let msize = module.types[m.ty].inner.size(module.to_ctx());
                                uniforms.push(UniformField {
                                    name: name.clone(),
                                    offset: m.offset,
                                    size: msize,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(CompiledShader {
        stage,
        canonical_glsl,
        module,
        info,
        uniform_block_size,
        uniforms,
        samplers,
        attrib_locations,
        frag_outputs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_minimal_simcity_style_vert_and_frag() {
        let vs = r#"#version 150
uniform mat4 modelToClip;
uniform vec4 materialColor;
in vec4 position;
in vec4 texcoord0;
out vec4 V2P_texcoord0;
void main() {
    V2P_texcoord0 = texcoord0;
    gl_Position = modelToClip * position;
}
"#;
        let fs = r#"#version 150
uniform int alphaTestType;
uniform int alphaTestThreshold;
uniform sampler2D Sampler0;
in vec4 V2P_texcoord0;
out vec4 outPSColor;
void main() {
    vec4 c = texture(Sampler0, V2P_texcoord0.xy);
    if (alphaTestType == 1) discard;
    outPSColor = c;
}
"#;
        let cv = compile_glsl150(vs, ShaderStage::Vertex, &HashMap::new(), &HashMap::new()).unwrap();
        assert_eq!(cv.attrib_locations.get("position"), Some(&0));
        assert_eq!(cv.attrib_locations.get("texcoord0"), Some(&8));
        assert!(cv.uniform_block_size >= 80);
        assert!(cv.to_wgsl().unwrap().contains("fn main"));

        let cf = compile_glsl150(fs, ShaderStage::Fragment, &HashMap::new(), &HashMap::new()).unwrap();
        assert_eq!(cf.samplers.len(), 1);
        assert_eq!(cf.samplers[0].name, "Sampler0");
        assert_eq!(cf.frag_outputs.get("outPSColor"), Some(&0));
        assert!(cf.to_wgsl().unwrap().contains("textureSample"));
    }

    #[test]
    fn handles_glsl150_quirks_arrays_sample_kw_helper_samplers_and_ternary_globals() {
        let fs = r#"#version 150
vec4 tex2Dlod(in sampler2D s, in vec4 tc) { return textureLod(s, tc.xy, tc.w); }
uniform sampler2D color;
uniform struct { vec4 a; vec4 b[2]; } blockInfo;
float weights [] = float[](0.25, 0.5, 0.25);
float kScale = 1.0 + 2.0 == 0 ? 1.0 : (1.0 + 2.0);
vec4 helperSample(
    // comment with (parens)
    sampler2D tex,
    vec2 uv
) {
    vec4 sample = texture(tex, uv);
    return sample;
}
in vec4 V2P_texcoord0;
out vec4 outPSColor;
void main() {
    vec4 c = helperSample(color, V2P_texcoord0.xy) * weights[1] * kScale;
    outPSColor = c + blockInfo.a;
}
"#;
        let cf = compile_glsl150(fs, ShaderStage::Fragment, &HashMap::new(), &HashMap::new()).unwrap();
        let wgsl = cf.to_wgsl().unwrap();
        assert!(wgsl.contains("textureSample"));
        assert!(cf.uniform_block_size >= 48);
    }

    #[test]
    fn compiles_dumped_simcity_shader_corpus_if_present() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out/phase5/gl_shaders");
        if !dir.is_dir() {
            return;
        }
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| matches!(p.extension().and_then(|s| s.to_str()), Some("vert" | "frag")))
            .collect();
        entries.sort();
        assert!(!entries.is_empty());

        let mut ok = 0usize;
        let mut failures: Vec<(String, String)> = Vec::new();
        for p in &entries {
            let stage = if p.extension().unwrap() == "vert" {
                ShaderStage::Vertex
            } else {
                ShaderStage::Fragment
            };
            let src = std::fs::read_to_string(p).unwrap();
            match compile_glsl150(&src, stage, &HashMap::new(), &HashMap::new()) {
                Ok(cs) => {
                    if let Err(e) = cs.to_wgsl() {
                        failures.push((p.file_name().unwrap().to_string_lossy().into(), e.to_string()));
                    } else {
                        ok += 1;
                    }
                }
                Err(e) => {
                    failures.push((p.file_name().unwrap().to_string_lossy().into(), e.to_string()));
                }
            }
        }
        eprintln!("sc-shader corpus: {ok}/{} compiled + validated + emitted WGSL", entries.len());
        if !failures.is_empty() {
            for (name, err) in failures.iter().take(10) {
                eprintln!("--- FAIL {name} ---\n{err}");
            }
            panic!("{} of {} corpus shaders failed", failures.len(), entries.len());
        }
    }
}
