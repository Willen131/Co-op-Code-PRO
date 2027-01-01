include(FetchContent)

# Use the same verified archive for offline and network builds.
set(archive "${CMAKE_CURRENT_SOURCE_DIR}/../../.cache/whisper-src/whisper.tar.gz")
if(NOT EXISTS "${archive}")
  set(archive "https://codeload.github.com/ggml-org/whisper.cpp/tar.gz/refs/tags/v1.8.2")
endif()
FetchContent_Declare(whisper_cpp URL "${archive}"
  URL_HASH SHA256=bcee25589bb8052d9e155369f6759a05729a2022d2a8085c1aa4345108523077
  DOWNLOAD_EXTRACT_TIMESTAMP TRUE)

# Isolate upstream C/C++ sources from the parent project's strict C++ flags.
get_directory_property(parent_options COMPILE_OPTIONS)
set_property(DIRECTORY PROPERTY COMPILE_OPTIONS "")
if(MSVC)
  add_compile_options($<$<COMPILE_LANGUAGE:CXX>:/GR->)
else()
  add_compile_options($<$<COMPILE_LANGUAGE:CXX>:-fno-rtti>)
endif()
set(CMAKE_POLICY_DEFAULT_CMP0077 NEW)
set(BUILD_SHARED_LIBS OFF)
set(WHISPER_ALL_WARNINGS OFF)
foreach(feature NATIVE SSE42 AVX AVX2 BMI2 FMA F16C AVX_VNNI AVX512 LLAMAFILE
                OPENMP BLAS CUDA METAL ACCELERATE CCACHE BACKEND_DL CPU_REPACK)
  set(GGML_${feature} OFF)
endforeach()
FetchContent_MakeAvailable(whisper_cpp)
if(MINGW)
  set_target_properties(whisper ggml ggml-cpu ggml-base PROPERTIES PREFIX "lib")
endif()
set_property(DIRECTORY PROPERTY COMPILE_OPTIONS "${parent_options}")

# Whisper does not expose the CPU backend's pool. Redirect only its compute
# calls, leaving the upstream implementation and explicitly supplied pools intact.
set(cpu_backend "${whisper_cpp_SOURCE_DIR}/ggml/src/ggml-cpu/ggml-cpu.cpp")
set_source_files_properties("${cpu_backend}" TARGET_DIRECTORY ggml-cpu PROPERTIES
  COMPILE_DEFINITIONS "ggml_graph_compute=coop_speech_graph_compute")
target_sources(ggml-cpu PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/src/decode_workers.cpp")

# Only the matrix kernel may emit AVX instructions. Returning false from
# llamafile_sgemm selects ggml's portable matmul on unsupported CPUs.
if(CMAKE_SYSTEM_PROCESSOR MATCHES "^(AMD64|amd64|x86_64|X86_64)$")
  set(kernel "${whisper_cpp_SOURCE_DIR}/ggml/src/ggml-cpu/llamafile/sgemm.cpp")
  target_sources(ggml-cpu PRIVATE "${kernel}" "${CMAKE_CURRENT_SOURCE_DIR}/src/dispatch.cpp")
  target_compile_definitions(ggml-cpu PRIVATE GGML_USE_LLAMAFILE=1)
  if(MSVC)
    set(simd_flags /arch:AVX2)
  else()
    set(simd_flags -mavx2 -mf16c -mfma)
  endif()
  set_source_files_properties("${kernel}" TARGET_DIRECTORY ggml-cpu PROPERTIES
    COMPILE_OPTIONS "${simd_flags}" COMPILE_DEFINITIONS "llamafile_sgemm=coop_sgemm_avx2")
endif()
