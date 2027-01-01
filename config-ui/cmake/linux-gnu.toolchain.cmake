# Cross-build oneshot-config for Linux from a Windows host:
#
#   cmake -S config-ui -B build-cross-linux ^
#       --toolchain config-ui/cmake/linux-gnu.toolchain.cmake ^
#       -DCMAKE_SYSROOT=C:/sysroot
#   cmake --build build-cross-linux
#
# Requires clang++ (the GNU driver from the LLVM Windows installer;
# clang-cl is not used for this target) and a Linux sysroot: a tree
# with the target's headers/libs unstripped, e.g. an extracted Arch
# bootstrap tarball, or a rootfs exported from a Linux container.
# Point the LINUX_SYSROOT environment variable at it instead of
# -DCMAKE_SYSROOT if you prefer (the CMakePresets entry does that).
#
# Note the usual cross-compile caveat: the binary links whatever
# glibc/libX11/libGL the sysroot has, so e.g. a current-Arch sysroot
# produces a binary that needs a comparably current glibc at runtime.

set(CMAKE_SYSTEM_NAME Linux)
set(CMAKE_SYSTEM_PROCESSOR x86_64)

if(NOT CMAKE_SYSROOT AND DEFINED ENV{LINUX_SYSROOT} AND NOT "$ENV{LINUX_SYSROOT}" STREQUAL "")
    set(CMAKE_SYSROOT "$ENV{LINUX_SYSROOT}" CACHE PATH "Linux sysroot")
endif()
if(NOT CMAKE_SYSROOT)
    message(FATAL_ERROR
        "linux-gnu.toolchain.cmake: no Linux sysroot. Pass "
        "-DCMAKE_SYSROOT=<path> (or set LINUX_SYSROOT) pointing at a "
        "Linux rootfs with clang-target headers/libs; see the header "
        "comment of this file.")
endif()

find_program(_oneshot_clangxx NAMES clang++)
if(NOT _oneshot_clangxx)
    message(FATAL_ERROR
        "linux-gnu.toolchain.cmake: clang++ not found in PATH. "
        "Install LLVM for Windows (provides the GNU-driver clang++).")
endif()
set(CMAKE_C_COMPILER clang CACHE FILEPATH "C compiler")
set(CMAKE_CXX_COMPILER "${_oneshot_clangxx}" CACHE FILEPATH "C++ compiler")
set(CMAKE_C_COMPILER_TARGET x86_64-linux-gnu)
set(CMAKE_CXX_COMPILER_TARGET x86_64-linux-gnu)

set(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)

# As in the windows-gnu toolchain: find the host build program
# explicitly (overridable with -DCMAKE_MAKE_PROGRAM=...).
if(NOT CMAKE_MAKE_PROGRAM)
    find_program(CMAKE_MAKE_PROGRAM NAMES ninja ninja.exe)
endif()

set(CMAKE_FIND_ROOT_PATH "${CMAKE_SYSROOT}")
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_PACKAGE ONLY)
