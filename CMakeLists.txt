cmake_minimum_required(VERSION 3.24)
project(coop_native_cpp VERSION 0.2.0 LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)
include(CTest)

if(MSVC)
  add_compile_options(/W4 /WX /EHsc /GR- /utf-8 /Zc:__cplusplus)
else()
  add_compile_options(-Wall -Wextra -Wpedantic -Werror -fno-rtti)
endif()

# Strict FFI safety invariant:
# All C++20 libraries in native-cpp/ build as static archives with pure C-ABI boundaries.
# Every C++ exception MUST be caught inside the extern "C" boundary and converted into
# an explicit CoopFfiStatus error code; unwinding across FFI is strictly prohibited.
add_subdirectory(native-cpp/os-capture)
add_subdirectory(native-cpp/speech-engine)
add_subdirectory(native-cpp/media-recorder)
