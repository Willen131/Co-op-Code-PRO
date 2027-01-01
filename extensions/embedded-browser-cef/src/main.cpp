#include "cef_sidecar_protocol.h"

#include <algorithm>
#include <array>
#include <charconv>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <limits>
#include <memory>
#include <optional>
#include <span>
#include <thread>
#include <type_traits>
#include <vector>

#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#include <shellapi.h>
#include <io.h>

namespace coop::cef {

std::span<HANDLE> unique_child_handles(std::span<HANDLE> candidates) noexcept {
  auto end = candidates.begin();
  for (HANDLE handle : candidates) {
    if (handle && handle != INVALID_HANDLE_VALUE &&
        std::find(candidates.begin(), end, handle) == end) {
      *end++ = handle;
    }
  }
  return candidates.first(static_cast<std::size_t>(end - candidates.begin()));
}

}  // namespace coop::cef
#else
#include <cerrno>
#include <csignal>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>
#endif

#ifdef COOP_WITH_CEF
#include "include/cef_app.h"
#ifdef COOP_CEF_WIN_SANDBOX
#include "include/cef_sandbox_win.h"
#endif
#include <latch>
#if defined(_WIN32)
// Renderer and utility processes can still hold DLL and profile locks after CefShutdown.
class BrowserJob {
 public:
  bool attach(HANDLE browser) {
    if (!job_ || !port_) return false;
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits{};
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    JOBOBJECT_ASSOCIATE_COMPLETION_PORT association{this, port_};
    attached_ = SetInformationJobObject(job_, JobObjectExtendedLimitInformation,
                                        &limits, sizeof(limits)) &&
                SetInformationJobObject(job_, JobObjectAssociateCompletionPortInformation,
                                        &association, sizeof(association)) &&
                AssignProcessToJobObject(job_, browser);
    return attached_;
  }

  ~BrowserJob() {
    if (attached_) {
      DWORD event;
      ULONG_PTR key;
      OVERLAPPED* value;
      const auto deadline = GetTickCount64() + 5000;
      for (;;) {
        const auto now = GetTickCount64();
        if (now >= deadline || !GetQueuedCompletionStatus(
                port_, &event, &key, &value, static_cast<DWORD>(deadline - now))) break;
        if (event == JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO) break;
      }
    }
    if (job_) CloseHandle(job_);
    if (port_) CloseHandle(port_);
  }

 private:
  HANDLE job_ = CreateJobObjectW(nullptr, nullptr);
  HANDLE port_ = CreateIoCompletionPort(INVALID_HANDLE_VALUE, nullptr, 0, 1);
  bool attached_ = false;
};

static bool inheritable(HANDLE handle) noexcept {
  DWORD flags = 0;
  return handle && handle != INVALID_HANDLE_VALUE && GetHandleInformation(handle, &flags) &&
         (flags & HANDLE_FLAG_INHERIT) != 0;
}

static HANDLE inherited_standard_handle(DWORD stream) noexcept {
  HANDLE handle = GetStdHandle(stream);
  return inheritable(handle) ? handle : nullptr;
}

static bool create_control_process(const std::wstring& exe, std::wstring& command,
                                   std::span<const HANDLE, 3> channels,
                                   PROCESS_INFORMATION& process) noexcept try {
  for (HANDLE channel : channels) {
    if (channel && (!inheritable(channel) || GetFileType(channel) != FILE_TYPE_PIPE)) return false;
  }
  STARTUPINFOEXW startup{};
  auto& info = startup.StartupInfo;
  info.cb = sizeof(startup);
  info.hStdInput = inherited_standard_handle(STD_INPUT_HANDLE);
  info.hStdOutput = inherited_standard_handle(STD_OUTPUT_HANDLE);
  info.hStdError = inherited_standard_handle(STD_ERROR_HANDLE);
  if (info.hStdInput || info.hStdOutput || info.hStdError) info.dwFlags = STARTF_USESTDHANDLES;
  std::array<HANDLE, 6> candidates{info.hStdInput, info.hStdOutput, info.hStdError,
                                   channels[0], channels[1], channels[2]};
  auto handles = coop::cef::unique_child_handles(candidates);
  // Leave dynamic code and Win32k available to V8 and the browser process.
#ifdef PROCESS_CREATION_MITIGATION_POLICY_HEAP_TERMINATE_ALWAYS_ON
  DWORD64 policy = PROCESS_CREATION_MITIGATION_POLICY_DEP_ENABLE |
                   PROCESS_CREATION_MITIGATION_POLICY_HEAP_TERMINATE_ALWAYS_ON |
                   PROCESS_CREATION_MITIGATION_POLICY_BOTTOM_UP_ASLR_ALWAYS_ON;
#else
  DWORD policy = PROCESS_CREATION_MITIGATION_POLICY_DEP_ENABLE;
#endif
  const DWORD count = handles.empty() ? 1 : 2;
  SIZE_T bytes = 0;
  if (InitializeProcThreadAttributeList(nullptr, count, 0, &bytes) ||
      GetLastError() != ERROR_INSUFFICIENT_BUFFER || !bytes) return false;
  auto storage = std::make_unique<std::byte[]>(bytes);
  auto list = reinterpret_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(storage.get());
  if (!InitializeProcThreadAttributeList(list, count, 0, &bytes)) return false;
  using AttributeList = std::unique_ptr<std::remove_pointer_t<LPPROC_THREAD_ATTRIBUTE_LIST>,
                                        decltype(&DeleteProcThreadAttributeList)>;
  AttributeList cleanup(list, DeleteProcThreadAttributeList);
  if (!handles.empty() &&
      !UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles.data(),
                                 handles.size_bytes(), nullptr, nullptr)) return false;
  if (!UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
                                 &policy, sizeof(policy), nullptr, nullptr)) return false;
  startup.lpAttributeList = list;
  return CreateProcessW(exe.c_str(), command.data(), nullptr, nullptr, handles.empty() ? FALSE : TRUE,
                        CREATE_NO_WINDOW | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
                        nullptr, nullptr, &info, &process) != FALSE;
} catch (...) {
  return false;
}

// Chromium checks --remote-debugging-pipe before CEF invokes the app callback.
// Forward the inherited handles unchanged under a private switch.
static int launch_control_child(const std::wstring& exe, std::uintptr_t input,
                                std::uintptr_t output, const coop::cef::GpuChannelConfig& gpu) noexcept try {
  const auto token = std::to_wstring(GetCurrentProcessId()) + L"-" +
      std::to_wstring(std::chrono::steady_clock::now().time_since_epoch().count());
  auto cache = std::filesystem::temp_directory_path() / (L"coop-cef-" + token);
  std::wstring command = L"\"" + exe + L"\" --coop-control-pipe=" + token +
      L" --cdp-in-handle=" + std::to_wstring(input) +
      L" --cdp-out-handle=" + std::to_wstring(output);
  if (gpu.host_pid) command += L" --host-pid=" + std::to_wstring(gpu.host_pid);
  if (gpu.texture_channel)
    command += L" --texture-handle=" + std::to_wstring(*gpu.texture_channel);
  if (gpu.software) command += L" --software-fallback";
  if (gpu.luid_low || gpu.luid_high) {
    command += L" --adapter-luid=" + std::to_wstring(gpu.luid_low) +
               L":" + std::to_wstring(gpu.luid_high);
  }
  std::array<HANDLE, 3> channels{reinterpret_cast<HANDLE>(input), reinterpret_cast<HANDLE>(output),
      reinterpret_cast<HANDLE>(gpu.texture_channel.value_or(0))};
  PROCESS_INFORMATION process{};
  if (!std::filesystem::create_directory(cache)) return 5;
  DWORD code = 5;
  if (create_control_process(exe, command, channels, process)) {
    BrowserJob job;
    if (!job.attach(process.hProcess) || ResumeThread(process.hThread) == DWORD(-1))
      TerminateProcess(process.hProcess, 5);
    CloseHandle(process.hThread);
    if (WaitForSingleObject(process.hProcess, INFINITE) == WAIT_OBJECT_0)
      GetExitCodeProcess(process.hProcess, &code);
    CloseHandle(process.hProcess);
  }
  // Chromium retains locks on profile files until the browser process exits.
  std::error_code ignored;
  std::filesystem::remove_all(cache, ignored);
  return static_cast<int>(code);
} catch (...) {
  return 5;
}
#endif
#endif

namespace {

#ifdef COOP_WITH_CEF
class CoopCefApp final : public CefApp, public CefBrowserProcessHandler {
 public:
  CefRefPtr<CefBrowserProcessHandler> GetBrowserProcessHandler() noexcept override try {
    return this;
  } catch (...) { return nullptr; }
  void OnContextInitialized() noexcept override try { ready.count_down(); } catch (...) {}
#ifdef _WIN32
  void OnBeforeChildProcessLaunch(CefRefPtr<CefCommandLine> command) noexcept override try {
    if (!command) return;
    const auto hint = coop::cef::current_gpu_channel();
    if (command->GetSwitchValue("type") == "gpu-process" && !hint.software &&
        (hint.luid_low || hint.luid_high)) {
      command->AppendSwitchWithValue("use-adapter-luid",
          std::to_string(hint.luid_high) + "," + std::to_string(hint.luid_low));
    }
  } catch (...) { /* The adapter hint is optional. */ }
#endif
  std::latch ready{1};

 private:
  IMPLEMENT_REFCOUNTING(CoopCefApp);
};
#endif

using Handle = std::uintptr_t;

std::optional<Handle> descriptor(int fd) noexcept {
#ifdef _WIN32
#ifdef _MSC_VER
  auto previous = _set_thread_local_invalid_parameter_handler(
      [](const wchar_t*, const wchar_t*, const wchar_t*, unsigned, uintptr_t) {});
#endif
  const auto handle = _get_osfhandle(fd);
#ifdef _MSC_VER
  _set_thread_local_invalid_parameter_handler(previous);
#endif
  if (handle == -1 || handle == -2 || handle == 0) return {};
  return static_cast<Handle>(handle);
#else
  if (fcntl(fd, F_GETFD) == -1) return {};
  return static_cast<Handle>(fd);
#endif
}

std::optional<Handle> parse_handle(std::string_view value) noexcept {
  const bool hex = value.starts_with("0x") || value.starts_with("0X");
  if (hex) value.remove_prefix(2);
  if (value.empty()) return {};
  Handle result;
  auto end = value.data() + value.size();
  auto parsed = std::from_chars(value.data(), end, result, hex ? 16 : 10);
  if (parsed.ec != std::errc{} || parsed.ptr != end) return {};
#ifdef _WIN32
  if (result <= 2) return descriptor(static_cast<int>(result));
  if (GetFileType(reinterpret_cast<HANDLE>(result)) != FILE_TYPE_PIPE) return {};
#else
  if (result > std::numeric_limits<int>::max()) return {};
  return descriptor(static_cast<int>(result));
#endif
  return result;
}

bool control_pipe(Handle handle) noexcept {
#ifdef _WIN32
  return GetFileType(reinterpret_cast<HANDLE>(handle)) == FILE_TYPE_PIPE;
#else
  struct stat info{};
  return fstat(static_cast<int>(handle), &info) == 0 &&
         (S_ISFIFO(info.st_mode) || S_ISSOCK(info.st_mode));
#endif
}

}  // namespace

static int run_sidecar(int argc, char** argv) noexcept try {
#ifdef COOP_WITH_CEF
#ifdef _WIN32
  CefMainArgs main_args(GetModuleHandleW(nullptr));
#else
  CefMainArgs main_args(argc, argv);
#endif
#ifdef COOP_CEF_WIN_SANDBOX
  CefScopedSandboxInfo scoped_sandbox;
  void* sandbox_info = scoped_sandbox.sandbox_info();
  if (!sandbox_info) return 5;
#else
  void* sandbox_info = nullptr;
#endif
  const int subprocess = CefExecuteProcess(main_args, nullptr, sandbox_info);
  if (subprocess >= 0) return subprocess;
#endif
  using namespace coop::cef;
  if (argc == 2 && std::string_view(argv[1]) == "--protocol-version") {
    std::printf("%u\n", COOP_CEF_SIDECAR_PROTOCOL_VERSION);
    return 0;
  }
  bool pipe = false;
#if defined(COOP_WITH_CEF) && defined(_WIN32)
  std::string cache_token;
#endif
  GpuChannelConfig gpu;
  bool has_adapter = false;
  std::optional<Handle> input, output, texture_channel;
  std::uint32_t host_pid = 0;
  for (int i = 1; i < argc; ++i) {
    std::string_view arg(argv[i]);
    if (arg.starts_with("--remote-debugging-port")) {
      std::fputs("TCP debugging is disabled\n", stderr);
      return 2;
    }
#if defined(COOP_WITH_CEF) && defined(_WIN32)
    if (arg.starts_with("--coop-control-pipe=")) {
      cache_token = arg.substr(arg.find('=') + 1);
      if (pipe || cache_token.empty() || cache_token.find_first_not_of("0123456789-") != arg.npos)
        return 2;
      pipe = true;
      continue;
    }
#endif
    if (arg == kPipeSwitch) {
      if (pipe) return 2;
#if defined(COOP_WITH_CEF) && !defined(_WIN32)
      static char private_switch[] = "--coop-control-pipe";
      argv[i] = private_switch;
#endif
      pipe = true;
      continue;
    }
    auto eq = arg.find('=');
    auto flag = arg.substr(0, eq);
    if (arg == "--software-fallback") {
      gpu.software = true;
      continue;
    }
    if (flag == "--adapter-luid") {
      if (has_adapter || (eq == arg.npos && ++i == argc)) return 2;
      auto val = eq == arg.npos ? std::string_view(argv[i]) : arg.substr(eq + 1);
      auto colon = val.find(':');
      if (colon == val.npos) return 2;
      auto parse = [](std::string_view s, auto& number) {
        auto end = s.data() + s.size();
        auto r = std::from_chars(s.data(), end, number);
        return r.ec == std::errc{} && r.ptr == end;
      };
      if (!parse(val.substr(0, colon), gpu.luid_low) ||
          !parse(val.substr(colon + 1), gpu.luid_high)) return 2;
      has_adapter = true;
      continue;
    }
    if (flag == "--host-pid") {
      if (host_pid || (eq == arg.npos && ++i == argc)) return 2;
      auto val = eq == arg.npos ? std::string_view(argv[i]) : arg.substr(eq + 1);
      auto parsed = std::from_chars(val.data(), val.data() + val.size(), host_pid);
      if (parsed.ec != std::errc{} || parsed.ptr != val.data() + val.size() || !host_pid) return 2;
      continue;
    }
    if (flag != "--cdp-in-handle" && flag != "--cdp-out-handle" && flag != "--texture-handle") {
      return 2;
    }
    auto& channel = flag == "--cdp-in-handle" ? input
                  : (flag == "--cdp-out-handle" ? output : texture_channel);
    if (channel || (eq == arg.npos && ++i == argc)) return 2;
    channel = parse_handle(eq == arg.npos ? std::string_view(argv[i]) : arg.substr(eq + 1));
    if (!channel) return 2;
  }
  gpu.host_pid = host_pid;
  gpu.texture_channel = texture_channel;
  configure_gpu_channel(gpu);
  if (!pipe) {
    std::fprintf(stderr, "usage: coop-cef-sidecar --protocol-version | %s\n", kPipeSwitch);
    return 2;
  }
#ifndef _WIN32
  std::signal(SIGPIPE, SIG_IGN);
#endif
  auto control = descriptor(0);
  if (!input && !output) {
    input = descriptor(kChildReadFd);
    output = descriptor(kChildWriteFd);
    if (!input && !output) {
      input = control;
      output = descriptor(1);
    }
  }
  if (!input || !output || input == output) return 2;
#if defined(COOP_WITH_CEF) && defined(_WIN32)
  wchar_t exe[32768];
  auto length = GetModuleFileNameW(nullptr, exe, std::size(exe));
  if (!length || length >= std::size(exe)) return 5;
  if (cache_token.empty()) return launch_control_child(std::wstring(exe, length), *input, *output, gpu);
#endif
  if (control == input || (control && !control_pipe(*control))) control.reset();
#ifdef COOP_WITH_CEF
  CefRefPtr<CoopCefApp> app(new CoopCefApp);
  CefSettings settings;
  settings.windowless_rendering_enabled = true;
  settings.multi_threaded_message_loop = true;
  // The sidecar owns the debugging descriptors. Chromium must not open a second pipe.
  settings.command_line_args_disabled = true;
#if defined(_WIN32) && !defined(COOP_CEF_WIN_SANDBOX)
  settings.no_sandbox = true;
#else
  settings.no_sandbox = false;
#endif
#ifdef _WIN32
  CefString(&settings.browser_subprocess_path) = std::wstring(exe, length);
  const auto cache = std::filesystem::temp_directory_path() / ("coop-cef-" + cache_token);
  if (!std::filesystem::is_directory(cache)) return 5;
#else
  CefString(&settings.browser_subprocess_path) = std::filesystem::canonical("/proc/self/exe").string();
  const auto pid = getpid();
  auto cache = std::filesystem::temp_directory_path() / ("coop-cef-" + std::to_string(pid) + "-" +
      std::to_string(std::chrono::steady_clock::now().time_since_epoch().count()));
  if (!std::filesystem::create_directory(cache)) return 5;
#endif
  CefString(&settings.root_cache_path) = cache.native();
  settings.log_severity = LOGSEVERITY_DISABLE;
  if (!CefInitialize(main_args, settings, app, sandbox_info)) {
#ifndef _WIN32
    std::error_code ignored;
    std::filesystem::remove_all(cache, ignored);
#endif
    return 5;
  }
  app->ready.wait();
  const auto result = run_pipe(*input, *output, control);
  CefShutdown();
#ifndef _WIN32
  std::error_code ignored;
  std::filesystem::remove_all(cache, ignored);
#endif
  return result;
#else
  return run_pipe(*input, *output, control);
#endif
} catch (...) {
  return 3;
}

#ifdef _WIN32
static int run_windows_sidecar() noexcept try {
  int argc = 0;
  auto args = CommandLineToArgvW(GetCommandLineW(), &argc);
  if (!args) return 3;
  std::unique_ptr<void, decltype(&LocalFree)> owner(args, LocalFree);
  std::vector<std::string> utf8(argc);
  std::vector<char*> argv(argc + 1);
  for (int i = 0; i < argc; ++i) {
    int size = WideCharToMultiByte(CP_UTF8, 0, args[i], -1, nullptr, 0, nullptr, nullptr);
    if (!size) return 3;
    utf8[i].resize(size);
    argv[i] = utf8[i].data();
    if (!WideCharToMultiByte(CP_UTF8, 0, args[i], -1, argv[i], size, nullptr, nullptr)) return 3;
  }
  if (argc == 2 && std::string_view(argv[1]) == "--protocol-version" &&
      !descriptor(1) && AttachConsole(ATTACH_PARENT_PROCESS))
    std::freopen("CONOUT$", "w", stdout);
  return run_sidecar(argc, argv.data());
} catch (...) {
  return 3;
}
// Match the Windows SDK declaration, which has no exception specification.
int WINAPI wWinMain(HINSTANCE, HINSTANCE, PWSTR, int) {
  return run_windows_sidecar();
}
#else
int main(int argc, char** argv) noexcept try { return run_sidecar(argc, argv); } catch (...) { return 3; }
#endif
