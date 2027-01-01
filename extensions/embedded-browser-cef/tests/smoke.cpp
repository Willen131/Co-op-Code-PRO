#include "cef_sidecar_protocol.h"
#include "json.h"
#include "paint_size.h"
#include "pipe_io.h"
#include "frame_export.h"

#include <array>
#include <climits>
#include <cstdio>
#include <mutex>
#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#else
#include <unistd.h>
#endif

namespace {

using namespace coop::cef;
using namespace std::string_view_literals;

#define CHECK(...) do { if (!(__VA_ARGS__)) { \
  std::fprintf(stderr, "check failed at line %d: %s\n", __LINE__, #__VA_ARGS__); \
  return 1; \
} } while (false)

bool collect(void* context, std::string_view data) {
  if (!Json::parse(data)) return false;
  static_cast<std::vector<std::string>*>(context)->emplace_back(data);
  return true;
}

class Pipe {
 public:
  int read_fd = -1, write_fd = -1;

  Pipe() {
    int fds[2];
#ifdef _WIN32
    if (_pipe(fds, 4096, _O_BINARY) != 0) return;
#else
    if (pipe(fds) != 0) return;
#endif
    read_fd = fds[0];
    write_fd = fds[1];
  }
  ~Pipe() {
    close_write();
    if (read_fd >= 0) close_fd(read_fd);
  }
  void close_write() {
    if (write_fd >= 0) close_fd(write_fd);
    write_fd = -1;
  }

  bool read_exact(std::span<char> bytes) {
    while (!bytes.empty()) {
#ifdef _WIN32
      const auto n = _read(read_fd, bytes.data(), static_cast<unsigned>(bytes.size()));
#else
      const auto n = read(read_fd, bytes.data(), bytes.size());
#endif
      if (n <= 0) return false;
      bytes = bytes.subspan(static_cast<std::size_t>(n));
    }
    return true;
  }

 private:
  static void close_fd(int fd) {
#ifdef _WIN32
    _close(fd);
#else
    close(fd);
#endif
  }
};

std::uintptr_t file_handle(int fd) {
#ifdef _WIN32
  return static_cast<std::uintptr_t>(_get_osfhandle(fd));
#else
  return static_cast<std::uintptr_t>(fd);
#endif
}

// Stop the writer at commit, outside the queue lock. Reading the first record
// confirms it has been dequeued before we fill every slot.
struct CongestedPipe {
  struct Barrier final : FrameTransfer {
    explicit Barrier(std::mutex& gate) : gate_(gate) {}
    void commit() noexcept override { std::lock_guard lock(gate_); }
    std::mutex& gate_;
  };
  Pipe pipe;
  std::mutex gate;
  PipeOutput output{pipe.write_fd < 0 ? UINTPTR_MAX : file_handle(pipe.write_fd)};
  std::unique_lock<std::mutex> pause{gate};

  bool fill() {
    std::array<char, 2> first{};
    if (!output.send(0, std::make_unique<Barrier>(gate)) || !pipe.read_exact(first)) return false;
    for (std::size_t i = 0; i < PipeOutput::kMaxQueuedMessages; ++i)
      if (!output.send(0)) return false;
    return true;
  }

  bool drain() {
    pause.unlock();
    std::array<char, 2 * PipeOutput::kMaxQueuedMessages> bytes{};
    return pipe.read_exact(bytes) && !output.failed();
  }
};

int frame_backpressure() {
  struct Transfer final : FrameTransfer {
    explicit Transfer(int& count) : count_(count) {}
    ~Transfer() override { if (!committed) ++count_; }
    void commit() noexcept override { committed = true; }
    int& count_;
    bool committed = false;
  };
  int rollbacks = 0;
  CongestedPipe sink;
  CHECK(sink.fill());
  const Json event = Json::Object{{"method", kSurfaceFrameEvent}};
  const auto send_frame = [&] {
    return frame_delivery(sink.output.send(event, std::make_unique<Transfer>(rollbacks)));
  };
  const auto dropped = send_frame();
  CHECK(dropped == AcceleratedResult::DeliveryRejected && !sink.output.failed());
  CHECK(!requires_software_fallback(dropped) && rollbacks == 1);
  CHECK(sink.drain());
  const auto resumed = send_frame();
  CHECK(resumed == AcceleratedResult::Queued && !requires_software_fallback(resumed));
  sink.output.finish();
  CHECK(!sink.output.failed() && rollbacks == 1);
  sink.pipe.close_write();
  std::string bytes(event.dump().size() + 1, '\0');
  CHECK(sink.pipe.read_exact(bytes) && bytes == event.dump() + '\0');
  CHECK(requires_software_fallback(AcceleratedResult::ExportFailed));
  return 0;
}

#ifndef COOP_WITH_CEF
int surface_pipe() {
  Pipe input, output;
  CHECK(input.read_fd >= 0 && output.read_fd >= 0);
  constexpr auto requests =
      "{\"id\":1,\"method\":\"Coop.resize\",\"params\":{"
      "\"pixelWidth\":321,\"pixelHeight\":240,\"scaleFactor\":1.25,\"frameGeneration\":51}}\0"
      "{\"id\":2,\"method\":\"Coop.requestFrame\"}\0"
      "{\"id\":3,\"method\":\"Coop.setVisibility\",\"params\":{\"visible\":false,\"frameRate\":30}}\0"
      "{\"id\":4,\"method\":\"Coop.setVisibility\",\"params\":{\"visible\":true}}\0"
      "{\"id\":5,\"method\":\"Coop.setVisibility\",\"params\":{\"visible\":\"bad\"}}\0"
      "{\"id\":6,\"method\":\"Coop.setAudioMuted\",\"params\":{\"muted\":true}}\0"
      "{\"id\":7,\"method\":\"Coop.setAudioMuted\",\"params\":{\"muted\":false}}\0"
      "{\"id\":8,\"method\":\"Coop.setAudioMuted\",\"params\":{\"muted\":0}}\0"sv;
#ifdef _WIN32
  CHECK(_write(input.write_fd, requests.data(), static_cast<unsigned>(requests.size())) ==
        int(requests.size()));
#else
  CHECK(write(input.write_fd, requests.data(), requests.size()) == int(requests.size()));
#endif
  input.close_write();
  CHECK(run_pipe(file_handle(input.read_fd), file_handle(output.write_fd)) == 0);
  output.close_write();
  std::array<char, 4096> bytes;
  CdpPipeFramer framer;
  std::vector<std::string> frames;
  for (;;) {
#ifdef _WIN32
    const auto count = _read(output.read_fd, bytes.data(), unsigned(bytes.size()));
#else
    const auto count = read(output.read_fd, bytes.data(), bytes.size());
#endif
    CHECK(count >= 0);
    if (!count) break;
    CHECK(framer.push({bytes.data(), std::size_t(count)}, &frames, collect));
  }
  CHECK(framer.finish());
  CHECK(frames.size() == 10);
  CHECK(Json::parse(frames[7])->find("result"));
  CHECK(Json::parse(frames[8])->find("result"));
  CHECK(Json::parse(frames[9])->find("error"));
  CHECK(Json::parse(frames[4])->find("result"));
  CHECK(Json::parse(frames[5])->find("result"));
  CHECK(Json::parse(frames[6])->find("error"));
  for (int i : {0, 2}) {
    CHECK(Json::parse(frames[i])->find("result"));
    const auto event = Json::parse(frames[i + 1]);
    CHECK(event && event->text("method") == "Coop.osrSurfaceFrame");
    const auto* params = event->find("params");
    CHECK(params && params->number("width") == 321 && params->number("height") == 240);
    CHECK(params->number("scaleFactorMilli") == 1250 && params->number("layoutRevision") == 51);
    CHECK(params->number("pixelWidth") == 321 && params->number("pixelHeight") == 240);
    CHECK(params->number("scaleFactor") == 1.25 && params->number("frameGeneration") == 51);
    CHECK(params->number("frameId") == i / 2 + 1);
#ifdef _WIN32
    CHECK(params->text("kind") == "dxgi" && params->number("byteCount") == 64);
#elif defined(__linux__)
    CHECK(params->text("kind") == "dma-buf" && params->number("byteCount") == 80);
    const auto* planes = params->find("planes")->as<Json::Array>();
    CHECK(planes && planes->size() == 1 && planes->front().number("stride") == 1284);
    CHECK(planes->front().number("fd") == -1);
#endif
  }
  return 0;
}
#endif

#if defined(_WIN32) && defined(COOP_WITH_CEF)
int software_rollback() {
  OsrHandler osr;
  Rect slot{0, 0, 2, 2};
  CHECK(osr.resize(slot, slot, 1500));
  configure_gpu_channel({GetCurrentProcessId()});
  FrameExport exporter;
  constexpr std::array<unsigned, 6> source{1, 2, 0, 3, 4, 0};
  HANDLE duplicate = nullptr;
  bool cropped = false;
  auto reject = [&](Json::Object data, PendingFrame) {
    duplicate = reinterpret_cast<HANDLE>(std::stoull(Json(std::move(data)).text("shmHandle"), nullptr, 0));
    auto pixels = static_cast<const unsigned*>(MapViewOfFile(duplicate, FILE_MAP_READ, 0, 0, 16));
    if (pixels) {
      cropped = pixels[0] == 1 && pixels[1] == 2 && pixels[2] == 3 && pixels[3] == 4;
      UnmapViewOfFile(pixels);
    }
    return false;
  };
  CHECK(!exporter.software(osr, {}, source.data(), 1, 2, reject));
  CHECK(!duplicate);
  CHECK(!exporter.software(osr, {}, source.data(), 3, 2, reject));
  CHECK(cropped);
  DWORD flags;
  CHECK(!GetHandleInformation(duplicate, &flags) && GetLastError() == ERROR_INVALID_HANDLE);
  // Block the writer on a real pipe, then disconnect with both in-flight
  // and queued descriptors. The exporter can die before the writer drains.
  HANDLE reader{}, writer{};
  CHECK(CreatePipe(&reader, &writer, nullptr, 4096));
  PipeOutput output(reinterpret_cast<std::uintptr_t>(writer));
  std::array<HANDLE, 2> pending{};
  {
    FrameExport transient;
    for (auto& handle : pending) {
      CHECK(transient.software(osr, {}, source.data(), 3, 2,
          [&](Json::Object data, PendingFrame frame) {
            handle = reinterpret_cast<HANDLE>(std::stoull(Json(data).text("shmHandle"), nullptr, 0));
            data["padding"] = std::string(131072, 'x');
            return output.send(data, std::move(frame));
          }));
      CHECK(GetHandleInformation(handle, &flags));
    }
  }
  CHECK(CloseHandle(reader));
  output.finish();
  CHECK(output.failed());
  for (auto handle : pending)
    CHECK(!GetHandleInformation(handle, &flags) && GetLastError() == ERROR_INVALID_HANDLE);
  CHECK(CloseHandle(writer));
  configure_gpu_channel({});
  return 0;
}

int accelerated_guards() {
  OsrHandler osr;
  Rect slot{0, 0, 16, 16};
  CHECK(osr.resize(slot, slot, 1000));
  Microsoft::WRL::ComPtr<ID3D11Device> dev;
  Microsoft::WRL::ComPtr<ID3D11DeviceContext> ctx;
  if (FAILED(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
                               D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0, D3D11_SDK_VERSION,
                               &dev, nullptr, &ctx))) {
    return 0;  // Skip GPU-only check on headless runners without D3D11 hardware.
  }
  D3D11_TEXTURE2D_DESC desc{};
  desc.Width = 32;
  desc.Height = 32;
  desc.MipLevels = 1;
  desc.ArraySize = 1;
  desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
  desc.SampleDesc.Count = 1;
  desc.Usage = D3D11_USAGE_DEFAULT;
  desc.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
  desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX;
  Microsoft::WRL::ComPtr<ID3D11Texture2D> src;
  Microsoft::WRL::ComPtr<IDXGIResource1> res;
  HANDLE shared = nullptr;
  if (FAILED(dev->CreateTexture2D(&desc, nullptr, &src)) || FAILED(src.As(&res)) ||
      FAILED(res->CreateSharedHandle(nullptr, DXGI_SHARED_RESOURCE_READ, nullptr, &shared))) {
    return 0;
  }
  configure_gpu_channel({GetCurrentProcessId()});
  FrameExport exporter;
  HANDLE rejected = nullptr;
  // 32-bit wraparound attack: UINT(INT_MAX) + UINT(16) must not bypass bounds check.
  const auto invalid = exporter.accelerated(osr, {}, shared, INT_MAX, 0,
      [](Json::Object, PendingFrame) { return true; });
  CHECK(invalid == AcceleratedResult::ExportFailed && requires_software_fallback(invalid));
  // Failed delivery must close duplicated remote NT handle in host process.
  CHECK(exporter.accelerated(osr, {}, shared, 0, 0, [&](Json::Object data, PendingFrame) {
    rejected = reinterpret_cast<HANDLE>(
        std::stoull(Json(std::move(data)).text("sharedHandle"), nullptr, 0));
    return false;
  }) == AcceleratedResult::DeliveryRejected);
  CHECK(rejected != nullptr);
  DWORD flags = 0;
  CHECK(!GetHandleInformation(rejected, &flags) && GetLastError() == ERROR_INVALID_HANDLE);

  CongestedPipe sink;
  CHECK(sink.fill());
  Microsoft::WRL::ComPtr<ID3D11Device1> host;
  CHECK(SUCCEEDED(dev.As(&host)));
  for (int i = 0; i < 6; ++i) {
    Microsoft::WRL::ComPtr<ID3D11Texture2D> texture;
    const auto dropped = exporter.accelerated(osr, {}, shared, 0, 0,
        [&](Json::Object data, PendingFrame frame) {
          rejected = reinterpret_cast<HANDLE>(std::stoull(Json(data).text("sharedHandle")));
          host->OpenSharedResource1(rejected, IID_PPV_ARGS(&texture));
          return sink.output.send(data, std::move(frame));
        });
    CHECK(dropped == AcceleratedResult::DeliveryRejected && !requires_software_fallback(dropped));
    CHECK(!sink.output.failed() && exporter.has_gpu_resources());
    CHECK(!GetHandleInformation(rejected, &flags) && GetLastError() == ERROR_INVALID_HANDLE);
    Microsoft::WRL::ComPtr<IDXGIKeyedMutex> mutex;
    CHECK(texture && SUCCEEDED(texture.As(&mutex)));
    CHECK(mutex->AcquireSync(0, 100) == S_OK);
    CHECK(SUCCEEDED(mutex->ReleaseSync(0)));
  }
  CHECK(sink.drain());
  std::string expected;
  const auto resumed = exporter.accelerated(osr, {}, shared, 0, 0,
      [&](Json::Object data, PendingFrame frame) {
        expected = Json(data).dump() + '\0';
        return sink.output.send(data, std::move(frame));
      });
  CHECK(resumed == AcceleratedResult::Queued && !requires_software_fallback(resumed));
  sink.output.finish();
  CHECK(!sink.output.failed());
  sink.pipe.close_write();
  std::string bytes(expected.size(), '\0');
  CHECK(sink.pipe.read_exact(bytes) && bytes == expected);
  bytes.pop_back();
  const auto metadata = Json::parse(bytes);
  CHECK(metadata && metadata->text("kind") == "dxgi");
  HANDLE next = reinterpret_cast<HANDLE>(std::stoull(metadata->text("sharedHandle")));
  Microsoft::WRL::ComPtr<ID3D11Texture2D> texture;
  Microsoft::WRL::ComPtr<IDXGIKeyedMutex> mutex;
  CHECK(SUCCEEDED(host->OpenSharedResource1(next, IID_PPV_ARGS(&texture))));
  CHECK(SUCCEEDED(texture.As(&mutex)) && mutex->AcquireSync(1, 100) == S_OK);
  CHECK(SUCCEEDED(mutex->ReleaseSync(0)));
  CHECK(CloseHandle(next));

  // Successful delivery + texture pool reuse when host releases keyed mutex back to 0.
  for (int i = 0; i < 6; ++i) {
    HANDLE delivered = nullptr;
    CHECK(exporter.accelerated(osr, {}, shared, 0, 0, [&](Json::Object data, PendingFrame frame) {
      frame->commit();
      delivered = reinterpret_cast<HANDLE>(
          std::stoull(Json(std::move(data)).text("sharedHandle"), nullptr, 0));
      return true;
    }) == AcceleratedResult::Queued);
    CHECK(delivered != nullptr);
    CHECK(exporter.has_gpu_resources());
    if (i == 3) {
      // Hide before the host opens its last frame. Repeated hides are harmless.
      exporter.release_gpu_resources();
      exporter.release_gpu_resources();
      CHECK(!exporter.has_gpu_resources());
    } else if (i == 4) {
      // A software paint can also arrive after accelerated rendering resumes.
      constexpr std::array<unsigned, 16 * 16> pixels{};
      HANDLE section = nullptr;
      CHECK(exporter.software(osr, {}, pixels.data(), 16, 16, [&](Json::Object data, PendingFrame frame) {
        frame->commit();
        section = reinterpret_cast<HANDLE>(
            std::stoull(Json(std::move(data)).text("shmHandle"), nullptr, 0));
        return true;
      }));
      CHECK(CloseHandle(section));
      CHECK(!exporter.has_gpu_resources());
    }
    CHECK(GetHandleInformation(delivered, &flags));
    Microsoft::WRL::ComPtr<ID3D11Device1> dev1;
    Microsoft::WRL::ComPtr<ID3D11Texture2D> opened;
    Microsoft::WRL::ComPtr<IDXGIKeyedMutex> km;
    if (SUCCEEDED(dev.As(&dev1)) &&
        SUCCEEDED(dev1->OpenSharedResource1(delivered, IID_PPV_ARGS(&opened))) &&
        SUCCEEDED(opened.As(&km)) && km->AcquireSync(1, 100) == S_OK) {
      CHECK(SUCCEEDED(km->ReleaseSync(0)));
    }
    CHECK(CloseHandle(delivered));
  }
  CloseHandle(shared);
  configure_gpu_channel({});
  return 0;
}
#endif

int smoke() {
  CHECK(frame_backpressure() == 0);
#if defined(_WIN32) && defined(COOP_WITH_CEF)
  CHECK(software_rollback() == 0);
  CHECK(accelerated_guards() == 0);
#endif
  CHECK(view_dip(1002, 1250) == 802 && paint_covers(1002, 1003, 1250));
  CHECK(view_dip(799, 1500) == 533 && paint_covers(799, 800, 1500));
  CHECK(view_dip(801, 1750) == 458 && paint_covers(801, 802, 1750));
  CHECK(!paint_covers(799, 798, 1500) && !paint_covers(799, 801, 1500));
  CHECK(!paint_covers(799, 800, 1000));
#ifndef COOP_WITH_CEF
  CHECK(surface_pipe() == 0);
#endif
  OsrHandler osr(17);
  const Rect slot{10, 10, 100, 80};
  const std::array portals{Portal{slot, 49}, Portal{{25, 20, 20, 10}, 50},
                           Portal{{35, 20, 25, 10}, 80}};
  CHECK(osr.resize(slot, {15, 10, 100, 80}, 1250, portals));
  const auto revision = osr.revision();
  CHECK(!osr.resize(slot, slot, 0));
  CHECK(osr.revision() == revision);
  for (int x = 10; x < 110; ++x) {
    for (int y = 10; y < 90; ++y) {
      int hits = 0;
      for (auto r : osr.layout().visible)
        hits += x >= r.x && y >= r.y && x < r.x + r.width && y < r.y + r.height;
      CHECK(hits == (x >= 15 && !(x >= 25 && x < 60 && y >= 20 && y < 30)));
    }
  }
  const std::array dirty{Rect{-2, 1, 5, 5}, Rect{99, 79, 5, 8}, Rect{101, 80, 5, 8}};
  const auto dxgi = osr.export_dxgi(revision, 0x123456789, 42, dirty, 9, -2, 8);
  CHECK(dxgi && dxgi->texture.header.generation == 17 && dxgi->fence_value == 42);
  CHECK(dxgi->texture.header.width == 100 && dxgi->texture.header.height == 80);
  CHECK(dxgi->texture.handle == 0x123456789 && dxgi->texture.keyed_mutex_sequence == 8);
  CHECK(dxgi->layout.scale_factor_milli == 1250);
  CHECK(dxgi->layout.dirty_rects == std::vector<Rect>{{0, 1, 3, 5}, {99, 79, 1, 1}});
  CHECK(!osr.export_dxgi(revision, 0, 42, dirty));
  const Rect new_slot{0, 0, 128, 64};
  CHECK(osr.resize(new_slot, new_slot, 2000));
  std::array planes{Plane{16, 128, 0}, Plane{17, 128, 8192}};
  constexpr auto nv12 = 0x3231564e;
  CHECK(!osr.export_dma_buf(revision, nv12, 7, planes, dirty));
  const auto dma = osr.export_dma_buf(osr.revision(), nv12, 7, planes, dirty);
  CHECK(dma && dma->planes.size() == 2 && dma->layout.scale_factor_milli == 2000);
  const auto& p = dma->planes.back();
  CHECK(p.ancillary_fd == 17 && p.texture.fd == -1 && p.texture.plane_index == 1);
  CHECK(p.texture.fourcc == nv12 && p.texture.modifier == 7 && p.texture.offset == 8192);
  CHECK(p.texture.place_below_revision == osr.revision() && p.texture.plane_count == 2);
  planes[1].fd = -1;
  CHECK(!osr.export_dma_buf(osr.revision(), nv12, 7, planes, dirty));
  CHECK(osr.resize(slot, slot, 1000, {}, true));
  CHECK(!osr.export_dxgi(osr.revision(), 7, 42, dirty));

  CdpPipeFramer framer;
  std::vector<std::string> frames;
  CHECK(framer.push("{\"id\":", &frames, collect));
  CHECK(frames.empty() && !framer.finish());
  CHECK(framer.push("1}\0{}\0"sv, &frames, collect));
  CHECK(frames.size() == 2 && frames.front() == "{\"id\":1}" && framer.finish());
  CHECK(!framer.push("{}\0\xff\0"sv, &frames, collect));
  CHECK(frames.size() == 3 && !framer.finish());
  CHECK(!framer.push("{}\0"sv, &frames, collect));
  CdpPipeFramer oversized;
  CHECK(!oversized.push(std::string(kMaxFrameBytes + 1, 'x'), &frames, collect));
  CHECK(!Json::parse(R"({"x":1,"x":2})"));
  CHECK(!Json::parse("\"\\ud800\""));
  CHECK(!Json::parse("\"\xf0\x80\x80\x80\""));
  CHECK(Json::parse("\"\\ud83d\\ude00\"")->dump() == "\"\xf0\x9f\x98\x80\"");
  return 0;
}
}  // namespace

int main() noexcept try {
  return smoke();
} catch (...) {
  return 2;
}
