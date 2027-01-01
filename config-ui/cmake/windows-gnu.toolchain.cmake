# Cross-build oneshot-config.exe for Windows from a Linux/macOS host:
#
#   cmake -S config-ui -B build-cross-windows \
#       --toolchain config-ui/cmake/windows-gnu.toolchain.cmake
#   cmake --build build-cross-windows
#
# Requires clang, lld (ld.lld, used for the static link; see
# CMakeLists.txt), and a MinGW-w64 sysroot (Arch: the mingw-w64-*
# packages providing /usr/x86_64-w64-mingw32; Debian: g++-mingw-w64
# and friends). clang's driver finds the MinGW headers/libs under
# the sysroot; set ONESHOT_MINGW_ROOT (-DONESHOT_MINGW_ROOT=...) or
# the MINGW_ROOT env var if yours lives elsewhere.
#
# The output is a regular MinGW-target exe (static libstdc++/libgcc,
# see CMakeLists.txt), not an MSVC-ABI binary: it needs no MSVC
# runtime on the target machine, unlike the native clang-cl build.

set(CMAKE_SYSTEM_NAME Windows)
set(CMAKE_SYSTEM_PROCESSOR x86_64)

set(CMAKE_C_COMPILER clang CACHE FILEPATH "C compiler")
set(CMAKE_CXX_COMPILER clang++ CACHE FILEPATH "C++ compiler")
set(CMAKE_C_COMPILER_TARGET x86_64-w64-windows-gnu)
set(CMAKE_CXX_COMPILER_TARGET x86_64-w64-windows-gnu)

# FetchContent clones ImGui with the host git; nothing to try-run.
set(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)

# CMake looks for the build program with target-platform naming when
# cross-compiling and misses a plain host `ninja`; find it explicitly
# (overridable with -DCMAKE_MAKE_PROGRAM=...).
if(NOT CMAKE_MAKE_PROGRAM)
    find_program(CMAKE_MAKE_PROGRAM NAMES ninja ninja.exe)
endif()

set(_mingw_root "")
if(DEFINED ONESHOT_MINGW_ROOT AND ONESHOT_MINGW_ROOT)
    set(_mingw_root "${ONESHOT_MINGW_ROOT}")
elseif(DEFINED ENV{MINGW_ROOT} AND NOT "$ENV{MINGW_ROOT}" STREQUAL "")
    set(_mingw_root "$ENV{MINGW_ROOT}")
elseif(EXISTS "/usr/x86_64-w64-mingw32")
    set(_mingw_root "/usr/x86_64-w64-mingw32")
endif()
if(_mingw_root)
    set(CMAKE_FIND_ROOT_PATH "${_mingw_root}")
endif()

set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_PACKAGE ONLY)
