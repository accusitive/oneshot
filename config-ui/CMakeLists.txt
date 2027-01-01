cmake_minimum_required(VERSION 3.21)

# --- Compiler choice -------------------------------------------------------
# clang on every platform, as requested: clang-cl on native Windows
# (MSVC ABI, what packaging/windows/build.ps1 and CI use there), clang++ on
# Linux and for the GNU-target cross builds. A toolchain file or an
# explicit -DCMAKE_CXX_COMPILER always wins over this auto-detection.
# clang-cl only with the Ninja generator: the Visual Studio generator
# expects MSVC (packaging/windows/build.ps1 passes Ninja+clang-cl explicitly
# when both are available, and otherwise uses the VS/MSVC default).
if(WIN32 AND NOT CMAKE_CXX_COMPILER AND CMAKE_GENERATOR STREQUAL "Ninja")
    find_program(_oneshot_clang_cl NAMES clang-cl)
    if(_oneshot_clang_cl)
        set(CMAKE_C_COMPILER "${_oneshot_clang_cl}" CACHE FILEPATH "C compiler" FORCE)
        set(CMAKE_CXX_COMPILER "${_oneshot_clang_cl}" CACHE FILEPATH "C++ compiler" FORCE)
    endif()
endif()
if(NOT CMAKE_CXX_COMPILER)
    find_program(_oneshot_clangxx NAMES clang++)
    if(_oneshot_clangxx)
        set(CMAKE_CXX_COMPILER "${_oneshot_clangxx}" CACHE FILEPATH "C++ compiler" FORCE)
    endif()
endif()
if(NOT CMAKE_C_COMPILER)
    find_program(_oneshot_clang NAMES clang)
    if(_oneshot_clang)
        set(CMAKE_C_COMPILER "${_oneshot_clang}" CACHE FILEPATH "C compiler" FORCE)
    endif()
endif()

project(oneshot_config VERSION 0.4.2 LANGUAGES C CXX)
# Keep the version above in sync with Cargo.toml (packaging uses it).

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

# Dear ImGui v1.91.9b (ships dx11/win32 and x11/opengl3 backends), same
# pin as the ../imguiglass proof of concept this UI is adapted from.
# Packaging (Arch PKGBUILD) passes ONESHOT_IMGUI_SOURCE_DIR pointing at
# a checksummed tarball extraction so the build needs no network.
include(FetchContent)
if(ONESHOT_IMGUI_SOURCE_DIR)
    FetchContent_Declare(imgui SOURCE_DIR "${ONESHOT_IMGUI_SOURCE_DIR}")
else()
    FetchContent_Declare(
        imgui
        GIT_REPOSITORY https://github.com/ocornut/imgui.git
        GIT_TAG v1.91.9b
    )
endif()
FetchContent_MakeAvailable(imgui)
set(IMGUI_DIR ${imgui_SOURCE_DIR})

# Core only: imgui_demo.cpp is deliberately excluded to keep the
# binary lean (ShowDemoWindow is never used).
set(IMGUI_CORE_SOURCES
    ${IMGUI_DIR}/imgui.cpp
    ${IMGUI_DIR}/imgui_draw.cpp
    ${IMGUI_DIR}/imgui_tables.cpp
    ${IMGUI_DIR}/imgui_widgets.cpp
)

if(WIN32)
    # Windows backend: borderless Win32/D3D11 window, DXGI desktop
    # duplication behind the liquid-glass panel (windows_main.cpp).
    add_executable(oneshot-config WIN32
        src/windows_main.cpp
        src/ui_config.cpp
        src/recent_screenshots.cpp
        src/config_file.cpp
        ${IMGUI_CORE_SOURCES}
        ${IMGUI_DIR}/backends/imgui_impl_win32.cpp
        ${IMGUI_DIR}/backends/imgui_impl_dx11.cpp
    )
    target_include_directories(oneshot-config PRIVATE ${IMGUI_DIR} src)
    target_compile_definitions(oneshot-config PRIVATE
        UNICODE _UNICODE WIN32_LEAN_AND_MEAN NOMINMAX)
    target_link_libraries(oneshot-config PRIVATE d3d11 dxgi d3dcompiler shell32 ole32 dwmapi)
    if(MSVC)
        target_compile_options(oneshot-config PRIVATE /W4)
    endif()
    if(CMAKE_CXX_COMPILER_ID STREQUAL "Clang" AND NOT MSVC)
        # GNU-driver clang: native MinGW target, or the
        # windows-gnu cross toolchain (cmake/windows-gnu.toolchain.cmake).
        # -municode selects the wide (wWinMain) CRT startup mingw lacks
        # by default; -static with lld keeps the exe runnable on a
        # stock Windows install with no MinGW DLLs alongside (GNU ld
        # mishandles this libstdc++'s duplicate comdat sections; lld
        # does not, and needs to be installed on the build host).
        target_link_options(oneshot-config PRIVATE
            -municode -mwindows -fuse-ld=lld -pthread -static -s)
    endif()
else()
    # Linux backend: GLFW window (X11 flavour) + OpenGL 3.3 rendering
    # the same panel, with a flat backdrop instead of the glass shader
    # (linux_main.cpp). X11 only, like the daemon.
    #
    # GLFW is fetched like ImGui (pinned 3.4) so the build is
    # deterministic and always the X11 flavour — a system glfw may
    # be the Wayland-only build. Packaging passes
    # ONESHOT_GLFW_SOURCE_DIR (checksummed tarball). Set
    # ONESHOT_USE_SYSTEM_GLFW=ON to use a system glfw3 instead.
    set(GLFW_BUILD_EXAMPLES OFF CACHE BOOL "" FORCE)
    set(GLFW_BUILD_TESTS OFF CACHE BOOL "" FORCE)
    set(GLFW_BUILD_DOCS OFF CACHE BOOL "" FORCE)
    set(GLFW_INSTALL OFF CACHE BOOL "" FORCE)
    # X11 only, like the daemon: GLFW's Wayland support otherwise
    # hard-fails configure when wayland-scanner is absent (clean
    # Ubuntu/Arch-chroot builds), for no benefit here. Override
    # with -DGLFW_BUILD_WAYLAND=ON (needs wayland-scanner and the
    # wayland-client headers) if ever wanted.
    if(NOT DEFINED GLFW_BUILD_WAYLAND)
        set(GLFW_BUILD_WAYLAND OFF CACHE BOOL "" FORCE)
    endif()
    if(ONESHOT_GLFW_SOURCE_DIR)
        FetchContent_Declare(glfw SOURCE_DIR "${ONESHOT_GLFW_SOURCE_DIR}")
        FetchContent_MakeAvailable(glfw)
    elseif(NOT ONESHOT_USE_SYSTEM_GLFW)
        FetchContent_Declare(
            glfw
            GIT_REPOSITORY https://github.com/glfw/glfw.git
            GIT_TAG 3.4
            GIT_SHALLOW TRUE
        )
        FetchContent_MakeAvailable(glfw)
    else()
        find_package(glfw3 REQUIRED)
    endif()

    add_executable(oneshot-config
        src/linux_main.cpp
        src/ui_config.cpp
        src/recent_screenshots.cpp
        src/config_file.cpp
        ${IMGUI_CORE_SOURCES}
        ${IMGUI_DIR}/backends/imgui_impl_glfw.cpp
        ${IMGUI_DIR}/backends/imgui_impl_opengl3.cpp
    )
    target_include_directories(oneshot-config PRIVATE ${IMGUI_DIR} src)
    find_package(X11 REQUIRED) # XQueryKeymap hotkey recording poll
    find_package(OpenGL REQUIRED)
    target_link_libraries(oneshot-config PRIVATE
        X11::X11 OpenGL::GL glfw dl pthread)
    if(CMAKE_CXX_COMPILER_ID STREQUAL "Clang")
        target_compile_options(oneshot-config PRIVATE -Wall)
    endif()
endif()

set_target_properties(oneshot-config PROPERTIES
    OUTPUT_NAME "oneshot-config"
    RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin"
)

# `cmake --install` support (the Arch PKGBUILD uses it; the Windows
# packaging script copies bin\oneshot-config.exe out of the build tree).
install(TARGETS oneshot-config RUNTIME DESTINATION bin)
