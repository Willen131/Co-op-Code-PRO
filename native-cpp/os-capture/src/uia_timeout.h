#pragma once
#include "capture_internal.h"
#include <chrono>
#include <cwchar>
#include <string>
#include <vector>

namespace uia {
using Clock = std::chrono::steady_clock;

// Only value fields cross the process boundary. Neither the title pointer nor
// caller output addresses belong to the helper.
struct Probe {
  uintptr_t window;
  DWORD pid;
  CoopCaptureRect bounds;
  uint32_t width, height;
  uint32_t nodes;
  uint8_t truncated;
  uint32_t size;
  char json[COOP_UIA_MAX_UTF8_BYTES];
};

struct Handle {
  HANDLE value;
  explicit Handle(HANDLE handle) : value(handle) {}
  Handle(const Handle&) = delete;
  Handle& operator=(const Handle&) = delete;
  ~Handle() { if (value) CloseHandle(value); }
};

struct View {
  Probe* data;
  explicit View(HANDLE section) : data(static_cast<Probe*>(
      MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, sizeof(Probe)))) {}
  View(const View&) = delete;
  View& operator=(const View&) = delete;
  ~View() { if (data) UnmapViewOfFile(data); }
};

struct Attributes {
  LPPROC_THREAD_ATTRIBUTE_LIST list;
  ~Attributes() { DeleteProcThreadAttributeList(list); }
};

// lpApplicationName selects the current executable. A private argv[0] lets
// the statically linked probe run before the desktop or server entry point.
inline constexpr wchar_t marker[] = L"coop-os-uia-probe ";

inline CoopOsStatus run(const CoopWindowMetadata& meta, CoopCapturedBuffer& json,
                        uint32_t& nodes, uint8_t& truncated, Clock::duration budget) {
  const auto deadline = Clock::now() + budget;
  Handle job(CreateJobObjectW(nullptr, nullptr));
  JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits{};
  limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
  if (!job.value || !SetInformationJobObject(job.value, JobObjectExtendedLimitInformation,
                                             &limits, sizeof(limits))) return COOP_OS_INTERNAL;

  SECURITY_ATTRIBUTES security{sizeof(SECURITY_ATTRIBUTES), nullptr, TRUE};
  Handle section(CreateFileMappingW(INVALID_HANDLE_VALUE, &security, PAGE_READWRITE, 0,
                                     sizeof(Probe), nullptr));
  if (!section.value) return COOP_OS_INTERNAL;
  View view(section.value);
  if (!view.data) return COOP_OS_INTERNAL;
  auto& probe = *view.data;
  probe.window = meta.window_id;
  probe.pid = meta.process_id;
  probe.bounds = meta.bounds;
  probe.width = meta.image_width;
  probe.height = meta.image_height;

  // Assign the job atomically at creation, even if the parent dies before
  // CreateProcessW returns. The helper inherits only this anonymous section.
  SIZE_T bytes = 0;
  InitializeProcThreadAttributeList(nullptr, 2, 0, &bytes);
  std::vector<unsigned char> storage(bytes);
  auto list = reinterpret_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(storage.data());
  if (!bytes || !InitializeProcThreadAttributeList(list, 2, 0, &bytes)) return COOP_OS_INTERNAL;
  Attributes attributes{list};
  if (!UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &section.value,
                                 sizeof(HANDLE), nullptr, nullptr) ||
      !UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_JOB_LIST, &job.value,
                                 sizeof(HANDLE), nullptr, nullptr)) return COOP_OS_INTERNAL;
  std::wstring path(32768, L'\0');
  const auto length = GetModuleFileNameW(nullptr, path.data(), static_cast<DWORD>(path.size()));
  if (!length || length >= path.size()) return COOP_OS_INTERNAL;
  auto command = marker + std::to_wstring(reinterpret_cast<uintptr_t>(section.value));
  STARTUPINFOEXW startup{};
  startup.StartupInfo.cb = sizeof(startup);
  startup.lpAttributeList = list;
  PROCESS_INFORMATION child{};
  if (!CreateProcessW(path.c_str(), command.data(), nullptr, nullptr, TRUE,
                      CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT, nullptr, nullptr,
                      &startup.StartupInfo, &child)) return COOP_OS_INTERNAL;
  Handle process(child.hProcess);
  CloseHandle(child.hThread);
  const auto remaining = std::chrono::ceil<std::chrono::milliseconds>(deadline - Clock::now());
  const auto wait = WaitForSingleObject(process.value,
      remaining.count() > 0 ? static_cast<DWORD>(remaining.count()) : 0);
  if (wait == WAIT_TIMEOUT) {
    if (TerminateJobObject(job.value, COOP_OS_TIMEOUT))
      WaitForSingleObject(process.value, 100);
    return COOP_OS_TIMEOUT;
  }
  DWORD code{};
  if (wait != WAIT_OBJECT_0 || !GetExitCodeProcess(process.value, &code)) return COOP_OS_INTERNAL;
  if (code == COOP_OS_WINDOW_CHANGED || code == COOP_OS_TIMEOUT)
    return static_cast<CoopOsStatus>(code);
  if (code != COOP_OS_OK || !probe.nodes || probe.nodes > COOP_UIA_MAX_NODES ||
      probe.truncated > 1 || probe.size < 2 || probe.size > sizeof(probe.json) ||
      !copy_bytes(json, {probe.json, probe.size})) return COOP_OS_INTERNAL;
  nodes = probe.nodes;
  truncated = probe.truncated;
  return COOP_OS_OK;
}
}  // namespace uia
