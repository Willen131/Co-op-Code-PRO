// Environment creation, browser flag sanitization, and app-origin validation.
HRESULT sanitize_browser_arguments() {
  constexpr auto name = L"WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";
  const auto size = GetEnvironmentVariableW(name, nullptr, 0);
  if (!size) {
    const auto error = GetLastError();
    return error == ERROR_ENVVAR_NOT_FOUND ? S_OK : HRESULT_FROM_WIN32(error);
  }
  std::wstring raw(size, L'\0');
  const auto length = GetEnvironmentVariableW(name, raw.data(), size);
  if (length >= size) return HRESULT_FROM_WIN32(ERROR_MORE_DATA);
  if (!length) return HRESULT_FROM_WIN32(GetLastError());
  raw.resize(length);
  int count{};
  // The first argument has special quoting rules, so supply a dummy executable.
  std::unique_ptr<LPWSTR, decltype(&LocalFree)> args(
      CommandLineToArgvW((L"app " + raw).c_str(), &count), LocalFree);
  if (!args) return HRESULT_FROM_WIN32(GetLastError());
  std::wstring clean;
  bool changed = false;
  constexpr std::wstring_view flag = L"--remote-debugging-port";
  for (int i = 1; i < count; ++i) {
    const std::wstring_view arg(args.get()[i]);
    if (_wcsnicmp(arg.data(), flag.data(), flag.size()) == 0) {
      changed = true;
      if (arg.size() == flag.size() && i + 1 < count &&
          std::wstring_view(args.get()[i + 1]).find_first_not_of(L"0123456789") == arg.npos)
        ++i;
      continue;
    }
    if (!clean.empty()) clean += L' ';
    if (!arg.empty() && arg.find_first_of(L" \t\"") == arg.npos) {
      clean += arg;
      continue;
    }
    clean += L'"';
    size_t slashes = 0;
    for (auto ch : arg) {
      if (ch == L'"') clean.append(slashes + 1, L'\\');
      clean += ch;
      slashes = ch == L'\\' ? slashes + 1 : 0;
    }
    clean.append(slashes, L'\\');
    clean += L'"';
  }
  if (changed && !SetEnvironmentVariableW(name, clean.empty() ? nullptr : clean.c_str()))
    return HRESULT_FROM_WIN32(GetLastError());
  return S_OK;
}

HRESULT create_environment(PCWSTR profile, EnvironmentHandler* handler) {
  const auto status = sanitize_browser_arguments();
  if (FAILED(status)) return status;
#ifdef _MSC_VER
  return CreateCoreWebView2EnvironmentWithOptions(nullptr, profile, nullptr, handler);
#else
  static HMODULE runtime = load_evergreen();
  if (!runtime) return HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND);
  using Create = HRESULT(STDMETHODCALLTYPE*)(BOOL, int, PCWSTR,
      ICoreWebView2EnvironmentOptions*, EnvironmentHandler*);
  auto create = std::bit_cast<Create>(
      GetProcAddress(runtime, "CreateWebViewEnvironmentWithOptionsInternal"));
  if (!create) return HRESULT_FROM_WIN32(ERROR_PROC_NOT_FOUND);
  return create(TRUE, 0, profile, nullptr, handler);
#endif
}

// Pin IPC and grants to the app origin selected by the native caller, including
// its gateway port. WebView2 normalizes an explicit default port away.
std::wstring_view app_origin(std::wstring_view url) noexcept {
  constexpr std::wstring_view fallback = L"http://coop-code.localhost";
  constexpr std::wstring_view gateway = L"http://127.0.0.1";
  const auto origin = url.substr(0, url.find_first_of(L"/?#", 7));
  if (origin == L"http://coop-code.localhost:80") return fallback;
  if (origin == fallback || origin == gateway) return origin;
  if (!origin.starts_with(L"http://127.0.0.1:")) return {};
  const auto port = origin.substr(gateway.size() + 1);
  if (port.empty() || port.size() > 5 || port.front() == L'0' ||
      port.find_first_not_of(L"0123456789") != port.npos ||
      (port.size() == 5 && port > L"65535")) return {};
  return port == L"80" ? gateway : origin;
}
