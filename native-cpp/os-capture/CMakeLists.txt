add_library(coop_os_capture STATIC src/capture_api.cpp src/win32_titlebar.cpp
  src/win32_uia_dxgi.cpp src/linux_capture.cpp src/webauthn.cpp)
target_compile_features(coop_os_capture PUBLIC cxx_std_20)
if(WIN32)
  target_link_libraries(coop_os_capture PUBLIC dwmapi comctl32 gdi32 user32 ole32
    oleaut32 uiautomationcore windowscodecs uuid)
endif()
target_include_directories(coop_os_capture PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}/include")

if(BUILD_TESTING)
  if(WIN32 OR (UNIX AND NOT APPLE))
    add_executable(os_capture_test tests/os_capture_test.cpp)
    target_link_libraries(os_capture_test PRIVATE coop_os_capture)
    add_test(NAME os_capture_test COMMAND os_capture_test)
  endif()

  set(COOP_WEBVIEW2_SDK "${CMAKE_CURRENT_SOURCE_DIR}/../../.cache/webview2-sdk/build/native"
      CACHE PATH "Unpacked WebView2 SDK native directory")
  if(WIN32 AND EXISTS "${COOP_WEBVIEW2_SDK}/include/WebView2.h")
    add_executable(webview2_test tests/webview2_test.cpp)
    target_include_directories(webview2_test SYSTEM PRIVATE "${COOP_WEBVIEW2_SDK}/include")
    target_link_libraries(webview2_test PRIVATE coop_os_capture shell32)
    if(MSVC)
      target_link_libraries(webview2_test PRIVATE
        "${COOP_WEBVIEW2_SDK}/${MSVC_CXX_ARCHITECTURE_ID}/WebView2LoaderStatic.lib" version)
    endif()
    add_test(NAME webview2_test COMMAND webview2_test)
  endif()
endif()
