cmake_minimum_required(VERSION 3.20)
project(oneshot_config CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

if(NOT WIN32)
    # The liquid-glass configure window is a Windows/DXGI feature (the
    # daemon's Linux backend has no tray to launch it from). The shared
    # config.ini file still applies there — edit it by hand.
    message(WARNING "oneshot-config is Windows-only; skipping (edit config.ini by hand on this platform)")
    return()
endif()

include(FetchContent)

# Dear ImGui v1.91.9b (ships dx11/win32 backends), same pin as the
# ../imguiglass proof of concept this UI is adapted from.
FetchContent_Declare(
    imgui
    GIT_REPOSITORY https://github.com/ocornut/imgui.git
    GIT_TAG        v1.91.9b
)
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

add_executable(oneshot-config WIN32
    src/windows_main.cpp
    src/ui_config.cpp
    src/config_file.cpp
    ${IMGUI_CORE_SOURCES}
    ${IMGUI_DIR}/backends/imgui_impl_win32.cpp
    ${IMGUI_DIR}/backends/imgui_impl_dx11.cpp
)
target_include_directories(oneshot-config PRIVATE ${IMGUI_DIR} src)
target_link_libraries(oneshot-config PRIVATE d3d11 dxgi d3dcompiler shell32 ole32)
target_compile_definitions(oneshot-config PRIVATE
    UNICODE _UNICODE WIN32_LEAN_AND_MEAN NOMINMAX
)
if(MSVC)
    target_compile_options(oneshot-config PRIVATE /W4)
endif()

# One predictable output location for installer/build.ps1, whatever
# the generator: <build>/bin/oneshot-config.exe.
set_target_properties(oneshot-config PROPERTIES
    OUTPUT_NAME "oneshot-config"
    RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin"
    RUNTIME_OUTPUT_DIRECTORY_DEBUG "${CMAKE_BINARY_DIR}/bin"
    RUNTIME_OUTPUT_DIRECTORY_RELEASE "${CMAKE_BINARY_DIR}/bin"
)
