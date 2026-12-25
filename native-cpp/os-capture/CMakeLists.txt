add_library(coop_os_capture STATIC src/capture_api.cpp src/win32_titlebar.cpp
  src/win32_uia_dxgi.cpp src/linux_capture.cpp src/webauthn.cpp)
target_compile_features(coop_os_capture PUBLIC cxx_std_20)
if(WIN32)
  target_link_libraries(coop_os_capture PUBLIC dwmapi comctl32 gdi32 user32 ole32
    oleaut32 uiautomationcore windowscodecs uuid)
endif()
target_include_directories(coop_os_capture PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}/include")

add_executable(os_capture_test EXCLUDE_FROM_ALL tests/os_capture_test.cpp)
target_link_libraries(os_capture_test PRIVATE coop_os_capture)
