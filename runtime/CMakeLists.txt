# runtime/ — carregador D3 compartilhado (sc-runtime arm64 / sc-oracle x86_64 sob Rosetta 2).
#
#   cmake -S runtime -B out/build-arm64  -DCMAKE_OSX_ARCHITECTURES=arm64  && cmake --build out/build-arm64  && ctest --test-dir out/build-arm64
#   cmake -S runtime -B out/build-x86_64 -DCMAKE_OSX_ARCHITECTURES=x86_64 && cmake --build out/build-x86_64 && ctest --test-dir out/build-x86_64
cmake_minimum_required(VERSION 3.20)
project(sc_runtime LANGUAGES C CXX ASM)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
if(NOT CMAKE_BUILD_TYPE)
  set(CMAKE_BUILD_TYPE RelWithDebInfo)
endif()

if(CMAKE_OSX_ARCHITECTURES MATCHES ";")
  message(FATAL_ERROR "Use uma arquitetura por diretório de build (arm64 ou x86_64), não universal")
endif()

set(SC_WARN -Wall -Wextra -Werror)

get_filename_component(SC_REPO_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/.." ABSOLUTE)
set(SC_BINARY_PATH "/Applications/SimCity.app/Contents/MacOS/SimCitysub" CACHE FILEPATH "SimCitysub original")
set(SC_FIXUPS_PATH "${SC_REPO_ROOT}/out/phase1/fixups.bin" CACHE FILEPATH "fixups.bin gerado por sc-analyze index")

# libsc_loader.a — o .S só tem conteúdo em x86_64 (trampolim do oráculo).
add_library(sc_loader STATIC
  src/sc_loader.cpp
  src/sc_recomp_support.cpp
  src/sc_oracle_bridge.S)
target_include_directories(sc_loader PUBLIC include PRIVATE src)
target_compile_options(sc_loader PRIVATE $<$<COMPILE_LANGUAGE:CXX>:${SC_WARN}>)

add_executable(test_loader tests/test_loader.cpp)
target_link_libraries(test_loader PRIVATE sc_loader)
target_compile_options(test_loader PRIVATE ${SC_WARN})
target_compile_definitions(test_loader PRIVATE
  SC_TEST_BINARY_PATH="${SC_BINARY_PATH}"
  SC_TEST_FIXUPS_PATH="${SC_FIXUPS_PATH}")

enable_testing()
add_test(NAME test_loader COMMAND test_loader)
