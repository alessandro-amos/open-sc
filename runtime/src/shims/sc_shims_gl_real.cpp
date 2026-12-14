// sc_shims_gl_real.cpp — Fase 4 (D8): passthrough OpenGL real dos 337 imports de OpenGL.framework do
// SimCitysub (328 gl* + 9 CGL*) sobre SDL3 + OpenGL.framework do macOS (arm64). Ver sc_gl_backend.h.
//
// Cada gl* é um GlThunk<id, assinatura do SDK>: lê os argumentos pela SysV AMD64 com o ArgCursor dos
// shims (inteiros/ponteiros rdi..r9 e depois a pilha guest a partir de rsp + 8; float/double em
// xmm0..7), chama o ponto de entrada real resolvido por dlsym e grava o retorno (rax zero-estendido
// para inteiros de 32 bits ou menos; ponteiros em rax) antes de emular o `ret`. A assinatura vem de
// decltype(&::glXxx) dos headers do SDK (gl3.h/gl3ext.h) — unevaluated: não cria dependência de link,
// a resolução continua dinâmica — e os 8 de GL_APPLE_fence, ausentes de gl3.h, ganham protótipo aqui.
//
// A lista SC_GL_FUNCS foi gerada de out/phase0/imports.tsv (biblioteca OpenGL, 328 gl*) com, por
// função: versão GL mínima (0 = só extensão), símbolo/extensão do alias no perfil Legacy 2.1 e flags.
#define GL_SILENCE_DEPRECATION 1
#include <dlfcn.h>

#include <OpenGL/OpenGL.h>
#include <OpenGL/gl3.h>
#include <OpenGL/gl3ext.h>
#include <SDL3/SDL.h>

#include <atomic>
#include <cstdarg>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <map>
#include <mutex>
#include <set>
#include <string>
#include <unordered_map>
#include <vector>

#include "sc_gl_backend.h"
#include "sc_shims_common.h"

/* GL_APPLE_fence (glext.h, incompatível com gl3.h): protótipos só para o decltype. */
extern "C" {
void glGenFencesAPPLE(GLsizei n, GLuint *fences);
void glDeleteFencesAPPLE(GLsizei n, const GLuint *fences);
void glSetFenceAPPLE(GLuint fence);
GLboolean glIsFenceAPPLE(GLuint fence);
GLboolean glTestFenceAPPLE(GLuint fence);
void glFinishFenceAPPLE(GLuint fence);
GLboolean glTestObjectAPPLE(GLenum object, GLuint name);
void glFinishObjectAPPLE(GLenum object, GLint name);
}

namespace sc_shim {
namespace {

enum : uint8_t { kDraw = 1 };

// X(nome, versão mínima (10 = GL 1.0 … 33 = GL 3.3; 0 = só extensão), símbolo do alias no Legacy 2.1
//   ("" = o próprio nome), extensão do alias no Legacy 2.1 ("" = nenhuma), flags)
#define SC_GL_FUNCS(X) \
    X(glActiveTexture, 13, "", "", 0) \
    X(glAttachShader, 20, "", "", 0) \
    X(glBeginConditionalRender, 30, "glBeginConditionalRenderNV", "GL_NV_conditional_render", 0) \
    X(glBeginQuery, 15, "", "", 0) \
    X(glBeginTransformFeedback, 30, "glBeginTransformFeedbackEXT", "GL_EXT_transform_feedback", 0) \
    X(glBindAttribLocation, 20, "", "", 0) \
    X(glBindBuffer, 15, "", "", 0) \
    X(glBindBufferBase, 30, "glBindBufferBaseEXT", "GL_EXT_transform_feedback", 0) \
    X(glBindBufferRange, 30, "glBindBufferRangeEXT", "GL_EXT_transform_feedback", 0) \
    X(glBindFragDataLocation, 30, "glBindFragDataLocationEXT", "GL_EXT_gpu_shader4", 0) \
    X(glBindFramebuffer, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glBindRenderbuffer, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glBindTexture, 11, "", "", 0) \
    X(glBindVertexArray, 30, "glBindVertexArrayAPPLE", "GL_APPLE_vertex_array_object", 0) \
    X(glBlendColor, 14, "", "", 0) \
    X(glBlendEquation, 14, "", "", 0) \
    X(glBlendEquationSeparate, 20, "", "", 0) \
    X(glBlendFunc, 10, "", "", 0) \
    X(glBlendFuncSeparate, 14, "", "", 0) \
    X(glBlitFramebuffer, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glBufferData, 15, "", "", 0) \
    X(glBufferSubData, 15, "", "", 0) \
    X(glCheckFramebufferStatus, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glClampColor, 30, "glClampColorARB", "GL_ARB_color_buffer_float", 0) \
    X(glClear, 10, "", "", 0) \
    X(glClearBufferfi, 30, "", "", 0) \
    X(glClearBufferfv, 30, "", "", 0) \
    X(glClearBufferiv, 30, "", "", 0) \
    X(glClearBufferuiv, 30, "", "", 0) \
    X(glClearColor, 10, "", "", 0) \
    X(glClearDepth, 10, "", "", 0) \
    X(glClearStencil, 10, "", "", 0) \
    X(glClientWaitSync, 32, "", "GL_ARB_sync", 0) \
    X(glColorMask, 10, "", "", 0) \
    X(glColorMaski, 30, "glColorMaskIndexedEXT", "GL_EXT_draw_buffers2", 0) \
    X(glCompileShader, 20, "", "", 0) \
    X(glCompressedTexImage1D, 13, "", "", 0) \
    X(glCompressedTexImage2D, 13, "", "", 0) \
    X(glCompressedTexImage3D, 13, "", "", 0) \
    X(glCompressedTexSubImage1D, 13, "", "", 0) \
    X(glCompressedTexSubImage2D, 13, "", "", 0) \
    X(glCompressedTexSubImage3D, 13, "", "", 0) \
    X(glCopyBufferSubData, 31, "", "", 0) \
    X(glCopyTexImage1D, 11, "", "", 0) \
    X(glCopyTexImage2D, 11, "", "", 0) \
    X(glCopyTexSubImage1D, 11, "", "", 0) \
    X(glCopyTexSubImage2D, 11, "", "", 0) \
    X(glCopyTexSubImage3D, 12, "", "", 0) \
    X(glCreateProgram, 20, "", "", 0) \
    X(glCreateShader, 20, "", "", 0) \
    X(glCullFace, 10, "", "", 0) \
    X(glDeleteBuffers, 15, "", "", 0) \
    X(glDeleteFencesAPPLE, 0, "", "GL_APPLE_fence", 0) \
    X(glDeleteFramebuffers, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glDeleteProgram, 20, "", "", 0) \
    X(glDeleteQueries, 15, "", "", 0) \
    X(glDeleteRenderbuffers, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glDeleteShader, 20, "", "", 0) \
    X(glDeleteSync, 32, "", "GL_ARB_sync", 0) \
    X(glDeleteTextures, 11, "", "", 0) \
    X(glDeleteVertexArrays, 30, "glDeleteVertexArraysAPPLE", "GL_APPLE_vertex_array_object", 0) \
    X(glDepthFunc, 10, "", "", 0) \
    X(glDepthMask, 10, "", "", 0) \
    X(glDepthRange, 10, "", "", 0) \
    X(glDetachShader, 20, "", "", 0) \
    X(glDisable, 10, "", "", 0) \
    X(glDisableVertexAttribArray, 20, "", "", 0) \
    X(glDisablei, 30, "glDisableIndexedEXT", "GL_EXT_draw_buffers2", 0) \
    X(glDrawArrays, 11, "", "", kDraw) \
    X(glDrawArraysInstanced, 31, "glDrawArraysInstancedARB", "GL_ARB_draw_instanced", kDraw) \
    X(glDrawBuffer, 10, "", "", 0) \
    X(glDrawBuffers, 20, "", "", 0) \
    X(glDrawElements, 11, "", "", kDraw) \
    X(glDrawElementsBaseVertex, 32, "", "GL_ARB_draw_elements_base_vertex", kDraw) \
    X(glDrawElementsInstanced, 31, "glDrawElementsInstancedARB", "GL_ARB_draw_instanced", kDraw) \
    X(glDrawElementsInstancedBaseVertex, 32, "", "GL_ARB_draw_elements_base_vertex", kDraw) \
    X(glDrawRangeElements, 12, "", "", kDraw) \
    X(glDrawRangeElementsBaseVertex, 32, "", "GL_ARB_draw_elements_base_vertex", kDraw) \
    X(glEnable, 10, "", "", 0) \
    X(glEnableVertexAttribArray, 20, "", "", 0) \
    X(glEnablei, 30, "glEnableIndexedEXT", "GL_EXT_draw_buffers2", 0) \
    X(glEndConditionalRender, 30, "glEndConditionalRenderNV", "GL_NV_conditional_render", 0) \
    X(glEndQuery, 15, "", "", 0) \
    X(glEndTransformFeedback, 30, "glEndTransformFeedbackEXT", "GL_EXT_transform_feedback", 0) \
    X(glFenceSync, 32, "", "GL_ARB_sync", 0) \
    X(glFinish, 10, "", "", 0) \
    X(glFinishFenceAPPLE, 0, "", "GL_APPLE_fence", 0) \
    X(glFinishObjectAPPLE, 0, "", "GL_APPLE_fence", 0) \
    X(glFlush, 10, "", "", 0) \
    X(glFlushMappedBufferRange, 30, "glFlushMappedBufferRangeAPPLE", "GL_APPLE_flush_buffer_range", 0) \
    X(glFramebufferRenderbuffer, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glFramebufferTexture, 32, "glFramebufferTextureEXT", "GL_EXT_geometry_shader4", 0) \
    X(glFramebufferTexture1D, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glFramebufferTexture2D, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glFramebufferTexture3D, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glFramebufferTextureLayer, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glFrontFace, 10, "", "", 0) \
    X(glGenBuffers, 15, "", "", 0) \
    X(glGenFencesAPPLE, 0, "", "GL_APPLE_fence", 0) \
    X(glGenFramebuffers, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glGenQueries, 15, "", "", 0) \
    X(glGenRenderbuffers, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glGenTextures, 11, "", "", 0) \
    X(glGenVertexArrays, 30, "glGenVertexArraysAPPLE", "GL_APPLE_vertex_array_object", 0) \
    X(glGenerateMipmap, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glGetActiveAttrib, 20, "", "", 0) \
    X(glGetActiveUniform, 20, "", "", 0) \
    X(glGetActiveUniformBlockName, 31, "", "", 0) \
    X(glGetActiveUniformBlockiv, 31, "", "", 0) \
    X(glGetActiveUniformName, 31, "", "", 0) \
    X(glGetActiveUniformsiv, 31, "", "", 0) \
    X(glGetAttachedShaders, 20, "", "", 0) \
    X(glGetAttribLocation, 20, "", "", 0) \
    X(glGetBooleani_v, 30, "glGetBooleanIndexedvEXT", "GL_EXT_draw_buffers2", 0) \
    X(glGetBooleanv, 10, "", "", 0) \
    X(glGetBufferParameteri64v, 32, "", "", 0) \
    X(glGetBufferParameteriv, 15, "", "", 0) \
    X(glGetBufferPointerv, 15, "", "", 0) \
    X(glGetBufferSubData, 15, "", "", 0) \
    X(glGetCompressedTexImage, 13, "", "", 0) \
    X(glGetDoublev, 10, "", "", 0) \
    X(glGetError, 10, "", "", 0) \
    X(glGetFloatv, 10, "", "", 0) \
    X(glGetFragDataLocation, 30, "glGetFragDataLocationEXT", "GL_EXT_gpu_shader4", 0) \
    X(glGetFramebufferAttachmentParameteriv, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glGetInteger64i_v, 32, "", "", 0) \
    X(glGetInteger64v, 32, "", "GL_ARB_sync", 0) \
    X(glGetIntegeri_v, 30, "glGetIntegerIndexedvEXT", "GL_EXT_draw_buffers2", 0) \
    X(glGetIntegerv, 10, "", "", 0) \
    X(glGetMultisamplefv, 32, "", "", 0) \
    X(glGetProgramInfoLog, 20, "", "", 0) \
    X(glGetProgramiv, 20, "", "", 0) \
    X(glGetQueryObjecti64v, 33, "glGetQueryObjecti64vEXT", "GL_EXT_timer_query", 0) \
    X(glGetQueryObjectiv, 15, "", "", 0) \
    X(glGetQueryObjectui64v, 33, "glGetQueryObjectui64vEXT", "GL_EXT_timer_query", 0) \
    X(glGetQueryObjectuiv, 15, "", "", 0) \
    X(glGetQueryiv, 15, "", "", 0) \
    X(glGetRenderbufferParameteriv, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glGetShaderInfoLog, 20, "", "", 0) \
    X(glGetShaderSource, 20, "", "", 0) \
    X(glGetShaderiv, 20, "", "", 0) \
    X(glGetString, 10, "", "", 0) \
    X(glGetStringi, 30, "", "", 0) \
    X(glGetSynciv, 32, "", "GL_ARB_sync", 0) \
    X(glGetTexImage, 10, "", "", 0) \
    X(glGetTexLevelParameterfv, 10, "", "", 0) \
    X(glGetTexLevelParameteriv, 10, "", "", 0) \
    X(glGetTexParameterIiv, 30, "glGetTexParameterIivEXT", "GL_EXT_texture_integer", 0) \
    X(glGetTexParameterIuiv, 30, "glGetTexParameterIuivEXT", "GL_EXT_texture_integer", 0) \
    X(glGetTexParameterfv, 10, "", "", 0) \
    X(glGetTexParameteriv, 10, "", "", 0) \
    X(glGetTransformFeedbackVarying, 30, "glGetTransformFeedbackVaryingEXT", "GL_EXT_transform_feedback", 0) \
    X(glGetUniformBlockIndex, 31, "", "", 0) \
    X(glGetUniformIndices, 31, "", "", 0) \
    X(glGetUniformLocation, 20, "", "", 0) \
    X(glGetUniformfv, 20, "", "", 0) \
    X(glGetUniformiv, 20, "", "", 0) \
    X(glGetUniformuiv, 30, "glGetUniformuivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glGetVertexAttribIiv, 30, "glGetVertexAttribIivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glGetVertexAttribIuiv, 30, "glGetVertexAttribIuivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glGetVertexAttribPointerv, 20, "", "", 0) \
    X(glGetVertexAttribdv, 20, "", "", 0) \
    X(glGetVertexAttribfv, 20, "", "", 0) \
    X(glGetVertexAttribiv, 20, "", "", 0) \
    X(glHint, 10, "", "", 0) \
    X(glIsBuffer, 15, "", "", 0) \
    X(glIsEnabled, 10, "", "", 0) \
    X(glIsEnabledi, 30, "glIsEnabledIndexedEXT", "GL_EXT_draw_buffers2", 0) \
    X(glIsFenceAPPLE, 0, "", "GL_APPLE_fence", 0) \
    X(glIsFramebuffer, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glIsProgram, 20, "", "", 0) \
    X(glIsQuery, 15, "", "", 0) \
    X(glIsRenderbuffer, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glIsShader, 20, "", "", 0) \
    X(glIsSync, 32, "", "GL_ARB_sync", 0) \
    X(glIsTexture, 11, "", "", 0) \
    X(glIsVertexArray, 30, "glIsVertexArrayAPPLE", "GL_APPLE_vertex_array_object", 0) \
    X(glLineWidth, 10, "", "", 0) \
    X(glLinkProgram, 20, "", "", 0) \
    X(glLogicOp, 10, "", "", 0) \
    X(glMapBuffer, 15, "", "", 0) \
    X(glMapBufferRange, 30, "", "", 0) \
    X(glMultiDrawArrays, 14, "", "", kDraw) \
    X(glMultiDrawElements, 14, "", "", kDraw) \
    X(glMultiDrawElementsBaseVertex, 32, "", "GL_ARB_draw_elements_base_vertex", kDraw) \
    X(glPixelStoref, 10, "", "", 0) \
    X(glPixelStorei, 10, "", "", 0) \
    X(glPointParameterf, 14, "", "", 0) \
    X(glPointParameterfv, 14, "", "", 0) \
    X(glPointParameteri, 14, "", "", 0) \
    X(glPointParameteriv, 14, "", "", 0) \
    X(glPointSize, 10, "", "", 0) \
    X(glPolygonMode, 10, "", "", 0) \
    X(glPolygonOffset, 11, "", "", 0) \
    X(glPrimitiveRestartIndex, 31, "", "", 0) \
    X(glProvokingVertex, 32, "", "GL_ARB_provoking_vertex", 0) \
    X(glQueryCounter, 33, "", "", 0) \
    X(glReadBuffer, 10, "", "", 0) \
    X(glReadPixels, 10, "", "", 0) \
    X(glRenderbufferStorage, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glRenderbufferStorageMultisample, 30, "", "GL_ARB_framebuffer_object", 0) \
    X(glSampleCoverage, 13, "", "", 0) \
    X(glSampleMaski, 32, "", "", 0) \
    X(glScissor, 10, "", "", 0) \
    X(glSetFenceAPPLE, 0, "", "GL_APPLE_fence", 0) \
    X(glShaderSource, 20, "", "", 0) \
    X(glStencilFunc, 10, "", "", 0) \
    X(glStencilFuncSeparate, 20, "", "", 0) \
    X(glStencilMask, 10, "", "", 0) \
    X(glStencilMaskSeparate, 20, "", "", 0) \
    X(glStencilOp, 10, "", "", 0) \
    X(glStencilOpSeparate, 20, "", "", 0) \
    X(glTestFenceAPPLE, 0, "", "GL_APPLE_fence", 0) \
    X(glTestObjectAPPLE, 0, "", "GL_APPLE_fence", 0) \
    X(glTexBuffer, 31, "", "", 0) \
    X(glTexImage1D, 10, "", "", 0) \
    X(glTexImage2D, 10, "", "", 0) \
    X(glTexImage2DMultisample, 32, "", "", 0) \
    X(glTexImage3D, 12, "", "", 0) \
    X(glTexImage3DMultisample, 32, "", "", 0) \
    X(glTexParameterIiv, 30, "glTexParameterIivEXT", "GL_EXT_texture_integer", 0) \
    X(glTexParameterIuiv, 30, "glTexParameterIuivEXT", "GL_EXT_texture_integer", 0) \
    X(glTexParameterf, 10, "", "", 0) \
    X(glTexParameterfv, 10, "", "", 0) \
    X(glTexParameteri, 10, "", "", 0) \
    X(glTexParameteriv, 10, "", "", 0) \
    X(glTexSubImage1D, 11, "", "", 0) \
    X(glTexSubImage2D, 11, "", "", 0) \
    X(glTexSubImage3D, 12, "", "", 0) \
    X(glTransformFeedbackVaryings, 30, "glTransformFeedbackVaryingsEXT", "GL_EXT_transform_feedback", 0) \
    X(glUniform1f, 20, "", "", 0) \
    X(glUniform1fv, 20, "", "", 0) \
    X(glUniform1i, 20, "", "", 0) \
    X(glUniform1iv, 20, "", "", 0) \
    X(glUniform1ui, 30, "glUniform1uiEXT", "GL_EXT_gpu_shader4", 0) \
    X(glUniform1uiv, 30, "glUniform1uivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glUniform2f, 20, "", "", 0) \
    X(glUniform2fv, 20, "", "", 0) \
    X(glUniform2i, 20, "", "", 0) \
    X(glUniform2iv, 20, "", "", 0) \
    X(glUniform2ui, 30, "glUniform2uiEXT", "GL_EXT_gpu_shader4", 0) \
    X(glUniform2uiv, 30, "glUniform2uivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glUniform3f, 20, "", "", 0) \
    X(glUniform3fv, 20, "", "", 0) \
    X(glUniform3i, 20, "", "", 0) \
    X(glUniform3iv, 20, "", "", 0) \
    X(glUniform3ui, 30, "glUniform3uiEXT", "GL_EXT_gpu_shader4", 0) \
    X(glUniform3uiv, 30, "glUniform3uivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glUniform4f, 20, "", "", 0) \
    X(glUniform4fv, 20, "", "", 0) \
    X(glUniform4i, 20, "", "", 0) \
    X(glUniform4iv, 20, "", "", 0) \
    X(glUniform4ui, 30, "glUniform4uiEXT", "GL_EXT_gpu_shader4", 0) \
    X(glUniform4uiv, 30, "glUniform4uivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glUniformBlockBinding, 31, "", "", 0) \
    X(glUniformMatrix2fv, 20, "", "", 0) \
    X(glUniformMatrix2x3fv, 21, "", "", 0) \
    X(glUniformMatrix2x4fv, 21, "", "", 0) \
    X(glUniformMatrix3fv, 20, "", "", 0) \
    X(glUniformMatrix3x2fv, 21, "", "", 0) \
    X(glUniformMatrix3x4fv, 21, "", "", 0) \
    X(glUniformMatrix4fv, 20, "", "", 0) \
    X(glUniformMatrix4x2fv, 21, "", "", 0) \
    X(glUniformMatrix4x3fv, 21, "", "", 0) \
    X(glUnmapBuffer, 15, "", "", 0) \
    X(glUseProgram, 20, "", "", 0) \
    X(glValidateProgram, 20, "", "", 0) \
    X(glVertexAttrib1d, 20, "", "", 0) \
    X(glVertexAttrib1dv, 20, "", "", 0) \
    X(glVertexAttrib1f, 20, "", "", 0) \
    X(glVertexAttrib1fv, 20, "", "", 0) \
    X(glVertexAttrib1s, 20, "", "", 0) \
    X(glVertexAttrib1sv, 20, "", "", 0) \
    X(glVertexAttrib2d, 20, "", "", 0) \
    X(glVertexAttrib2dv, 20, "", "", 0) \
    X(glVertexAttrib2f, 20, "", "", 0) \
    X(glVertexAttrib2fv, 20, "", "", 0) \
    X(glVertexAttrib2s, 20, "", "", 0) \
    X(glVertexAttrib2sv, 20, "", "", 0) \
    X(glVertexAttrib3d, 20, "", "", 0) \
    X(glVertexAttrib3dv, 20, "", "", 0) \
    X(glVertexAttrib3f, 20, "", "", 0) \
    X(glVertexAttrib3fv, 20, "", "", 0) \
    X(glVertexAttrib3s, 20, "", "", 0) \
    X(glVertexAttrib3sv, 20, "", "", 0) \
    X(glVertexAttrib4Nbv, 20, "", "", 0) \
    X(glVertexAttrib4Niv, 20, "", "", 0) \
    X(glVertexAttrib4Nsv, 20, "", "", 0) \
    X(glVertexAttrib4Nub, 20, "", "", 0) \
    X(glVertexAttrib4Nubv, 20, "", "", 0) \
    X(glVertexAttrib4Nuiv, 20, "", "", 0) \
    X(glVertexAttrib4Nusv, 20, "", "", 0) \
    X(glVertexAttrib4bv, 20, "", "", 0) \
    X(glVertexAttrib4d, 20, "", "", 0) \
    X(glVertexAttrib4dv, 20, "", "", 0) \
    X(glVertexAttrib4f, 20, "", "", 0) \
    X(glVertexAttrib4fv, 20, "", "", 0) \
    X(glVertexAttrib4iv, 20, "", "", 0) \
    X(glVertexAttrib4s, 20, "", "", 0) \
    X(glVertexAttrib4sv, 20, "", "", 0) \
    X(glVertexAttrib4ubv, 20, "", "", 0) \
    X(glVertexAttrib4uiv, 20, "", "", 0) \
    X(glVertexAttrib4usv, 20, "", "", 0) \
    X(glVertexAttribDivisorARB, 33, "", "GL_ARB_instanced_arrays", 0) \
    X(glVertexAttribI1i, 30, "glVertexAttribI1iEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI1iv, 30, "glVertexAttribI1ivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI1ui, 30, "glVertexAttribI1uiEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI1uiv, 30, "glVertexAttribI1uivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI2i, 30, "glVertexAttribI2iEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI2iv, 30, "glVertexAttribI2ivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI2ui, 30, "glVertexAttribI2uiEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI2uiv, 30, "glVertexAttribI2uivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI3i, 30, "glVertexAttribI3iEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI3iv, 30, "glVertexAttribI3ivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI3ui, 30, "glVertexAttribI3uiEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI3uiv, 30, "glVertexAttribI3uivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI4bv, 30, "glVertexAttribI4bvEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI4i, 30, "glVertexAttribI4iEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI4iv, 30, "glVertexAttribI4ivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI4sv, 30, "glVertexAttribI4svEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI4ubv, 30, "glVertexAttribI4ubvEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI4ui, 30, "glVertexAttribI4uiEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI4uiv, 30, "glVertexAttribI4uivEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribI4usv, 30, "glVertexAttribI4usvEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribIPointer, 30, "glVertexAttribIPointerEXT", "GL_EXT_gpu_shader4", 0) \
    X(glVertexAttribPointer, 20, "", "", 0) \
    X(glViewport, 10, "", "", 0) \
    X(glWaitSync, 32, "", "GL_ARB_sync", 0)


enum GlId : uint32_t {
#define X(n, v, ls, le, f) id_##n,
    SC_GL_FUNCS(X)
#undef X
        kGlCount
};
static_assert(kGlCount == 328, "328 gl* do SimCitysub");

struct GlFnInfo {
    const char *name;       /* símbolo C (sem '_') */
    const char *import;     /* nome do import Mach-O (com '_') */
    uint8_t ver;            /* versão GL mínima (major*10 + minor); 0 = só extensão */
    const char *legacy_sym; /* alias no Legacy 2.1 ("" = o próprio nome) */
    const char *legacy_ext; /* extensão que habilita o alias no Legacy 2.1 ("" = nenhuma) */
    uint8_t flags;
};

constexpr GlFnInfo kInfo[kGlCount] = {
#define X(n, v, ls, le, f) {#n, "_" #n, v, ls, le, f},
    SC_GL_FUNCS(X)
#undef X
};

/* ---- estado -------------------------------------------------------------------------------------- */

struct AtomicStats {
    std::atomic<uint64_t> calls{0}, draw_calls{0}, swap_count{0}, gl_errors{0}, fallback_noop_calls{0};
    std::atomic<uint64_t> unsupported_calls{0}, context_binds{0};
    std::atomic<uint32_t> last_gl_error{0};
};

struct State {
    std::mutex mu;
    std::atomic<void *> ptr[kGlCount] = {};      /* ponto de entrada resolvido (nullptr = sem) */
    std::atomic<ScFn> noop[kGlCount] = {};       /* cache de sc_shims_find (fallback) */
    std::atomic<bool> resolved{false};
    std::atomic<ScGlProfile> profile{ScGlProfile::None};
    ScGlProfileReport report;
    /* contexto SDL3 vinculado */
    std::atomic<SDL_Window *> win{nullptr};
    std::atomic<SDL_GLContext> sdl_ctx{nullptr};
    std::atomic<CGLContextObj> real_cgl{nullptr};
    ScGlRealOptions opts;
    std::atomic<bool> check_errors{false};
    std::atomic<bool> fallback{true};
    std::atomic<bool> census_enabled{false};
    std::atomic<bool> dump_shaders{false};
    std::atomic<uint64_t> fn_calls[kGlCount] = {};
    std::mutex dump_mu;
    std::string dump_dir;
    uint32_t dump_seq = 0;
    std::unordered_map<GLuint, GLenum> shader_types;
    std::unordered_map<GLuint, std::string> shader_files;
    std::unordered_map<GLuint, std::vector<GLuint>> prog_shaders;
    std::unordered_map<GLuint, std::vector<std::pair<GLuint, std::string>>> prog_attribs;
    std::unordered_map<GLuint, std::vector<std::pair<GLuint, std::string>>> prog_frags;
    AtomicStats st;
    /* sc_gl_real_set_pre_swap_hook: chamado antes de SDL_GL_SwapWindow (thread do contexto). */
    std::atomic<ScGlPreSwapHook> pre_swap{nullptr};
    std::atomic<void *> pre_swap_ud{nullptr};
};
State &S() {
    static State s;
    return s;
}

/* Apelido guest do contexto SDL3 nesta thread (handle não real passado a CGLSetCurrentContext). */
thread_local uint64_t t_alias = 0;

void logf(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
void logf(const char *fmt, ...) {
    if (S().opts.quiet) return;
    char buf[512];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(buf, sizeof buf, fmt, ap);
    va_end(ap);
    std::fprintf(stderr, "sc-gl: %s\n", buf);
}

/* ---- resolução de símbolos ----------------------------------------------------------------------- */

void *framework_handle() {
    static void *h = dlopen("/System/Library/Frameworks/OpenGL.framework/OpenGL", RTLD_LAZY | RTLD_LOCAL);
    return h;
}

void *gl_sym(const char *s) {
    void *p = nullptr;
    if (void *h = framework_handle()) p = dlsym(h, s);
    if (!p) p = dlsym(RTLD_DEFAULT, s);
    if (!p && SDL_WasInit(SDL_INIT_VIDEO)) {
        const SDL_FunctionPointer f = SDL_GL_GetProcAddress(s);
        if (f) p = std::bit_cast<void *>(f);
    }
    return p;
}

/* "glFooARB" → "glFoo" (alias limpo no Core quando o sufixado não existe). */
std::string strip_suffix(const char *name) {
    std::string n = name;
    for (const char *suf : {"ARB", "EXT", "APPLE", "NV"}) {
        const size_t k = std::strlen(suf);
        if (n.size() > k && n.compare(n.size() - k, k, suf) == 0) return n.substr(0, n.size() - k);
    }
    return {};
}

using PFN_glGetString = const GLubyte *(*)(GLenum);

/* Perfil do contexto corrente pela GL_VERSION ("4.1 Metal - 91.7" → Core; "2.1 …" → Legacy21). */
ScGlProfile detect_profile(std::set<std::string> *exts) {
    const auto get_string = std::bit_cast<PFN_glGetString>(gl_sym("glGetString"));
    if (!get_string || !CGLGetCurrentContext()) return ScGlProfile::None;
    const char *ver = reinterpret_cast<const char *>(get_string(GL_VERSION));
    if (!ver) return ScGlProfile::None;
    const int major = std::atoi(ver);
    const int minor = std::strchr(ver, '.') ? std::atoi(std::strchr(ver, '.') + 1) : 0;
    const ScGlProfile p = (major > 3 || (major == 3 && minor >= 2)) ? ScGlProfile::Core : ScGlProfile::Legacy21;
    if (exts && p == ScGlProfile::Legacy21) {
        if (const char *e = reinterpret_cast<const char *>(get_string(GL_EXTENSIONS))) {
            std::string all = e, cur;
            for (char ch : all) {
                if (ch == ' ') {
                    if (!cur.empty()) exts->insert(cur);
                    cur.clear();
                } else {
                    cur += ch;
                }
            }
            if (!cur.empty()) exts->insert(cur);
        }
    }
    return p;
}

/* Preenche a tabela para o perfil do contexto corrente. Chamar com S().mu travado. */
void resolve_locked() {
    State &s = S();
    std::set<std::string> exts;
    const ScGlProfile prof = detect_profile(&exts);
    if (prof == ScGlProfile::None) return;
    ScGlProfileReport r;
    r.profile = prof;
    r.total = kGlCount + 9;
    r.cgl = 9;
    for (uint32_t i = 0; i < kGlCount; ++i) {
        const GlFnInfo &f = kInfo[i];
        if (f.ver >= 1 && f.ver <= 21) ++r.legacy_native_max;
        else if (f.legacy_ext[0]) ++r.legacy_ext_max;
        if (f.ver > r.core_max_version) r.core_max_version = f.ver;
        void *p = nullptr;
        bool via_ext = false;
        if (prof == ScGlProfile::Core) {
            p = gl_sym(f.name);
            if (!p) {
                const std::string base = strip_suffix(f.name);
                if (!base.empty()) p = gl_sym(base.c_str());
            }
        } else if (f.ver >= 1 && f.ver <= 21) {
            p = gl_sym(f.name);
        } else if (f.legacy_ext[0] && exts.count(f.legacy_ext)) {
            p = gl_sym(f.legacy_sym[0] ? f.legacy_sym : f.name);
            via_ext = true;
        }
        s.ptr[i].store(p, std::memory_order_release);
        if (!p) ++r.unsupported;
        else if (via_ext) ++r.via_extension;
        else ++r.native;
    }
    s.report = r;
    s.profile.store(prof);
    s.resolved.store(true, std::memory_order_release);
    logf("tabela resolvida: perfil %s, %u nativas + %u por extensão + %u sem caminho (+ %u CGL)",
         prof == ScGlProfile::Core ? "Core" : "Legacy 2.1", r.native, r.via_extension, r.unsupported, r.cgl);
}

void ensure_resolved() {
    State &s = S();
    if (s.resolved.load(std::memory_order_acquire)) return;
    std::lock_guard<std::mutex> g(s.mu);
    if (!s.resolved.load(std::memory_order_relaxed)) resolve_locked();
}

/* ---- caminho lento comum ------------------------------------------------------------------------- */

void neutral_ret(CpuCtx *ctx) {
    ctx->rax = 0;
    ctx->xmm[0] = ScXmm{};
    ret(ctx);
}

ScFn noop_for(uint32_t i) {
    State &s = S();
    ScFn f = s.noop[i].load(std::memory_order_relaxed);
    if (!f) {
        f = sc_shims_find(kInfo[i].import);
        s.noop[i].store(f, std::memory_order_relaxed);
    }
    return f;
}

/* true → seguir com a chamada real em `p`; false → já tratada (fallback no-op / sem caminho). */
__attribute__((noinline)) bool slow_path(CpuCtx *ctx, uint32_t i, void *&p) {
    State &s = S();
    if (!CGLGetCurrentContext()) {
        if (!s.fallback.load(std::memory_order_relaxed))
            fatal(ctx, "sc-gl: %s sem contexto OpenGL corrente (e fallback no-op desligado)", kInfo[i].name);
        s.st.fallback_noop_calls.fetch_add(1, std::memory_order_relaxed);
        log_once(kInfo[i].import, "sc-gl: %s sem contexto GL corrente → shim no-op", kInfo[i].name);
        if (ScFn f = noop_for(i)) f(ctx);
        else neutral_ret(ctx);
        return false;
    }
    if (!p) {
        ensure_resolved();
        p = s.ptr[i].load(std::memory_order_acquire);
        if (!p) {
            s.st.unsupported_calls.fetch_add(1, std::memory_order_relaxed);
            if (!s.opts.quiet) log_once(kInfo[i].import, "sc-gl: %s sem ponto de entrada no perfil atual → no-op", kInfo[i].name);
            neutral_ret(ctx);
            return false;
        }
    }
    return true;
}

using PFN_glGetError = GLenum (*)();

__attribute__((noinline)) void check_error_after(uint32_t i) {
    static const auto get_error = std::bit_cast<PFN_glGetError>(gl_sym("glGetError"));
    if (!get_error) return;
    const GLenum e = get_error();
    if (e != GL_NO_ERROR) {
        S().st.gl_errors.fetch_add(1, std::memory_order_relaxed);
        S().st.last_gl_error.store(e, std::memory_order_relaxed);
        logf("%s → glGetError 0x%04X", kInfo[i].name, e);
    }
}

inline void after_call(CpuCtx *ctx, uint32_t i) {
    State &s = S();
    s.st.calls.fetch_add(1, std::memory_order_relaxed);
    if (s.census_enabled.load(std::memory_order_relaxed)) [[unlikely]]
        s.fn_calls[i].fetch_add(1, std::memory_order_relaxed);
    if (kInfo[i].flags & kDraw) s.st.draw_calls.fetch_add(1, std::memory_order_relaxed);
    if (i == id_glGetError) {
        const uint32_t e = static_cast<uint32_t>(ctx->rax);
        if (e != GL_NO_ERROR) {
            s.st.gl_errors.fetch_add(1, std::memory_order_relaxed);
            s.st.last_gl_error.store(e, std::memory_order_relaxed);
        }
    } else if (s.check_errors.load(std::memory_order_relaxed)) [[unlikely]] {
        check_error_after(i);
    }
}

/* M0 wgpu: grava shaders GLSL e vínculos de programa quando --dump-shaders está ativo. */
__attribute__((noinline)) void record_shader_create(GLenum type, GLuint id) {
    State &s = S();
    std::lock_guard<std::mutex> g(s.dump_mu);
    s.shader_types[id] = type;
}

__attribute__((noinline)) void record_shader_source(GLuint shader, GLsizei count, const GLchar *const *strings,
                                                    const GLint *lengths) {
    if (!strings || count <= 0) return;
    State &s = S();
    std::lock_guard<std::mutex> g(s.dump_mu);
    const GLenum ty = s.shader_types.count(shader) ? s.shader_types[shader] : 0;
    const char *ext = (ty == GL_VERTEX_SHADER) ? "vert" : (ty == GL_FRAGMENT_SHADER) ? "frag" :
                      (ty == GL_GEOMETRY_SHADER) ? "geom" : "glsl";
    char fname[128];
    std::snprintf(fname, sizeof fname, "shader_%04u_id%u.%s", ++s.dump_seq, static_cast<unsigned>(shader), ext);
    s.shader_files[shader] = fname;
    std::ofstream out(std::filesystem::path(s.dump_dir) / fname, std::ios::binary);
    if (!out) return;
    for (GLsizei k = 0; k < count; ++k) {
        if (!strings[k]) continue;
        if (lengths && lengths[k] >= 0) out.write(strings[k], lengths[k]);
        else out << strings[k];
    }
}

__attribute__((noinline)) void record_attach_shader(GLuint prog, GLuint shader) {
    State &s = S();
    std::lock_guard<std::mutex> g(s.dump_mu);
    s.prog_shaders[prog].push_back(shader);
}

__attribute__((noinline)) void record_bind_attrib(GLuint prog, GLuint index, const GLchar *name) {
    if (!name) return;
    State &s = S();
    std::lock_guard<std::mutex> g(s.dump_mu);
    s.prog_attribs[prog].emplace_back(index, name);
}

__attribute__((noinline)) void record_bind_frag(GLuint prog, GLuint color, const GLchar *name) {
    if (!name) return;
    State &s = S();
    std::lock_guard<std::mutex> g(s.dump_mu);
    s.prog_frags[prog].emplace_back(color, name);
}

__attribute__((noinline)) void record_link_program(GLuint prog) {
    State &s = S();
    std::lock_guard<std::mutex> g(s.dump_mu);
    std::ofstream out(std::filesystem::path(s.dump_dir) / "programs.jsonl", std::ios::app);
    if (!out) return;
    out << "{\"program\":" << prog << ",\"shaders\":[";
    bool first = true;
    for (GLuint sh : s.prog_shaders[prog]) {
        if (!first) out << ',';
        first = false;
        const auto it = s.shader_files.find(sh);
        out << '"' << (it != s.shader_files.end() ? it->second : std::to_string(sh)) << '"';
    }
    out << "],\"attribs\":[";
    first = true;
    for (const auto &[idx, nm] : s.prog_attribs[prog]) {
        if (!first) out << ',';
        first = false;
        out << "{\"loc\":" << idx << ",\"name\":\"" << nm << "\"}";
    }
    out << "],\"frags\":[";
    first = true;
    for (const auto &[idx, nm] : s.prog_frags[prog]) {
        if (!first) out << ',';
        first = false;
        out << "{\"loc\":" << idx << ",\"name\":\"" << nm << "\"}";
    }
    out << "]}\n";
}

/* ---- thunk tipado -------------------------------------------------------------------------------- */

template <uint32_t I, class Sig>
struct GlThunk;

template <uint32_t I, class R, class... A>
struct GlThunk<I, R(A...)> {
    static void fn(CpuCtx *ctx) {
        void *p = S().ptr[I].load(std::memory_order_acquire);
        if (!p || !CGLGetCurrentContext()) [[unlikely]] {
            if (!slow_path(ctx, I, p)) return;
        }
        ArgCursor c(ctx);
        std::tuple<A...> args{next_arg<A>(c)...}; // chaves: avaliação da esquerda para a direita
        const auto f = std::bit_cast<R (*)(A...)>(p);
        if constexpr (std::is_void_v<R>) {
            std::apply(f, args);
            if constexpr (I == id_glShaderSource) {
                if (S().dump_shaders.load(std::memory_order_relaxed)) [[unlikely]]
                    record_shader_source(std::get<0>(args), std::get<1>(args), std::get<2>(args), std::get<3>(args));
            } else if constexpr (I == id_glAttachShader) {
                if (S().dump_shaders.load(std::memory_order_relaxed)) [[unlikely]]
                    record_attach_shader(std::get<0>(args), std::get<1>(args));
            } else if constexpr (I == id_glBindAttribLocation) {
                if (S().dump_shaders.load(std::memory_order_relaxed)) [[unlikely]]
                    record_bind_attrib(std::get<0>(args), std::get<1>(args), std::get<2>(args));
            } else if constexpr (I == id_glBindFragDataLocation) {
                if (S().dump_shaders.load(std::memory_order_relaxed)) [[unlikely]]
                    record_bind_frag(std::get<0>(args), std::get<1>(args), std::get<2>(args));
            } else if constexpr (I == id_glLinkProgram) {
                if (S().dump_shaders.load(std::memory_order_relaxed)) [[unlikely]]
                    record_link_program(std::get<0>(args));
            }
        } else {
            const R rv = std::apply(f, args);
            set_ret(ctx, rv);
            if constexpr (I == id_glCreateShader) {
                if (S().dump_shaders.load(std::memory_order_relaxed)) [[unlikely]]
                    record_shader_create(std::get<0>(args), rv);
            }
        }
        after_call(ctx, I);
        ret(ctx);
    }
};

/* ---- CGL ----------------------------------------------------------------------------------------- */

void ret_cgl(CpuCtx *ctx, CGLError e) {
    set_ret(ctx, static_cast<int32_t>(e));
    ret(ctx);
}

bool call_noop(CpuCtx *ctx, const char *import) {
    S().st.fallback_noop_calls.fetch_add(1, std::memory_order_relaxed);
    if (ScFn f = sc_shims_find(import)) {
        f(ctx);
        return true;
    }
    return false;
}

/* Handle guest → CGLContextObj real: o do SDL3 (inclusive apelidos, com janela vinculada) ou o
 * contexto real corrente; nullptr = desconhecido (sem janela → fallback no-op). */
CGLContextObj real_of(uint64_t h) {
    State &s = S();
    if (h == 0) return nullptr;
    CGLContextObj sdl = s.real_cgl.load();
    if (sdl && (h == addr(sdl) || s.win.load())) return sdl;
    CGLContextObj cur = CGLGetCurrentContext();
    if (cur && h == addr(cur)) return cur;
    return nullptr;
}

/* CGLContextObj CGLGetCurrentContext(void) */
void s_CGLGetCurrentContext(CpuCtx *ctx) {
    State &s = S();
    CGLContextObj cur = CGLGetCurrentContext();
    if (s.win.load()) {
        ctx->rax = !cur ? 0 : (cur == s.real_cgl.load() && t_alias) ? t_alias : addr(cur);
        ret(ctx);
        return;
    }
    if (cur) {
        ctx->rax = addr(cur);
        ret(ctx);
        return;
    }
    if (!call_noop(ctx, "_CGLGetCurrentContext")) neutral_ret(ctx);
}

/* CGLError CGLSetCurrentContext(CGLContextObj ctx) */
void s_CGLSetCurrentContext(CpuCtx *ctx) {
    State &s = S();
    const uint64_t h = a0(ctx);
    SDL_Window *w = s.win.load();
    if (!w) {
        if (h == 0 || real_of(h)) {
            ret_cgl(ctx, CGLSetCurrentContext(real_of(h)));
            return;
        }
        if (!call_noop(ctx, "_CGLSetCurrentContext")) ret_cgl(ctx, kCGLNoError);
        return;
    }
    s.st.context_binds.fetch_add(1, std::memory_order_relaxed);
    if (h == 0) {
        t_alias = 0;
        ret_cgl(ctx, SDL_GL_MakeCurrent(w, nullptr) ? kCGLNoError : kCGLBadContext);
        return;
    }
    const bool ok = CGLGetCurrentContext() == s.real_cgl.load() || SDL_GL_MakeCurrent(w, s.sdl_ctx.load());
    t_alias = h == addr(s.real_cgl.load()) ? 0 : h;
    if (!ok) logf("CGLSetCurrentContext: SDL_GL_MakeCurrent falhou: %s", SDL_GetError());
    ret_cgl(ctx, ok ? kCGLNoError : kCGLBadContext);
}

/* CGLError CGLFlushDrawable(CGLContextObj ctx) */
void s_CGLFlushDrawable(CpuCtx *ctx) {
    State &s = S();
    if (SDL_Window *w = s.win.load()) {
        if (ScGlPreSwapHook hook = s.pre_swap.load(std::memory_order_acquire)) hook(s.pre_swap_ud.load(std::memory_order_acquire));
        if (!SDL_GL_SwapWindow(w)) {
            log_once("sc-gl-swap", "sc-gl: SDL_GL_SwapWindow falhou: %s", SDL_GetError());
            ret_cgl(ctx, kCGLBadDrawable);
            return;
        }
        s.st.swap_count.fetch_add(1, std::memory_order_relaxed);
        ret_cgl(ctx, kCGLNoError);
        return;
    }
    CGLContextObj r = real_of(a0(ctx));
    if (!r) r = CGLGetCurrentContext();
    if (r) {
        const CGLError e = CGLFlushDrawable(r);
        if (e == kCGLNoError) s.st.swap_count.fetch_add(1, std::memory_order_relaxed);
        ret_cgl(ctx, e);
        return;
    }
    if (!call_noop(ctx, "_CGLFlushDrawable")) ret_cgl(ctx, kCGLNoError);
}

/* CGLError CGLLockContext(CGLContextObj ctx) / CGLUnlockContext */
void s_CGLLockContext(CpuCtx *ctx) {
    if (CGLContextObj r = real_of(a0(ctx))) return ret_cgl(ctx, CGLLockContext(r));
    if (!call_noop(ctx, "_CGLLockContext")) ret_cgl(ctx, kCGLNoError);
}
void s_CGLUnlockContext(CpuCtx *ctx) {
    if (CGLContextObj r = real_of(a0(ctx))) return ret_cgl(ctx, CGLUnlockContext(r));
    if (!call_noop(ctx, "_CGLUnlockContext")) ret_cgl(ctx, kCGLNoError);
}

/* CGLError CGLGetParameter(CGLContextObj ctx, CGLContextParameter pname, GLint *params) */
void s_CGLGetParameter(CpuCtx *ctx) {
    State &s = S();
    const auto pname = static_cast<CGLContextParameter>(u32(a1(ctx)));
    const uint64_t params = a2(ctx);
    if (s.win.load() && pname == kCGLCPSwapInterval) {
        int v = 0;
        if (!SDL_GL_GetSwapInterval(&v)) return ret_cgl(ctx, kCGLBadContext);
        if (params) store<int32_t>(params, v);
        return ret_cgl(ctx, params ? kCGLNoError : kCGLBadAddress);
    }
    if (CGLContextObj r = real_of(a0(ctx))) return ret_cgl(ctx, CGLGetParameter(r, pname, ptr<GLint>(params)));
    if (!call_noop(ctx, "_CGLGetParameter")) ret_cgl(ctx, kCGLBadContext);
}

/* CGLError CGLSetParameter(CGLContextObj ctx, CGLContextParameter pname, const GLint *params) — não é
 * import do SimCitysub; exposto por dlsym. */
void s_CGLSetParameter(CpuCtx *ctx) {
    State &s = S();
    const auto pname = static_cast<CGLContextParameter>(u32(a1(ctx)));
    const uint64_t params = a2(ctx);
    if (s.win.load() && pname == kCGLCPSwapInterval) {
        if (!params) return ret_cgl(ctx, kCGLBadAddress);
        return ret_cgl(ctx, SDL_GL_SetSwapInterval(load<int32_t>(params)) ? kCGLNoError : kCGLBadValue);
    }
    if (CGLContextObj r = real_of(a0(ctx))) return ret_cgl(ctx, CGLSetParameter(r, pname, ptr<const GLint>(params)));
    ret_cgl(ctx, kCGLNoError);
}

/* CGLError CGLQueryRendererInfo(GLuint display_mask, CGLRendererInfoObj *rend, GLint *nrend) — real; se a
 * máscara vinda da plataforma (headless: 1) não casar com nenhum display, repete com todos. */
void s_CGLQueryRendererInfo(CpuCtx *ctx) {
    const GLuint mask = u32(a0(ctx));
    CGLRendererInfoObj obj = nullptr;
    GLint n = 0;
    CGLError e = CGLQueryRendererInfo(mask, &obj, &n);
    if (e != kCGLNoError && mask != 0xFFFFFFFFu) e = CGLQueryRendererInfo(0xFFFFFFFFu, &obj, &n);
    if (a1(ctx)) store<uint64_t>(a1(ctx), addr(obj));
    if (a2(ctx)) store<int32_t>(a2(ctx), n);
    ret_cgl(ctx, e);
}

/* CGLError CGLDescribeRenderer(CGLRendererInfoObj obj, GLint rend_num, CGLRendererProperty prop, GLint *value) */
void s_CGLDescribeRenderer(CpuCtx *ctx) {
    ret_cgl(ctx, CGLDescribeRenderer(ptr<_CGLRendererInfoObject>(a0(ctx)), i32(a1(ctx)),
                                     static_cast<CGLRendererProperty>(u32(a2(ctx))), ptr<GLint>(a3(ctx))));
}

/* CGLError CGLDestroyRendererInfo(CGLRendererInfoObj obj) */
void s_CGLDestroyRendererInfo(CpuCtx *ctx) {
    ret_cgl(ctx, CGLDestroyRendererInfo(ptr<_CGLRendererInfoObject>(a0(ctx))));
}

/* ---- tabela dos 337 ------------------------------------------------------------------------------ */

const Entry kGlReal[] = {
    // CGL (9)
    SC_SHIM("_CGLDescribeRenderer", s_CGLDescribeRenderer),
    SC_SHIM("_CGLDestroyRendererInfo", s_CGLDestroyRendererInfo),
    SC_SHIM("_CGLFlushDrawable", s_CGLFlushDrawable),
    SC_SHIM("_CGLGetCurrentContext", s_CGLGetCurrentContext),
    SC_SHIM("_CGLGetParameter", s_CGLGetParameter),
    SC_SHIM("_CGLLockContext", s_CGLLockContext),
    SC_SHIM("_CGLQueryRendererInfo", s_CGLQueryRendererInfo),
    SC_SHIM("_CGLSetCurrentContext", s_CGLSetCurrentContext),
    SC_SHIM("_CGLUnlockContext", s_CGLUnlockContext),
    // gl* (328)
#define X(n, v, ls, le, f) SC_SHIM("_" #n, (&GlThunk<id_##n, std::remove_pointer_t<decltype(&::n)>>::fn)),
    SC_GL_FUNCS(X)
#undef X
};
static_assert(std::size(kGlReal) == 337, "337 imports de OpenGL");

const std::map<std::string_view, ScFn> &real_by_name() {
    static const std::map<std::string_view, ScFn> m = [] {
        std::map<std::string_view, ScFn> r;
        for (const Entry &e : kGlReal) r.emplace(e.name, e.fn);
        return r;
    }();
    return m;
}

/* Parece import de OpenGL.framework? (_CGL… ou _gl seguido de maiúscula; "_glob" é de libSystem.) */
bool looks_like_gl(std::string_view n) {
    if (n.starts_with("_CGL")) return true;
    return n.size() > 3 && n.starts_with("_gl") && n[3] >= 'A' && n[3] <= 'Z';
}

} // namespace
} // namespace sc_shim

using namespace sc_shim;

/* ---- API pública --------------------------------------------------------------------------------- */

size_t sc_gl_real_import_count() { return std::size(kGlReal); }
const char *sc_gl_real_import_name(size_t i) { return i < std::size(kGlReal) ? kGlReal[i].name : nullptr; }

ScFn sc_gl_real_find(std::string_view import_name) {
    if (import_name == "CGLSetParameter" || import_name == "_CGLSetParameter") return &s_CGLSetParameter;
    const auto &m = real_by_name();
    auto it = m.find(import_name);
    return it == m.end() ? nullptr : it->second;
}

bool sc_register_gl_real_shims(ScRuntime &rt, std::string *err) {
    const auto &m = real_by_name();
    ScLoader *l = rt.loader();
    std::set<std::string_view> seen;
    std::string extra;
    for (uint32_t id = 0; id < l->import_count(); ++id) {
        if (l->import_is_data(id)) continue;
        const std::string_view n = l->import_name(id);
        auto it = m.find(n);
        if (it == m.end()) {
            if (looks_like_gl(n)) extra += " " + std::string(n);
            continue;
        }
        if (!rt.register_import(id, it->second, err)) return false;
        seen.insert(it->first);
    }
    if (seen.size() != std::size(kGlReal) || !extra.empty()) {
        if (err) {
            *err = "sc_register_gl_real_shims: " + std::to_string(seen.size()) + "/" + std::to_string(std::size(kGlReal)) +
                   " imports de OpenGL registrados;";
            for (const Entry &e : kGlReal)
                if (!seen.count(e.name)) *err += std::string(" faltando ") + e.name;
            if (!extra.empty()) *err += " | imports GL fora da tabela:" + extra;
        }
        return false;
    }
    sc_shims_dlsym_register("CGLSetParameter", &s_CGLSetParameter);
    if (err) err->clear();
    return true;
}

void sc_gl_real_set_sdl_window(void *sdl_window, void *sdl_gl_context) {
    State &s = S();
    std::lock_guard<std::mutex> g(s.mu);
    auto *w = static_cast<SDL_Window *>(sdl_window);
    auto c = static_cast<SDL_GLContext>(sdl_gl_context);
    t_alias = 0;
    if (!w || !c) {
        s.win.store(nullptr);
        s.sdl_ctx.store(nullptr);
        s.real_cgl.store(nullptr);
        return;
    }
    if (!SDL_GL_MakeCurrent(w, c)) logf("sc_gl_real_set_sdl_window: SDL_GL_MakeCurrent falhou: %s", SDL_GetError());
    s.real_cgl.store(CGLGetCurrentContext());
    s.sdl_ctx.store(c);
    s.win.store(w);
    s.st.context_binds.fetch_add(1, std::memory_order_relaxed);
    s.resolved.store(false);
    resolve_locked();
}

ScGlProfile sc_gl_real_profile() { return S().profile.load(); }

void sc_gl_real_set_pre_swap_hook(ScGlPreSwapHook fn, void *ud) {
    State &s = S();
    s.pre_swap.store(nullptr, std::memory_order_release);
    s.pre_swap_ud.store(ud, std::memory_order_release);
    s.pre_swap.store(fn, std::memory_order_release);
}

bool sc_gl_real_create_window(const ScGlWindowConfig &cfg, ScGlWindow *out, std::string *err) {
    auto fail = [&](const char *what) {
        if (err) *err = std::string(what) + ": " + SDL_GetError();
        return false;
    };
    if (!out) {
        if (err) *err = "sc_gl_real_create_window: out nulo";
        return false;
    }
    *out = ScGlWindow{};
    /* Desliga macOS Fullscreen Spaces para permitir fullscreen Direct-to-Display (bypass do
     * WindowServer → mais FPS, troca instantânea e sem conflito com o botão verde do macOS). */
    SDL_SetHint(SDL_HINT_VIDEO_MAC_FULLSCREEN_SPACES, "0");
    if (!SDL_WasInit(SDL_INIT_VIDEO) && !SDL_InitSubSystem(SDL_INIT_VIDEO)) return fail("SDL_InitSubSystem(VIDEO)");
    SDL_GL_ResetAttributes();
    if (cfg.core_profile) {
        SDL_GL_SetAttribute(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_CORE);
        SDL_GL_SetAttribute(SDL_GL_CONTEXT_MAJOR_VERSION, 3);
        SDL_GL_SetAttribute(SDL_GL_CONTEXT_MINOR_VERSION, 2);
        SDL_GL_SetAttribute(SDL_GL_CONTEXT_FLAGS, SDL_GL_CONTEXT_FORWARD_COMPATIBLE_FLAG);
    } else {
        SDL_GL_SetAttribute(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_COMPATIBILITY);
        SDL_GL_SetAttribute(SDL_GL_CONTEXT_MAJOR_VERSION, 2);
        SDL_GL_SetAttribute(SDL_GL_CONTEXT_MINOR_VERSION, 1);
    }
    SDL_GL_SetAttribute(SDL_GL_DOUBLEBUFFER, 1);
    SDL_GL_SetAttribute(SDL_GL_RED_SIZE, 8);
    SDL_GL_SetAttribute(SDL_GL_GREEN_SIZE, 8);
    SDL_GL_SetAttribute(SDL_GL_BLUE_SIZE, 8);
    SDL_GL_SetAttribute(SDL_GL_ALPHA_SIZE, 8);
    SDL_GL_SetAttribute(SDL_GL_DEPTH_SIZE, cfg.depth_bits);
    SDL_GL_SetAttribute(SDL_GL_STENCIL_SIZE, cfg.stencil_bits);
    if (cfg.msaa_samples > 0) {
        SDL_GL_SetAttribute(SDL_GL_MULTISAMPLEBUFFERS, 1);
        SDL_GL_SetAttribute(SDL_GL_MULTISAMPLESAMPLES, cfg.msaa_samples);
    }
    SDL_WindowFlags flags = SDL_WINDOW_OPENGL;
    if (cfg.hidden) flags |= SDL_WINDOW_HIDDEN;
    else flags |= SDL_WINDOW_RESIZABLE;
    if (cfg.high_pixel_density) flags |= SDL_WINDOW_HIGH_PIXEL_DENSITY;
    SDL_Window *w = SDL_CreateWindow(cfg.title ? cfg.title : "", cfg.width, cfg.height, flags);
    if (!w) return fail("SDL_CreateWindow");
    SDL_GLContext c = SDL_GL_CreateContext(w);
    if (!c) {
        const bool r = fail("SDL_GL_CreateContext");
        SDL_DestroyWindow(w);
        return r;
    }
    SDL_GL_MakeCurrent(w, c);
    SDL_GL_SetSwapInterval(cfg.swap_interval);
    sc_gl_real_set_sdl_window(w, c);
    out->sdl_window = w;
    out->sdl_gl_context = c;
    out->profile = sc_gl_real_profile();
    if (cfg.core_profile && out->profile != ScGlProfile::Core) {
        if (err) *err = "sc_gl_real_create_window: pedido 3.2 Core, contexto devolvido não é Core";
        sc_gl_real_destroy_window(out);
        return false;
    }
    return true;
}

void sc_gl_real_destroy_window(ScGlWindow *w) {
    if (!w) return;
    State &s = S();
    if (w->sdl_window && s.win.load() == w->sdl_window) sc_gl_real_set_sdl_window(nullptr, nullptr);
    if (w->sdl_gl_context) {
        SDL_GL_MakeCurrent(static_cast<SDL_Window *>(w->sdl_window), nullptr);
        SDL_GL_DestroyContext(static_cast<SDL_GLContext>(w->sdl_gl_context));
    }
    if (w->sdl_window) SDL_DestroyWindow(static_cast<SDL_Window *>(w->sdl_window));
    *w = ScGlWindow{};
}

void sc_gl_real_set_options(const ScGlRealOptions &opts) {
    State &s = S();
    std::lock_guard<std::mutex> g(s.mu);
    s.opts = opts;
    s.check_errors.store(opts.check_errors);
    s.fallback.store(opts.fallback_noop_without_context);
    s.census_enabled.store(opts.enable_census);
    if (!opts.dump_shaders_dir.empty()) {
        std::lock_guard<std::mutex> dg(s.dump_mu);
        std::error_code ec;
        std::filesystem::create_directories(opts.dump_shaders_dir, ec);
        s.dump_dir = opts.dump_shaders_dir;
        s.dump_shaders.store(!ec);
    } else {
        s.dump_shaders.store(false);
    }
}

ScGlStats sc_gl_real_stats() {
    const AtomicStats &a = S().st;
    ScGlStats r;
    r.calls = a.calls.load();
    r.draw_calls = a.draw_calls.load();
    r.swap_count = a.swap_count.load();
    r.gl_errors = a.gl_errors.load();
    r.last_gl_error = a.last_gl_error.load();
    r.fallback_noop_calls = a.fallback_noop_calls.load();
    r.unsupported_calls = a.unsupported_calls.load();
    r.context_binds = a.context_binds.load();
    return r;
}

void sc_gl_real_reset_stats() {
    AtomicStats &a = S().st;
    a.calls = 0;
    a.draw_calls = 0;
    a.swap_count = 0;
    a.gl_errors = 0;
    a.last_gl_error = 0;
    a.fallback_noop_calls = 0;
    a.unsupported_calls = 0;
    a.context_binds = 0;
}

ScGlProfileReport sc_gl_real_profile_report() {
    State &s = S();
    std::lock_guard<std::mutex> g(s.mu);
    return s.report;
}

bool sc_gl_real_write_census(const std::string &path) {
    State &s = S();
    std::vector<std::pair<uint64_t, uint32_t>> rows;
    rows.reserve(kGlCount);
    uint64_t total = 0;
    uint32_t active = 0;
    for (uint32_t i = 0; i < kGlCount; ++i) {
        const uint64_t c = s.fn_calls[i].load(std::memory_order_relaxed);
        rows.emplace_back(c, i);
        total += c;
        if (c > 0) ++active;
    }
    std::sort(rows.begin(), rows.end(), [](const auto &a, const auto &b) {
        return a.first != b.first ? a.first > b.first : a.second < b.second;
    });
    std::error_code ec;
    const auto parent = std::filesystem::path(path).parent_path();
    if (!parent.empty()) std::filesystem::create_directories(parent, ec);
    std::ofstream out(path);
    if (!out) return false;
    out << "# sc-gl census: active=" << active << "/" << kGlCount << " total_calls=" << total << "\n";
    out << "calls\tname\tmin_gl_ver\tflags\n";
    for (const auto &[c, idx] : rows) {
        out << c << '\t' << kInfo[idx].name << '\t' << static_cast<unsigned>(kInfo[idx].ver) << '\t'
            << ((kInfo[idx].flags & kDraw) ? "draw" : "-") << '\n';
    }
    return static_cast<bool>(out);
}
