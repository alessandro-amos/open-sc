# sc_diff_fn_targets.cmake — Fase 5: harness diferencial por função (sc_diff_fn).
#
#   alvo sc_diff_fn          biblioteca: src/sc_diff_fn.cpp (ScDiffEnv, ScDiffArena, grafo, spies, runner)
#   alvo test_diff_fn        testes (-O2 -Wall -Wextra -Wpedantic -Werror; ctest label diff_fn)
#   alvo test_diff_fn_ubsan  os mesmos testes com runtime + shims + harness em -O1 UBSan
#
# As funções REAIS usadas pelos testes (GB::RegionIsValid, EA::StdC::FNV1_String8 + Tolower/Toupper,
# GB::cEcoGameEffect::SetIntParams) são extraídas, na configuração, do código levantado em src/recomp/
# (gerado por `sc-recomp emit`) para ${CMAKE_CURRENT_BINARY_DIR}/sc_diff_fn_lifted.cpp, junto com a
# tabela sc_diff_fn_lifted_fns (ScLiftedFnEntry) que o ScDiffEnv põe na tabela direta de dispatch (D4).
#
# Três modos de uso (mesmo padrão de sc_gl_real_targets.cmake):
#   1. include(tools/sc_diff_fn_targets.cmake) no fim de runtime/CMakeLists.txt: reaproveita
#      sc_shims/sc_runtime/sc_loader na variante normal (a UBSan sempre recompila tudo).
#   2. include() num projeto qualquer: monta as dependências a partir das fontes de runtime/.
#   3. Script — gera um projeto scratch, compila e roda as duas variantes:
#        cmake -P runtime/tools/sc_diff_fn_targets.cmake            # em /tmp/sc-diff-fn-build
#        cmake -DSC_DIFF_FN_BUILD_DIR=/outro/dir -P runtime/tools/sc_diff_fn_targets.cmake

get_filename_component(_SC_DFN_TOOLS_DIR "${CMAKE_CURRENT_LIST_DIR}" ABSOLUTE)
get_filename_component(_SC_DFN_RUNTIME_DIR "${_SC_DFN_TOOLS_DIR}/.." ABSOLUTE)
get_filename_component(_SC_DFN_REPO_ROOT "${_SC_DFN_RUNTIME_DIR}/.." ABSOLUTE)

# ---- modo 3: script ------------------------------------------------------------------------------------
if(CMAKE_SCRIPT_MODE_FILE)
  if(NOT DEFINED SC_DIFF_FN_BUILD_DIR)
    set(SC_DIFF_FN_BUILD_DIR "/tmp/sc-diff-fn-build")
  endif()
  if(NOT DEFINED SC_DIFF_FN_BUILD_TYPE)
    set(SC_DIFF_FN_BUILD_TYPE RelWithDebInfo)
  endif()
  set(_src "${SC_DIFF_FN_BUILD_DIR}/src")
  file(MAKE_DIRECTORY "${_src}")
  file(WRITE "${_src}/CMakeLists.txt"
    "# gerado por runtime/tools/sc_diff_fn_targets.cmake (modo script)\n"
    "cmake_minimum_required(VERSION 3.20)\n"
    "project(sc_diff_fn_scratch LANGUAGES C CXX ASM)\n"
    "enable_testing()\n"
    "include(\"${_SC_DFN_TOOLS_DIR}/sc_diff_fn_targets.cmake\")\n")
  execute_process(
    COMMAND ${CMAKE_COMMAND} -S "${_src}" -B "${SC_DIFF_FN_BUILD_DIR}/build"
            -DCMAKE_BUILD_TYPE=${SC_DIFF_FN_BUILD_TYPE} -DCMAKE_OSX_ARCHITECTURES=arm64
    RESULT_VARIABLE _rc)
  if(_rc)
    message(FATAL_ERROR "configure falhou (${_rc})")
  endif()
  execute_process(COMMAND ${CMAKE_COMMAND} --build "${SC_DIFF_FN_BUILD_DIR}/build"
                          --target test_diff_fn test_diff_fn_ubsan --parallel
                  RESULT_VARIABLE _rc)
  if(_rc)
    message(FATAL_ERROR "build falhou (${_rc})")
  endif()
  foreach(_t test_diff_fn test_diff_fn_ubsan)
    execute_process(COMMAND "${SC_DIFF_FN_BUILD_DIR}/build/${_t}" WORKING_DIRECTORY "${_SC_DFN_REPO_ROOT}" RESULT_VARIABLE _rc)
    if(_rc)
      message(FATAL_ERROR "${_t} falhou (${_rc})")
    endif()
  endforeach()
  return()
endif()

# ---- defaults (iguais aos de runtime/CMakeLists.txt) --------------------------------------------------
if(NOT DEFINED SC_REPO_ROOT)
  set(SC_REPO_ROOT "${_SC_DFN_REPO_ROOT}")
endif()
if(NOT DEFINED SC_BINARY_PATH)
  set(SC_BINARY_PATH "/Applications/SimCity.app/Contents/MacOS/SimCitysub")
endif()
if(NOT DEFINED SC_FIXUPS_PATH)
  set(SC_FIXUPS_PATH "${SC_REPO_ROOT}/out/phase1/fixups.bin")
endif()
set(SC_DFN_RT_FLAGS -fno-strict-aliasing -fwrapv -ffp-contract=off)
set(SC_DFN_CXX_FLAGS ${SC_DFN_RT_FLAGS} -Wall -Wextra -Werror)
set(SC_DFN_UBSAN_COPTS -O1 -fsanitize=undefined -fno-sanitize-recover=all -DSC_TSO=1)

# ---- funções reais extraídas de src/recomp ------------------------------------------------------------
# "arquivo relativo a src/recomp|endereço guest (hex, sem 0x)"
# GB::RegionIsValid não tem SO no binário: `sc-recomp emit --file-layout metadata/file_layout.toml`
# a põe em GBEcoCellRegion.cpp (sem a opção, ela fica em GlassBox/GBLib/_no_source.cpp).
# Cada função é copiada inteira: do comentário `// 0xADDR size=` até o fim do `sc_fn_ADDR(CpuCtx*)`,
# o que inclui a função nativa `static` do `--typed --native-sig` (o adaptador só a chama). O
# preâmbulo do arquivo (`sc_off::` do `--typed`) vai junto, num namespace por arquivo.
set(_SC_DFN_LIFTED_SPECS
  "GlassBox/GBLib/source/GBEcoCellRegion.cpp|100396230"
  "Core/UTFKernel/EAStdC/source/EAHashString.cpp|1001b5830"
  "Core/UTFKernel/EAStdC/source/EAHashString.cpp|1001b5850"
  "Core/UTFKernel/EAStdC/source/EAHashString.cpp|1001b5990"
  "GlassBox/GBLib/source/GBEcoGameEffect.cpp|100920440")
set(_SC_DFN_RECOMP_DIR "${SC_REPO_ROOT}/src/recomp")
set(_SC_DFN_LIFTED_CPP "${CMAKE_CURRENT_BINARY_DIR}/sc_diff_fn_lifted.cpp")

function(_sc_dfn_extract_lifted out_ok)
  set(_decls "")
  set(_bodies "")
  set(_table "")
  set(_cur_file "")
  set(_deps "")
  set(_refs_all "")
  set(_typed FALSE)
  set(_unit 0)
  foreach(_spec IN LISTS _SC_DFN_LIFTED_SPECS)
    string(REPLACE "|" ";" _p "${_spec}")
    list(GET _p 0 _rel)
    list(GET _p 1 _addr)
    set(_f "${_SC_DFN_RECOMP_DIR}/${_rel}")
    if(NOT EXISTS "${_f}")
      message(STATUS "sc_diff_fn: ${_f} ausente (rode `sc-recomp emit`)")
      set(${out_ok} FALSE PARENT_SCOPE)
      return()
    endif()
    list(APPEND _deps "${_f}")
    if(NOT _cur_file STREQUAL _f)
      file(READ "${_f}" _txt)
      if(NOT _cur_file STREQUAL "")
        string(APPEND _bodies "} // namespace sc_dfn_u${_unit}\n\n")
        math(EXPR _unit "${_unit} + 1")
      endif()
      set(_cur_file "${_f}")
      # preâmbulo: depois dos #include, até `// Declaracoes` (offsets `sc_off::` do --typed)
      set(_pre "")
      string(FIND "${_txt}" "#include \"sc_typed_rt.h\"\n" _ti)
      string(FIND "${_txt}" "// Declaracoes" _di)
      if(_ti GREATER -1 AND _di GREATER _ti)
        set(_typed TRUE)
        math(EXPR _ps "${_ti} + 25")
        math(EXPR _pl "${_di} - ${_ps}")
        string(SUBSTRING "${_txt}" ${_ps} ${_pl} _pre)
      endif()
      string(APPEND _bodies "namespace sc_dfn_u${_unit} { // src/recomp/${_rel}\n${_pre}")
    endif()
    # nome mangled: linha `// 0xADDR size=0x.. "nome"` antes da função
    set(_hdr_key "// 0x${_addr} size=")
    string(FIND "${_txt}" "${_hdr_key}" _h)
    set(_name "sc_fn_${_addr}")
    if(_h GREATER -1)
      string(SUBSTRING "${_txt}" ${_h} 400 _hl)
      if(_hl MATCHES "\"([^\"]+)\"")
        set(_name "${CMAKE_MATCH_1}")
      endif()
    endif()
    set(_key "extern \"C\" void sc_fn_${_addr}(CpuCtx *ctx) {")
    string(FIND "${_txt}" "${_key}" _s)
    if(_s EQUAL -1)
      message(STATUS "sc_diff_fn: sc_fn_${_addr} não encontrada em ${_rel}")
      set(${out_ok} FALSE PARENT_SCOPE)
      return()
    endif()
    # começa no comentário da função (inclui a nativa `static` do --native-sig, se houver)
    set(_b ${_s})
    if(_h GREATER -1 AND _h LESS _s)
      set(_b ${_h})
    endif()
    math(EXPR _skip "${_s} - ${_b}")
    string(SUBSTRING "${_txt}" ${_b} -1 _tail)
    string(SUBSTRING "${_tail}" ${_skip} -1 _after)
    string(FIND "${_after}" "\n}\n" _e)
    if(_e EQUAL -1)
      message(STATUS "sc_diff_fn: fim de sc_fn_${_addr} não encontrado")
      set(${out_ok} FALSE PARENT_SCOPE)
      return()
    endif()
    math(EXPR _len "${_skip} + ${_e} + 3")
    string(SUBSTRING "${_tail}" 0 ${_len} _body)
    string(REGEX MATCHALL "sc_fn_[0-9a-f]+" _refs "${_body}")
    list(APPEND _refs_all ${_refs})
    math(EXPR _off "0x${_addr} - 0x100000000" OUTPUT_FORMAT HEXADECIMAL)
    string(APPEND _bodies "// ${_name} — extraída de src/recomp/${_rel}\n${_body}\n")
    string(APPEND _table "    {${_off}ull, &sc_fn_${_addr}, \"${_name}\"},\n")
  endforeach()
  string(APPEND _bodies "} // namespace sc_dfn_u${_unit}\n")
  # declarações (globais) de todo sc_fn_ referenciado: as próprias funções e seus chamados diretos
  list(REMOVE_DUPLICATES _refs_all)
  list(SORT _refs_all)
  foreach(_r IN LISTS _refs_all)
    string(APPEND _decls "extern \"C\" void ${_r}(CpuCtx *ctx);\n")
  endforeach()
  list(LENGTH _SC_DFN_LIFTED_SPECS _n)
  set(_content "// GERADO por runtime/tools/sc_diff_fn_targets.cmake a partir de src/recomp (sc-recomp emit). NAO EDITAR.\n")
  string(APPEND _content "#include \"sc_lift_rt.h\"\n")
  if(_typed)
    string(APPEND _content "#include \"sc_typed_rt.h\"\n")
  endif()
  # o preâmbulo traz offsets `sc_off::` usados por funções do arquivo que não foram copiadas
  string(APPEND _content "\n${_decls}\n#pragma clang diagnostic push\n#pragma clang diagnostic ignored \"-Wunused-const-variable\"\n")
  string(APPEND _content "${_bodies}#pragma clang diagnostic pop\n\n")
  string(APPEND _content "extern \"C\" const ScLiftedFnEntry sc_diff_fn_lifted_fns[] = {\n${_table}};\n")
  string(APPEND _content "extern \"C\" const uint32_t sc_diff_fn_lifted_fns_count = ${_n};\n")
  set(_old "")
  if(EXISTS "${_SC_DFN_LIFTED_CPP}")
    file(READ "${_SC_DFN_LIFTED_CPP}" _old)
  endif()
  if(NOT _old STREQUAL _content)
    file(WRITE "${_SC_DFN_LIFTED_CPP}" "${_content}")
  endif()
  set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS ${_deps})
  set(${out_ok} TRUE PARENT_SCOPE)
endfunction()

if(CMAKE_OSX_ARCHITECTURES STREQUAL "x86_64")
  message(STATUS "sc_diff_fn: build x86_64 — harness diferencial só no runtime arm64; alvos não criados")
  return()
endif()
_sc_dfn_extract_lifted(_SC_DFN_HAVE_LIFTED)
if(NOT _SC_DFN_HAVE_LIFTED)
  message(STATUS "sc_diff_fn: código levantado indisponível; alvos não criados")
  return()
endif()

# ---- fontes do runtime --------------------------------------------------------------------------------
set(_R "${_SC_DFN_RUNTIME_DIR}")
set(_SC_DFN_RT_SOURCES
  ${_R}/src/sc_loader.cpp ${_R}/src/sc_recomp_support.cpp ${_R}/src/sc_oracle_bridge.S
  ${_R}/src/sc_runtime.cpp ${_R}/src/sc_eh.cpp ${_R}/src/sc_setjmp.cpp ${_R}/src/sc_eh_register.cpp
  ${_R}/src/shims/sc_shims_register.cpp ${_R}/src/shims/sc_shims_det.cpp ${_R}/src/shims/sc_shims_mem_str.cpp
  ${_R}/src/shims/sc_shims_math_fp.cpp ${_R}/src/shims/sc_shims_variadic.cpp ${_R}/src/shims/sc_shims_io_os.cpp
  ${_R}/src/shims/sc_shims_callbacks.cpp ${_R}/src/shims/sc_shims_mach.cpp ${_R}/src/shims/sc_shims_threads.cpp
  ${_R}/src/shims/sc_shims_cxx.cpp ${_R}/src/shims/sc_shims_data.cpp ${_R}/src/shims/sc_shims_gl_noop.cpp
  ${_R}/src/shims/sc_shims_platform.cpp)
set(_SC_DFN_SYSLIBS)
if(APPLE)
  list(APPEND _SC_DFN_SYSLIBS "-framework CoreFoundation")
endif()

function(_sc_dfn_deps name)
  cmake_parse_arguments(V "" "" "COPTS;LOPTS" ${ARGN})
  add_library(${name} STATIC ${_SC_DFN_RT_SOURCES})
  target_include_directories(${name} PUBLIC ${_R}/include PRIVATE ${_R}/src ${_R}/src/shims)
  target_compile_features(${name} PUBLIC cxx_std_20)
  target_compile_options(${name} PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:${SC_DFN_CXX_FLAGS};${V_COPTS}>")
  target_link_options(${name} PUBLIC ${V_LOPTS})
  target_link_libraries(${name} PUBLIC ${_SC_DFN_SYSLIBS})
endfunction()

if(TARGET sc_shims AND TARGET sc_runtime AND TARGET sc_loader)
  set(_SC_DFN_DEPS sc_shims sc_runtime sc_loader)
else()
  _sc_dfn_deps(sc_diff_fn_deps COPTS -O2 -DSC_TSO=1)
  set(_SC_DFN_DEPS sc_diff_fn_deps)
endif()
_sc_dfn_deps(sc_diff_fn_deps_ubsan COPTS ${SC_DFN_UBSAN_COPTS} LOPTS -fsanitize=undefined)

set(_SC_DFN_PEDANTIC ${SC_DFN_CXX_FLAGS} -Wpedantic)
set(_SC_DFN_DEFS
  SC_TEST_BINARY_PATH="${SC_BINARY_PATH}"
  SC_TEST_FIXUPS_PATH="${SC_FIXUPS_PATH}")

# ---- sc_diff_fn ---------------------------------------------------------------------------------------
add_library(sc_diff_fn STATIC "${_R}/src/sc_diff_fn.cpp")
target_include_directories(sc_diff_fn PUBLIC "${_R}/include" PRIVATE "${_R}/src")
target_compile_features(sc_diff_fn PUBLIC cxx_std_20)
target_compile_options(sc_diff_fn PRIVATE -O2 -DSC_TSO=1 ${_SC_DFN_PEDANTIC})
target_link_libraries(sc_diff_fn PUBLIC ${_SC_DFN_DEPS})

# ---- test_diff_fn -------------------------------------------------------------------------------------
add_executable(test_diff_fn "${_R}/tests/test_diff_fn.cpp" "${_SC_DFN_LIFTED_CPP}")
target_include_directories(test_diff_fn PRIVATE "${_R}/include" "${_R}/src")
target_compile_features(test_diff_fn PRIVATE cxx_std_20)
target_compile_options(test_diff_fn PRIVATE -O2 -DSC_TSO=1 ${_SC_DFN_PEDANTIC})
target_compile_definitions(test_diff_fn PRIVATE ${_SC_DFN_DEFS})
target_link_libraries(test_diff_fn PRIVATE sc_diff_fn)

# ---- test_diff_fn_ubsan (harness + runtime + shims + código levantado sob UBSan) -----------------------
add_executable(test_diff_fn_ubsan "${_R}/tests/test_diff_fn.cpp" "${_R}/src/sc_diff_fn.cpp" "${_SC_DFN_LIFTED_CPP}")
target_include_directories(test_diff_fn_ubsan PRIVATE "${_R}/include" "${_R}/src")
target_compile_features(test_diff_fn_ubsan PRIVATE cxx_std_20)
target_compile_options(test_diff_fn_ubsan PRIVATE ${SC_DFN_UBSAN_COPTS} ${_SC_DFN_PEDANTIC})
target_compile_definitions(test_diff_fn_ubsan PRIVATE ${_SC_DFN_DEFS})
target_link_options(test_diff_fn_ubsan PRIVATE -fsanitize=undefined)
target_link_libraries(test_diff_fn_ubsan PRIVATE sc_diff_fn_deps_ubsan)

if(EXISTS "${SC_BINARY_PATH}" AND EXISTS "${SC_FIXUPS_PATH}")
  add_test(NAME test_diff_fn COMMAND test_diff_fn)
  add_test(NAME test_diff_fn_ubsan COMMAND test_diff_fn_ubsan)
  set_tests_properties(test_diff_fn test_diff_fn_ubsan PROPERTIES LABELS diff_fn TIMEOUT 900)
endif()
