# sc_ui_overlay_targets.cmake — Fase 4 (D8): overlay Dear ImGui + SDL3 + OpenGL (arm64 nativo).
#
# Incluir no fim de runtime/CMakeLists.txt (independe dos alvos do loader/runtime guest):
#
#   include(tools/sc_ui_overlay_targets.cmake)
#
# Ou isolado, num projeto scratch:
#
#   cmake_minimum_required(VERSION 3.24); project(x LANGUAGES C CXX); enable_testing()
#   include(<repo>/runtime/tools/sc_ui_overlay_targets.cmake)
#
# Alvos:
#   sc_imgui         estático: Dear ImGui (third_party/imgui, MIT) + backends SDL3/OpenGL3/OpenGL2
#   sc_ui_overlay    estático: runtime/src/sc_ui_overlay.cpp (C++20, -Wall -Wextra -Wpedantic -Werror)
#   test_ui_overlay  teste: cidades reais + janela SDL3 oculta GL 3.2 Core (e 2.1 Legacy) + 5 frames
#
# Só existe no build arm64: o SDL3 do Homebrew (/opt/homebrew) é arm64-only, e o build x86_64
# (oráculo sob Rosetta 2, D9) não tem janela.

if(CMAKE_OSX_ARCHITECTURES STREQUAL "x86_64" OR
   (NOT CMAKE_OSX_ARCHITECTURES AND CMAKE_SYSTEM_PROCESSOR MATCHES "x86_64|AMD64"))
  message(STATUS "sc_ui_overlay: build x86_64 - overlay SDL3/ImGui omitido (só arm64)")
  return()
endif()

set(SC_UI_TOOLS_DIR "${CMAKE_CURRENT_LIST_DIR}")
get_filename_component(SC_UI_RUNTIME_DIR "${SC_UI_TOOLS_DIR}/.." ABSOLUTE)
if(NOT DEFINED SC_REPO_ROOT)
  get_filename_component(SC_REPO_ROOT "${SC_UI_RUNTIME_DIR}/.." ABSOLUTE)
endif()
set(SC_IMGUI_DIR "${SC_REPO_ROOT}/third_party/imgui")

find_package(SDL3 3.2 CONFIG QUIET HINTS /opt/homebrew)
if(NOT TARGET SDL3::SDL3)
  message(STATUS "sc_ui_overlay: SDL3 não encontrado (brew install sdl3) - overlay omitido")
  return()
endif()
find_package(OpenGL REQUIRED)

# ---- Dear ImGui (código de terceiros: sem -Werror, avisos silenciados) ----
if(NOT TARGET sc_imgui)
  add_library(sc_imgui STATIC
    "${SC_IMGUI_DIR}/imgui.cpp"
    "${SC_IMGUI_DIR}/imgui_draw.cpp"
    "${SC_IMGUI_DIR}/imgui_tables.cpp"
    "${SC_IMGUI_DIR}/imgui_widgets.cpp"
    "${SC_IMGUI_DIR}/backends/imgui_impl_sdl3.cpp"
    "${SC_IMGUI_DIR}/backends/imgui_impl_opengl3.cpp"
    "${SC_IMGUI_DIR}/backends/imgui_impl_opengl2.cpp")
  target_include_directories(sc_imgui SYSTEM PUBLIC "${SC_IMGUI_DIR}" "${SC_IMGUI_DIR}/backends")
  target_compile_features(sc_imgui PUBLIC cxx_std_20)
  set_target_properties(sc_imgui PROPERTIES CXX_EXTENSIONS OFF POSITION_INDEPENDENT_CODE ON)
  target_compile_definitions(sc_imgui PUBLIC GL_SILENCE_DEPRECATION IMGUI_DISABLE_OBSOLETE_FUNCTIONS)
  target_compile_options(sc_imgui PRIVATE -O2 -w)
  target_link_libraries(sc_imgui PUBLIC SDL3::SDL3 OpenGL::GL)
endif()

set(SC_UI_COPTS -O2 -Wall -Wextra -Wpedantic -Werror)

# ---- overlay ----
add_library(sc_ui_overlay STATIC "${SC_UI_RUNTIME_DIR}/src/sc_ui_overlay.cpp")
target_include_directories(sc_ui_overlay PUBLIC "${SC_UI_RUNTIME_DIR}/include")
target_compile_features(sc_ui_overlay PUBLIC cxx_std_20)
set_target_properties(sc_ui_overlay PROPERTIES CXX_EXTENSIONS OFF)
target_compile_options(sc_ui_overlay PRIVATE ${SC_UI_COPTS})
target_link_libraries(sc_ui_overlay PUBLIC SDL3::SDL3 OpenGL::GL PRIVATE sc_imgui)

# ---- teste ----
if(NOT DEFINED SC_DATA_DIR)
  set(SC_DATA_DIR "/Applications/SimCity.app/Contents/Resources/SimCityData" CACHE PATH "SimCityData do bundle")
endif()
set(SC_UI_REF_CITY_SAVE "${SC_REPO_ROOT}/tests/ref-city.save" CACHE FILEPATH
    "save da cidade de referência do gate da Fase 4 (opcional)")

add_executable(test_ui_overlay "${SC_UI_RUNTIME_DIR}/tests/test_ui_overlay.cpp")
set_target_properties(test_ui_overlay PROPERTIES CXX_EXTENSIONS OFF)
target_compile_options(test_ui_overlay PRIVATE ${SC_UI_COPTS})
target_compile_definitions(test_ui_overlay PRIVATE
  SC_UI_TEST_DATA_DIR="${SC_DATA_DIR}"
  SC_UI_TEST_REF_SAVE="${SC_UI_REF_CITY_SAVE}")
target_link_libraries(test_ui_overlay PRIVATE sc_ui_overlay)
add_test(NAME test_ui_overlay COMMAND test_ui_overlay)
# Janela oculta precisa de sessão gráfica (WindowServer); sem ela as etapas de GL saem com 77 (SKIP).
set_tests_properties(test_ui_overlay PROPERTIES LABELS "phase4;ui" TIMEOUT 120 SKIP_RETURN_CODE 77)
