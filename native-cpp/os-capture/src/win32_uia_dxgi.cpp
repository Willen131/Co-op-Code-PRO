#include "capture_internal.h"
#ifdef _WIN32
#include <wincodec.h>
#include <wrl/client.h>
#include <uiautomation.h>
#include <algorithm>
#include <memory>
#include <string>
#include "uia_timeout.h"
#include <vector>

namespace {
using Microsoft::WRL::ComPtr;
struct Apartment {
  HRESULT result = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
  ~Apartment() { if (SUCCEEDED(result)) CoUninitialize(); }
};

struct DpiContext {
  DPI_AWARENESS_CONTEXT previous =
      SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
  ~DpiContext() { if (previous) SetThreadDpiAwarenessContext(previous); }
};

std::string utf8(const wchar_t* p, int len) {
  if (!p || !len) return {};
  const int n = WideCharToMultiByte(CP_UTF8, 0, p, len, nullptr, 0, nullptr, nullptr);
  std::string result(n, 0);
  if (n) WideCharToMultiByte(CP_UTF8, 0, p, len, result.data(), n, nullptr, nullptr);
  return result;
}

bool matches(HWND hwnd, DWORD pid, const CoopCaptureRect& bounds) {
  DWORD owner{};
  RECT rect{};
  return GetWindowThreadProcessId(hwnd, &owner) && pid == owner && GetWindowRect(hwnd, &rect) &&
         rect.left == bounds.x && rect.top == bounds.y &&
         int64_t(rect.right) - rect.left == bounds.width &&
         int64_t(rect.bottom) - rect.top == bounds.height;
}

struct Surface {
  HDC dc = CreateCompatibleDC(nullptr);
  HBITMAP dib{};
  HGDIOBJ previous{};
  ~Surface() {
    if (previous && previous != HGDI_ERROR) SelectObject(dc, previous);
    if (dib) DeleteObject(dib);
    if (dc) DeleteDC(dc);
  }

  BYTE* render(HWND hwnd, UINT width, UINT height) {
    if (!dc) return nullptr;
    BITMAPINFO info{};
    info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    info.bmiHeader.biWidth = static_cast<LONG>(width);
    info.bmiHeader.biHeight = -static_cast<LONG>(height);
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    void* pixels{};
    dib = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &pixels, nullptr, 0);
    if (!dib) return nullptr;
    const HGDIOBJ selected = SelectObject(dc, dib);
    if (!selected || selected == HGDI_ERROR) return nullptr;
    previous = selected;
    if (!PrintWindow(hwnd, dc, PW_RENDERFULLCONTENT)) return nullptr;
    GdiFlush();
    auto* bytes = static_cast<BYTE*>(pixels);
    for (size_t i = 3; i < size_t(width) * height * 4; i += 4) bytes[i] = 255;
    return bytes;
  }
};

bool encode(BYTE* bgra, const CoopWindowMetadata& meta, CoopCapturedBuffer& png) {
  ComPtr<IWICImagingFactory> factory;
  ComPtr<IWICBitmap> bitmap;
  ComPtr<IWICBitmapScaler> scaler;
  ComPtr<IWICBitmapEncoder> encoder;
  ComPtr<IWICBitmapFrameEncode> frame;
  ComPtr<IStream> stream;
  const auto w = meta.bounds.width, h = meta.bounds.height;
  auto format = GUID_WICPixelFormat32bppBGRA;
  if (FAILED(CoCreateInstance(CLSID_WICImagingFactory, nullptr, CLSCTX_INPROC_SERVER,
                              IID_PPV_ARGS(factory.GetAddressOf()))) ||
      FAILED(factory->CreateBitmapFromMemory(w, h, format, w * 4, w * h * 4, bgra, &bitmap)) ||
      FAILED(factory->CreateBitmapScaler(&scaler)) ||
      FAILED(scaler->Initialize(bitmap.Get(), meta.image_width, meta.image_height,
                                WICBitmapInterpolationModeFant)) ||
      FAILED(CreateStreamOnHGlobal(nullptr, TRUE, &stream)) ||
      FAILED(factory->CreateEncoder(GUID_ContainerFormatPng, nullptr, &encoder)) ||
      FAILED(encoder->Initialize(stream.Get(), WICBitmapEncoderNoCache)) ||
      FAILED(encoder->CreateNewFrame(&frame, nullptr)) || FAILED(frame->Initialize(nullptr)) ||
      FAILED(frame->SetSize(meta.image_width, meta.image_height)) ||
      FAILED(frame->SetPixelFormat(&format)) || FAILED(frame->WriteSource(scaler.Get(), nullptr)) ||
      FAILED(frame->Commit()) || FAILED(encoder->Commit())) return false;

  STATSTG stat{};
  HGLOBAL memory{};
  if (FAILED(stream->Stat(&stat, STATFLAG_NONAME)) || !stat.cbSize.QuadPart ||
      FAILED(GetHGlobalFromStream(stream.Get(), &memory))) return false;
  auto* bytes = static_cast<const char*>(GlobalLock(memory));
  if (!bytes) return false;
  const bool ok = copy_bytes(png, {bytes, static_cast<size_t>(stat.cbSize.QuadPart)});
  GlobalUnlock(memory);
  return ok;
}
}  // namespace

CoopOsStatus capture_windows(HWND hwnd, CoopWindowMetadata& window, CoopCapturedBuffer& png) {
  DpiContext dpi;
  Apartment apartment;
  if (FAILED(apartment.result) && apartment.result != RPC_E_CHANGED_MODE) return COOP_OS_INTERNAL;
  DWORD pid{};
  RECT rect{};
  if (!hwnd || !GetWindowThreadProcessId(hwnd, &pid) || !pid || IsIconic(hwnd) ||
      !GetWindowRect(hwnd, &rect)) return COOP_OS_WINDOW_CHANGED;
  const auto w = int64_t(rect.right) - rect.left, h = int64_t(rect.bottom) - rect.top;
  if (w <= 0 || h <= 0 || w > 65536 || h > 65536 || w * h > 67108864)
    return COOP_OS_INVALID_ARGUMENT;

  CoopWindowMetadata meta{};
  meta.window_id = reinterpret_cast<uintptr_t>(hwnd);
  meta.process_id = pid;
  meta.bounds = {rect.left, rect.top, static_cast<uint32_t>(w), static_cast<uint32_t>(h)};
  coop_capture_fit_size(meta.bounds.width, meta.bounds.height, &meta.image_width, &meta.image_height);
  wchar_t title[4096]{};
  auto name = utf8(title, GetWindowTextW(hwnd, title, 4096));
  Surface surface;
  auto* pixels = surface.render(hwnd, meta.bounds.width, meta.bounds.height);
  if (!pixels) return COOP_OS_INTERNAL;
  if (!matches(hwnd, pid, meta.bounds)) return COOP_OS_WINDOW_CHANGED;
  if (!encode(pixels, meta, png)) return COOP_OS_INTERNAL;
  if (!copy_bytes(meta.title_utf8, name)) {
    coop_capture_buffer_free(&png);
    return COOP_OS_INTERNAL;
  }
  window = meta;
  return COOP_OS_OK;
}

namespace {
std::string quoted_name(IUIAutomationElement& element) {
  BSTR raw{};
  element.get_CurrentName(&raw);
  std::unique_ptr<OLECHAR, decltype(&SysFreeString)> name(raw, SysFreeString);
  constexpr UINT max_name_units = 1024;
  auto length = std::min<UINT>(SysStringLen(raw), max_name_units);
  if (length && raw[length - 1] >= 0xd800 && raw[length - 1] <= 0xdbff) --length;
  const auto bytes = utf8(raw, static_cast<int>(length));
  std::string result = "\"";
  constexpr char hex[] = "0123456789abcdef";
  for (unsigned char ch : bytes) {
    if (ch < 32) {
      result += "\\u00";
      result += hex[ch >> 4];
      result += hex[ch & 15];
    } else {
      if (ch == '"' || ch == '\\') result += '\\';
      result += static_cast<char>(ch);
    }
  }
  return result + '"';
}

std::string node_json(const CoopWindowMetadata& meta, IUIAutomationElement& element, size_t depth) {
  CONTROLTYPEID type{};
  RECT r{};
  element.get_CurrentControlType(&type);
  element.get_CurrentBoundingRectangle(&r);
  const auto& b = meta.bounds;
  auto map = [](LONG point, int32_t origin, uint32_t span, uint32_t target) {
    const auto delta = std::clamp<int64_t>(int64_t(point) - origin, 0, span);
    return (delta * target + span / 2) / span;
  };
  auto x = [&](LONG p) { return map(p, b.x, b.width, meta.image_width); };
  auto y = [&](LONG p) { return map(p, b.y, b.height, meta.image_height); };
  return "{\"depth\":" + std::to_string(depth) + ",\"type\":" + std::to_string(type) +
         ",\"name\":" + quoted_name(element) + ",\"bounds\":[" + std::to_string(x(r.left)) +
         "," + std::to_string(y(r.top)) + "," + std::to_string(x(r.right)) + "," +
         std::to_string(y(r.bottom)) + "]}";
}

CoopOsStatus walk(const CoopWindowMetadata& meta, uia::Probe& probe) {
  const auto deadline = uia::Clock::now() + std::chrono::seconds(2);
  Apartment apartment;
  DpiContext dpi;
  const auto hwnd = reinterpret_cast<HWND>(meta.window_id);
  if (FAILED(apartment.result)) return COOP_OS_INTERNAL;
  if (!matches(hwnd, meta.process_id, meta.bounds)) return COOP_OS_WINDOW_CHANGED;
  ComPtr<IUIAutomation> automation;
  ComPtr<IUIAutomationTreeWalker> walker;
  ComPtr<IUIAutomationElement> current;
  if (FAILED(CoCreateInstance(__uuidof(CUIAutomation), nullptr, CLSCTX_INPROC_SERVER,
                              IID_PPV_ARGS(automation.GetAddressOf()))) ||
      FAILED(automation->get_ControlViewWalker(&walker)) || !walker ||
      FAILED(automation->ElementFromHandle(hwnd, &current)) || !current) return COOP_OS_INTERNAL;

  std::vector<ComPtr<IUIAutomationElement>> parents;
  std::string output = "[";
  uint32_t visited{};
  while (current && visited < COOP_UIA_MAX_NODES) {
    if (uia::Clock::now() >= deadline) return COOP_OS_TIMEOUT;
    ++visited;
    int pid{};
    BOOL password = TRUE;
    const bool owned = SUCCEEDED(current->get_CurrentProcessId(&pid)) &&
                       static_cast<DWORD>(pid) == meta.process_id;
    if (!owned && parents.empty()) return COOP_OS_WINDOW_CHANGED;
    ComPtr<IUIAutomationElement> next;
    if (owned && SUCCEEDED(current->get_CurrentIsPassword(&password)) && !password) {
      const auto node = node_json(meta, *current.Get(), parents.size());
      if (output.size() + node.size() + (output.size() > 1 ? 2 : 1) > COOP_UIA_MAX_UTF8_BYTES)
        break;
      if (output.size() > 1) output += ',';
      output += node;
      if (FAILED(walker->GetFirstChildElement(current.Get(), &next))) return COOP_OS_INTERNAL;
    }
    if (next) {
      parents.push_back(std::move(current));
    } else {
      while (!parents.empty()) {
        if (uia::Clock::now() >= deadline) return COOP_OS_TIMEOUT;
        if (FAILED(walker->GetNextSiblingElement(current.Get(), &next))) return COOP_OS_INTERNAL;
        if (next) break;
        current = std::move(parents.back());
        parents.pop_back();
      }
    }
    current = std::move(next);
  }
  if (!matches(hwnd, meta.process_id, meta.bounds)) return COOP_OS_WINDOW_CHANGED;
  output += ']';
  std::memcpy(probe.json, output.data(), output.size());
  probe.size = static_cast<uint32_t>(output.size());
  probe.nodes = visited;
  probe.truncated = current ? 1 : 0;
  return COOP_OS_OK;
}

struct ProbeEntry {
  ProbeEntry() noexcept {
    const std::wstring_view command(GetCommandLineW());
    if (!command.starts_with(uia::marker)) return;
    try {
      wchar_t* end{};
      const auto start = command.data() + std::size(uia::marker) - 1;
      const auto id = std::wcstoull(start, &end, 10);
      if (!id || *end || id > UINTPTR_MAX) ExitProcess(COOP_OS_INVALID_ARGUMENT);
      uia::View view(reinterpret_cast<HANDLE>(static_cast<uintptr_t>(id)));
      if (!view.data) ExitProcess(COOP_OS_INTERNAL);
      const auto& p = *view.data;
      const CoopWindowMetadata meta{p.window, p.pid, p.bounds, p.width, p.height, {}};
      if (!meta.bounds.width || !meta.bounds.height) ExitProcess(COOP_OS_INVALID_ARGUMENT);
      ExitProcess(walk(meta, *view.data));
    } catch (...) {
      ExitProcess(COOP_OS_INTERNAL);
    }
  }
} probe_entry;
}  // namespace

CoopOsStatus inspect_windows(const CoopWindowMetadata& window, CoopCapturedBuffer& json,
                             uint32_t& nodes, uint8_t& truncated) {
  return uia::run(window, json, nodes, truncated, std::chrono::seconds(2));
}
#endif
