// MinGW Evergreen WebView2 runtime discovery.
#ifndef _MSC_VER
// MinGW cannot link Microsoft's C++/WRL static archive. Pin the Evergreen module
// for the process lifetime since the runtime can retain asynchronous callbacks.
HMODULE load_evergreen() {
  constexpr auto key = L"SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\"
                       L"{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
#if defined(__aarch64__)
  constexpr auto arch = L"arm64";
#elif defined(_WIN64)
  constexpr auto arch = L"x64";
#else
  constexpr auto arch = L"x86";
#endif
  for (auto root : {HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER}) {
    wchar_t location[2048]{}, version[64]{};
    DWORD size = sizeof(location);
    const auto flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6432KEY;
    if (RegGetValueW(root, key, L"location", flags, nullptr, location, &size)) continue;
    size = sizeof(version);
    if (RegGetValueW(root, key, L"pv", flags, nullptr, version, &size)) continue;
    const auto path = std::wstring(location) + L"\\" + version + L"\\EBWebView\\" +
                      arch + L"\\EmbeddedBrowserWebView.dll";
    if (auto module = LoadLibraryExW(path.c_str(), nullptr,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)) return module;
  }
  return nullptr;
}

#endif
