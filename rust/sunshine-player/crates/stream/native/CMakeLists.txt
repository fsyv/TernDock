cmake_minimum_required(VERSION 3.24)
project(deskferry-stream-native LANGUAGES C)

set(BUILD_TESTING OFF CACHE BOOL "Build the upstream streaming tests")
set(BUILD_SHARED_LIBS OFF CACHE BOOL "Build the dependencies as static archives")
find_package(OpenSSL REQUIRED)
add_subdirectory(moonlight-common-c)

add_library(deskferry_bridge STATIC bridge.c)
target_link_libraries(deskferry_bridge PRIVATE moonlight-common-c)
target_include_directories(deskferry_bridge PRIVATE moonlight-common-c/enet/include)
target_compile_definitions(deskferry_bridge PRIVATE HAS_SOCKLEN_T)
set_property(TARGET deskferry_bridge PROPERTY C_STANDARD 11)
if(MSVC)
  target_compile_options(moonlight-common-c PRIVATE /utf-8)
  target_compile_options(deskferry_bridge PRIVATE /W3 /std:c11 /experimental:c11atomics)
endif()

install(TARGETS deskferry_bridge moonlight-common-c enet ARCHIVE DESTINATION lib)
