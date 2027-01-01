#include "recorder.hpp"

#include <algorithm>
#include <bit>
#include <cstdio>
#include <cstring>
#include <fstream>
#include <limits>
#include <random>
#include <stdexcept>

#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#include <d3d11.h>
#include <wrl/client.h>
#include <initguid.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mfreadwrite.h>
#elif defined(__linux__)
#include <dlfcn.h>
#include <fcntl.h>
#include <linux/videodev2.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>
#endif

namespace recorder {
Output::Output() {
  auto root = std::filesystem::temp_directory_path();
  std::random_device random;
  for (int i = 0; i < 16; ++i) {
    directory = root / ("coop-recorder-" + std::to_string(random()) + "-" + std::to_string(random()));
#ifdef _WIN32
    std::error_code ec;
    if (std::filesystem::create_directory(directory, ec) && !ec) return;
#elif defined(__linux__)
    if (::mkdir(directory.c_str(), 0700) == 0) return;
#else
    std::error_code ec;
    if (std::filesystem::create_directory(directory, ec) && !ec) return;
#endif
  }
  throw std::runtime_error("Cannot reserve recording file");
}

Output::~Output() noexcept {
  try {
    std::error_code ec;
    std::filesystem::remove_all(directory, ec);
  } catch (...) {
  }
}

Bytes Output::publish() {
  auto done = directory / "final";
  std::filesystem::rename(pending(), done);
  auto size = std::filesystem::file_size(done);
  if (!size || size > kMaxOutputBytes || size > Bytes{}.max_size() ||
      size > static_cast<uint64_t>(std::numeric_limits<std::streamsize>::max()))
    throw std::runtime_error("Invalid recording size");
  Bytes bytes(static_cast<size_t>(size));
  std::ifstream file(done, std::ios::binary);
  if (!file.read(reinterpret_cast<char*>(bytes.data()), static_cast<std::streamsize>(size)))
    throw std::runtime_error("Recording read failed");
  return bytes;
}

#ifdef _WIN32
using Microsoft::WRL::ComPtr;
struct TextureReader::Cache {
  ComPtr<ID3D11Device> device;
  ComPtr<ID3D11Texture2D> staging;
  DXGI_FORMAT format{};
  uint32_t width = 0, height = 0;
};
CoopRecorderStatus TextureReader::read(
    const CoopRecorderConfig& c, void* texture, Bytes& out) noexcept try {
  if (!texture) return COOP_RECORDER_INVALID_ARGUMENT;
  size_t frame_bytes = 0, nv12_bytes = 0;
  if (!checked_rgba_bytes(c.width, c.height, frame_bytes) ||
      !checked_nv12_bytes(c.width, c.height, nv12_bytes))
    return COOP_RECORDER_INVALID_ARGUMENT;
  auto* source = static_cast<ID3D11Texture2D*>(texture);
  D3D11_TEXTURE2D_DESC desc{};
  source->GetDesc(&desc);
  if (desc.Width != c.width || desc.Height != c.height || desc.SampleDesc.Count != 1)
    return COOP_RECORDER_INVALID_ARGUMENT;
  const bool bgra = desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM ||
                    desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM_SRGB;
  const bool is_nv12 = desc.Format == DXGI_FORMAT_NV12;
  if (!bgra && !is_nv12 && desc.Format != DXGI_FORMAT_R8G8B8A8_UNORM &&
      desc.Format != DXGI_FORMAT_R8G8B8A8_UNORM_SRGB)
    return COOP_RECORDER_UNSUPPORTED;

  ComPtr<ID3D11Device> device;
  source->GetDevice(&device);
  if (!device) return COOP_RECORDER_INVALID_ARGUMENT;
  ComPtr<ID3D11DeviceContext> context;
  device->GetImmediateContext(&context);
  if (!context) return COOP_RECORDER_ENCODE_FAILED;
  desc.MipLevels = desc.ArraySize = 1;
  desc.BindFlags = desc.MiscFlags = 0;
  desc.Usage = D3D11_USAGE_STAGING;
  desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
  // Different recorders can share the same immediate context.
  static std::mutex context_mutex;
  std::lock_guard lock(context_mutex);
  if (!cache || cache->device.Get() != device.Get() || cache->format != desc.Format ||
      cache->width != c.width || cache->height != c.height) {
    auto next = std::make_shared<Cache>();
    next->device = device;
    next->format = desc.Format;
    next->width = c.width;
    next->height = c.height;
    if (FAILED(device->CreateTexture2D(&desc, nullptr, &next->staging))) return COOP_RECORDER_ENCODE_FAILED;
    cache = std::move(next);
  }
  auto& staging = cache->staging;
  const size_t row_bytes = size_t(c.width) * 4u;
  out.resize(frame_bytes);
  context->CopySubresourceRegion(staging.Get(), 0, 0, 0, 0, source, 0, nullptr);
  D3D11_MAPPED_SUBRESOURCE mapped{};
  if (FAILED(context->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &mapped)))
    return COOP_RECORDER_ENCODE_FAILED;
  struct UnmapGuard {
    ID3D11DeviceContext* ctx;
    ID3D11Texture2D* tex;
    ~UnmapGuard() noexcept { ctx->Unmap(tex, 0); }
  } unmap{context.Get(), staging.Get()};
  const size_t min_pitch = is_nv12 ? size_t(c.width) : row_bytes;
  const size_t mapped_rows = is_nv12 ? size_t(c.height) + size_t(c.height) / 2u : size_t(c.height);
  if (!mapped.pData || mapped.RowPitch < min_pitch ||
      size_t(mapped.RowPitch) > std::numeric_limits<size_t>::max() / mapped_rows)
    return COOP_RECORDER_ENCODE_FAILED;
  auto* src = static_cast<const uint8_t*>(mapped.pData);
  if (is_nv12) {
    from_nv12(c, src, mapped.RowPitch, out);
  } else {
    for (size_t y = 0; y < c.height; ++y)
      std::memcpy(&out[y * row_bytes], src + y * size_t(mapped.RowPitch), row_bytes);
    if (bgra)
      for (size_t i = 0; i < out.size(); i += 4) std::swap(out[i], out[i + 2]);
  }
  return COOP_RECORDER_OK;
} catch (...) {
  out.clear();
  return COOP_RECORDER_INTERNAL;
}

namespace {
void check(HRESULT status) {
  if (FAILED(status)) throw std::runtime_error("Media Foundation HRESULT " + std::to_string(status));
}

class Module {
  HMODULE handle;
 public:
  explicit Module(const wchar_t* name) : handle(LoadLibraryExW(name, nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32)) {
    if (!handle) throw std::runtime_error("Media Foundation unavailable");
  }
  Module(const Module&) = delete;
  Module& operator=(const Module&) = delete;
  ~Module() noexcept { if (handle) FreeLibrary(handle); }
  template<class Fn> Fn load(const char* name) const {
    auto fn = GetProcAddress(handle, name);
    if (!fn) throw std::runtime_error(name);
    return std::bit_cast<Fn>(fn);
  }
};

struct MediaRuntime {
  Module platform{L"mfplat.dll"}, readwrite{L"mfreadwrite.dll"};
  decltype(&MFShutdown) shutdown = platform.load<decltype(&MFShutdown)>("MFShutdown");
  bool com_initialized = false;
  bool mf_started = false;
  MediaRuntime() {
    auto startup = platform.load<decltype(&MFStartup)>("MFStartup");
    const HRESULT com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    if (com == S_OK || com == S_FALSE) com_initialized = true;
    else check(com);
    auto status = startup(MF_VERSION, MFSTARTUP_FULL);
    if (FAILED(status)) {
      if (com_initialized) CoUninitialize();
      com_initialized = false;
      check(status);
    }
    mf_started = true;
  }
  MediaRuntime(const MediaRuntime&) = delete;
  MediaRuntime& operator=(const MediaRuntime&) = delete;
  ~MediaRuntime() noexcept {
    try {
      if (mf_started) shutdown();
    } catch (...) {
    }
    if (com_initialized) CoUninitialize();
  }
};

class MediaFoundation final : public Encoder {
  // Member order guarantees writer releases COM before mf calls MFShutdown/CoUninitialize.
  MediaRuntime mf;
  decltype(&MFCreateMemoryBuffer) buffer =
      mf.platform.load<decltype(&MFCreateMemoryBuffer)>("MFCreateMemoryBuffer");
  decltype(&MFCreateSample) sample =
      mf.platform.load<decltype(&MFCreateSample)>("MFCreateSample");
  ComPtr<IMFSinkWriter> writer;
  DWORD stream = 0;
  size_t expected_nv12_bytes = 0;
 public:
  MediaFoundation(const CoopRecorderConfig& c, const Path& path) {
    if (!checked_nv12_bytes(c.width, c.height, expected_nv12_bytes) || !c.fps)
      throw std::invalid_argument("Invalid Media Foundation encoder config");
    auto attributes = mf.platform.load<decltype(&MFCreateAttributes)>("MFCreateAttributes");
    auto media = mf.platform.load<decltype(&MFCreateMediaType)>("MFCreateMediaType");
    auto sink = mf.readwrite.load<decltype(&MFCreateSinkWriterFromURL)>("MFCreateSinkWriterFromURL");
    ComPtr<IMFAttributes> options;
    check(attributes(&options, 2));
    check(options->SetUINT32(MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, c.hw_accel));
    check(options->SetUINT32(MF_SINK_WRITER_DISABLE_THROTTLING, TRUE));
    check(sink(path.c_str(), nullptr, options.Get(), &writer));
    auto video = [&](const GUID& format) {
      ComPtr<IMFMediaType> type;
      check(media(&type));
      check(type->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video));
      check(type->SetGUID(MF_MT_SUBTYPE, format));
      check(type->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive));
      check(type->SetUINT64(MF_MT_FRAME_SIZE, (uint64_t(c.width) << 32) | c.height));
      check(type->SetUINT64(MF_MT_FRAME_RATE, (uint64_t(c.fps) << 32) | 1));
      check(type->SetUINT64(MF_MT_PIXEL_ASPECT_RATIO, (uint64_t(1) << 32) | 1));
      return type;
    };
    auto output = video(MFVideoFormat_H264);
    check(output->SetUINT32(MF_MT_AVG_BITRATE, c.bitrate_bps));
    check(writer->AddStream(output.Get(), &stream));
    auto input = video(MFVideoFormat_NV12);
    check(input->SetUINT32(MF_MT_DEFAULT_STRIDE, c.width));
    check(writer->SetInputMediaType(stream, input.Get(), nullptr));
    check(writer->BeginWriting());
  }

  MediaFoundation(const MediaFoundation&) = delete;
  MediaFoundation& operator=(const MediaFoundation&) = delete;

  void write(const Frame& frame, const Bytes& nv12) override {
    if (!writer) throw std::runtime_error("Media Foundation sink writer unavailable");
    if (nv12.size() != expected_nv12_bytes)
      throw std::invalid_argument("NV12 frame size mismatch");
    if (nv12.size() > std::numeric_limits<DWORD>::max())
      throw std::length_error("NV12 frame too large");
    constexpr uint64_t kMaxPtsUs = uint64_t(std::numeric_limits<LONGLONG>::max()) / 10u;
    if (frame.pts > kMaxPtsUs || frame.duration > kMaxPtsUs)
      throw std::overflow_error("Media Foundation timestamp overflow");
    ComPtr<IMFMediaBuffer> pixels;
    ComPtr<IMFSample> item;
    check(buffer(DWORD(nv12.size()), &pixels));
    BYTE* destination = nullptr;
    DWORD max_length = 0;
    check(pixels->Lock(&destination, &max_length, nullptr));
    struct UnlockGuard {
      IMFMediaBuffer* buf;
      bool active = true;
      ~UnlockGuard() noexcept {
        if (active && buf) (void)buf->Unlock();
      }
    } unlock{pixels.Get()};
    if (!destination || max_length < nv12.size())
      throw std::runtime_error("Media Foundation buffer too small");
    std::memcpy(destination, nv12.data(), nv12.size());
    unlock.active = false;
    check(pixels->Unlock());
    check(pixels->SetCurrentLength(DWORD(nv12.size())));
    check(sample(&item));
    check(item->AddBuffer(pixels.Get()));
    check(item->SetSampleTime(LONGLONG(frame.pts * 10u)));
    check(item->SetSampleDuration(LONGLONG(frame.duration * 10u)));
    check(writer->WriteSample(stream, item.Get()));
  }
  void finish() override {
    if (!writer) throw std::runtime_error("Media Foundation sink writer unavailable");
    check(writer->Finalize());
    writer.Reset();
  }
};
}  // namespace

std::unique_ptr<Encoder> make_platform_encoder(const CoopRecorderConfig& c, const Path& path) {
  if (c.codec == COOP_RECORDER_H264_MP4) return std::make_unique<MediaFoundation>(c, path);
  return {};
}
#else
CoopRecorderStatus TextureReader::read(
    const CoopRecorderConfig& c, void* texture, Bytes& out) noexcept try {
  if (!texture) return COOP_RECORDER_INVALID_ARGUMENT;
  size_t frame_bytes = 0;
  if (!checked_rgba_bytes(c.width, c.height, frame_bytes))
    return COOP_RECORDER_INVALID_ARGUMENT;
  auto* src = static_cast<const uint8_t*>(texture);
  out.assign(src, src + frame_bytes);
  return COOP_RECORDER_OK;
} catch (...) {
  out.clear();
  return COOP_RECORDER_INTERNAL;
}

#ifdef __linux__
namespace {
struct FdGuard {
  int fd = -1;
  ~FdGuard() noexcept { if (fd >= 0) ::close(fd); }
};
struct DlGuard {
  void* handle = nullptr;
  ~DlGuard() noexcept { if (handle) ::dlclose(handle); }
};

bool va_available() noexcept {
  FdGuard fd{open("/dev/dri/renderD128", O_RDWR | O_CLOEXEC)};
  if (fd.fd < 0) return false;
  DlGuard va{dlopen("libva.so.2", RTLD_NOW | RTLD_LOCAL)};
  DlGuard drm{dlopen("libva-drm.so.2", RTLD_NOW | RTLD_LOCAL)};
  if (!va.handle || !drm.handle) return false;
  auto display = reinterpret_cast<void* (*)(int)>(dlsym(drm.handle, "vaGetDisplayDRM"));
  auto init = reinterpret_cast<int (*)(void*, int*, int*)>(dlsym(va.handle, "vaInitialize"));
  auto terminate = reinterpret_cast<int (*)(void*)>(dlsym(va.handle, "vaTerminate"));
  if (!display || !init || !terminate) return false;
  auto* device = display(fd.fd);
  int major = 0, minor = 0;
  if (device && init(device, &major, &minor) == 0) {
    terminate(device);
    return true;
  }
  return false;
}

bool v4l2_available() noexcept {
  for (int i = 0; i < 32; ++i) {
    char path[32]{};
    std::snprintf(path, sizeof path, "/dev/video%d", i);
    FdGuard fd{open(path, O_RDWR | O_CLOEXEC | O_NONBLOCK)};
    if (fd.fd < 0) continue;
    v4l2_capability caps{};
    bool ok = ioctl(fd.fd, VIDIOC_QUERYCAP, &caps) == 0;
    auto flags = (caps.capabilities & V4L2_CAP_DEVICE_CAPS) ? caps.device_caps : caps.capabilities;
    if (ok && (flags & (V4L2_CAP_VIDEO_M2M | V4L2_CAP_VIDEO_M2M_MPLANE))) return true;
  }
  return false;
}
}  // namespace
#endif

std::unique_ptr<Encoder> make_platform_encoder(const CoopRecorderConfig& c, const Path& path) {
#ifdef __linux__
  const bool vaapi = c.hw_accel && va_available();
  const bool v4l2 = c.hw_accel && !vaapi && v4l2_available();
#ifdef COOP_HAS_LIBAV
  if (vaapi || v4l2 || c.codec == COOP_RECORDER_VP9_WEBM)
    return make_av_encoder(c, path, vaapi, v4l2);
#else
  (void)vaapi;
  (void)v4l2;
#endif
#endif
  (void)c;
  (void)path;
  return {};
}
#endif
}  // namespace recorder
