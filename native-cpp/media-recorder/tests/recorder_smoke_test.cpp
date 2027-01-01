#include "../src/recorder.hpp"

#include <array>
#include <atomic>
#include <barrier>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <fstream>
#include <limits>
#include <stdexcept>
#include <thread>

#ifdef _WIN32
#include <d3d11.h>
#include <wrl/client.h>
#endif

namespace {
using namespace recorder;
constexpr CoopRecorderConfig config{320, 180, 60, 0, COOP_RECORDER_H264_MP4, 1};
constexpr size_t pixels = config.width * config.height;
void require(bool ok, const char* message) {
  if (!ok) throw std::runtime_error(message);
}

struct Texture {
  Bytes rgba = Bytes(pixels * 4, 0);
#ifdef _WIN32
  Microsoft::WRL::ComPtr<ID3D11Texture2D> texture;
#endif
  Texture() {
    for (size_t i = 0; i < pixels; ++i) {
      rgba[4*i] = uint8_t(i % config.width);
      rgba[4*i+1] = uint8_t(i / config.width);
      rgba[4*i+2] = 96;
      rgba[4*i+3] = 255;
    }
#ifdef _WIN32
    Microsoft::WRL::ComPtr<ID3D11Device> device;
    require(SUCCEEDED(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_WARP, nullptr, 0, nullptr, 0,
                                        D3D11_SDK_VERSION, &device, nullptr, nullptr)), "D3D11 WARP");
    D3D11_TEXTURE2D_DESC desc{};
    desc.Width = config.width;
    desc.Height = config.height;
    desc.MipLevels = desc.ArraySize = desc.SampleDesc.Count = 1;
    desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.Usage = D3D11_USAGE_DEFAULT;
    D3D11_SUBRESOURCE_DATA data{rgba.data(), 4*config.width, 0};
    require(SUCCEEDED(device->CreateTexture2D(&desc, &data, &texture)), "RGBA texture");
#endif
  }
  void* get() {
#ifdef _WIN32
    return texture.Get();
#else
    return rgba.data();
#endif
  }
};

auto start(CoopRecorderConfig c) {
  CoopRecorderHandle* handle = nullptr;
  require(coop_recorder_start(&c, &handle) == COOP_RECORDER_OK && handle, "start");
  return std::unique_ptr<CoopRecorderHandle, decltype(&coop_recorder_destroy)>(
      handle, coop_recorder_destroy);
}

Bytes record(Texture& texture, CoopRecorderConfig c) {
  auto owner = start(c);
  auto* h = owner.get();
  CoopOverlayInputEvent click{0, COOP_OVERLAY_POINTER_CLICK, 42, 28, nullptr, 0, 0};
  uint8_t label[] = "Ctrl+K";
  CoopOverlayInputEvent key{1000, COOP_OVERLAY_KEYSTROKE, 0, 0, label, sizeof(label)-1, 1};
  require(coop_recorder_push_input(h, &click) == COOP_RECORDER_OK, "pointer");
  require(coop_recorder_push_input(h, &key) == COOP_RECORDER_OK, "keystroke");
  label[0] = 'X';
  require(coop_recorder_submit_texture(h, texture.get(), 0) == COOP_RECORDER_OK, "first");
  require(coop_recorder_submit_texture(h, texture.get(), 0) == COOP_RECORDER_INVALID_ARGUMENT,
          "duplicate PTS");
  require(coop_recorder_submit_texture(h, texture.get(), 16666) == COOP_RECORDER_OK, "second");
  require(coop_recorder_submit_texture(h, texture.get(), 33333) == COOP_RECORDER_OK, "third");
  const uint8_t* data = nullptr;
  size_t size = 0;
  require(coop_recorder_stop_and_drain(h, &data, &size) == COOP_RECORDER_OK, "drain");
  require(data && size > 64, "empty recording");
  Bytes bytes(data, data + size);
  require(coop_recorder_stop_and_drain(h, &data, &size) == COOP_RECORDER_INVALID_STATE &&
          !data && !size, "second drain");
  require(coop_recorder_submit_texture(h, texture.get(), 50000) == COOP_RECORDER_INVALID_STATE,
          "frame after stop");
  require(coop_recorder_destroy(owner.release()) == COOP_RECORDER_OK, "destroy");
  return bytes;
}

void concurrent_submissions(Texture& texture) {
  Texture other;  // A separate WARP device forces staging cache replacement on Windows.
  auto owner = start(config);
  auto* h = owner.get();
  std::barrier ready(2);
  std::array<CoopRecorderStatus, 4> results{};
  auto submit = [&](void* source, size_t index) {
    ready.arrive_and_wait();
    results[index] = coop_recorder_submit_texture(h, source, index * 16667u);
  };
  std::jthread producer([&] {
    submit(texture.get(), 0);
    submit(texture.get(), 3);
  });
  submit(other.get(), 1);
  submit(other.get(), 2);
  producer.join();

  // At most four frames fit in these two rounds. Only the earlier PTS can lose a race.
  for (size_t i = 0; i < results.size(); i += 2) {
    require(results[i] == COOP_RECORDER_OK || results[i] == COOP_RECORDER_INVALID_ARGUMENT,
            "concurrent earlier PTS");
    require(results[i + 1] == COOP_RECORDER_OK, "concurrent later PTS");
  }
  const uint8_t* data = nullptr;
  size_t size = 0;
  require(coop_recorder_stop_and_drain(h, &data, &size) == COOP_RECORDER_OK,
          "concurrent drain");
  require(data && size > 64 && std::memcmp(data + 4, "ftyp", 4) == 0, "concurrent MP4");
  require(coop_recorder_destroy(owner.release()) == COOP_RECORDER_OK, "concurrent destroy");
}

Bytes fallback(Texture& texture) {
  Output output;
  auto writer = make_fallback(config, output.pending());
  auto nv12 = to_nv12(config, texture.rgba);
  Bytes restored(texture.rgba.size());
  from_nv12(config, nv12.data(), config.width, restored);
  require(restored[3] == 255 && restored[2] >= 94 && restored[2] <= 98, "NV12 conversion");
  writer->write(Frame{0, 16666, {}, {}}, nv12);
  writer->write(Frame{16666, 16667, {}, {}}, nv12);
  writer->finish();
  writer.reset();
  return output.publish();
}

void overlays(Texture& texture) {
  OverlayQueue q;
  uint8_t label[] = "A";
  uint8_t hidden[] = "[redacted]";
  require(q.push({100, COOP_OVERLAY_KEYSTROKE, 0, 0, hidden, sizeof(hidden)-1, 1}) ==
          COOP_RECORDER_OK, "redaction");
  require(q.push({50, COOP_OVERLAY_KEYSTROKE, 0, 0, label, 1, 1}) == COOP_RECORDER_OK, "label");
  label[0] = 'B';
  require(!q.snapshot(49).key.label[0], "future event");
  Frame frame{50, 16666, texture.rgba, q.snapshot(50)};
  require(frame.overlay.key.label[0] == 'A', "borrowed label");
  composite(config, frame);
  require(frame.rgba != texture.rgba, "HUD pixels");
  require(!q.snapshot(100).key.label[0], "redacted key");
  for (int i = 0; i < 256; ++i)
    require(q.push({150, COOP_OVERLAY_POINTER_DOWN, 10, 5, nullptr, 0, 0}) == COOP_RECORDER_OK,
            "ring capacity");
  require(q.push({}) == COOP_RECORDER_BUSY, "ring backpressure");
  require(q.snapshot(150).down, "button state");
  require(q.push({160, COOP_OVERLAY_CLEAR, 0, 0, nullptr, 0, 0}) == COOP_RECORDER_OK &&
          !q.snapshot(160).down, "clear");
}

void save(const char* name, const Bytes& bytes) {
  std::ofstream file(name, std::ios::binary);
  file.exceptions(std::ios::badbit | std::ios::failbit);
  file.write(reinterpret_cast<const char*>(bytes.data()), std::streamsize(bytes.size()));
}

void verify_bounds_and_fallback_cap(Texture& texture) {
  size_t bytes = 0;
  require(!checked_rgba_bytes(0, 180, bytes), "zero width");
  require(!checked_rgba_bytes(320, 0, bytes), "zero height");
  require(!checked_rgba_bytes(321, 180, bytes), "odd width");
  require(!checked_rgba_bytes(8194, 180, bytes), "oversized width");
  require(!checked_rgba_bytes(UINT32_MAX, UINT32_MAX, bytes), "u32 overflow rgba");
  require(!checked_nv12_bytes(UINT32_MAX, UINT32_MAX, bytes), "u32 overflow nv12");
  require(checked_rgba_bytes(8192, 8192, bytes) && bytes == 268435456u, "max rgba");
  require(checked_nv12_bytes(1920, 1080, bytes) && bytes == 3110400u, "1080p nv12");

  CoopRecorderConfig bad = config;
  bad.width = 0;
  require(coop_recorder_normalize_config(&bad) == COOP_RECORDER_INVALID_ARGUMENT, "bad zero w");
  bad = config;
  bad.width = UINT32_MAX - 1u;
  bad.height = UINT32_MAX - 1u;
  require(coop_recorder_normalize_config(&bad) == COOP_RECORDER_INVALID_ARGUMENT, "bad overflow");
  bad = config;
  bad.width = 8192;
  bad.height = 8192;
  bad.bitrate_bps = 0;
  require(coop_recorder_normalize_config(&bad) == COOP_RECORDER_OK &&
          bad.bitrate_bps == COOP_RECORDER_MAX_BITRATE_BPS, "8k bitrate clamp");

  TextureReader reader;
  Bytes out;
  require(reader.read(config, nullptr, out) == COOP_RECORDER_INVALID_ARGUMENT, "null texture");
  CoopRecorderConfig zero_cfg = config;
  zero_cfg.height = 0;
  require(reader.read(zero_cfg, texture.get(), out) == COOP_RECORDER_INVALID_ARGUMENT, "zero cfg read");

  OverlayQueue oq;
  require(oq.push({0, COOP_OVERLAY_POINTER_MOVE, NAN, 1.0f, nullptr, 0, 0}) ==
          COOP_RECORDER_INVALID_ARGUMENT, "nan pointer");
  require(oq.push({0, COOP_OVERLAY_KEYSTROKE, 0, 0, nullptr, 4, 0}) ==
          COOP_RECORDER_INVALID_ARGUMENT, "null key label");
  require(oq.push({0, COOP_OVERLAY_KEYSTROKE, 0, 0, nullptr, 0, 2}) ==
          COOP_RECORDER_INVALID_ARGUMENT, "invalid held");

  auto threw = [](auto fn) {
    try { fn(); return false; } catch (const std::exception&) { return true; }
  };
  Bytes tiny(4, 0);
  require(threw([&] { (void)to_nv12(config, tiny); }), "to_nv12 short buf");
  require(threw([&] { from_nv12(config, nullptr, config.width, out); }), "from_nv12 null");
  Frame underflow_frame{10, 16666, tiny, {}};
  composite(config, underflow_frame);

  // Strict fallback byte-cap guard: budget fits 2 frames and deterministically rejects 3rd.
  auto nv12 = to_nv12(config, texture.rgba);
  auto two_frame_mp4 = fallback(texture);
  const uint64_t two_frame_cap = uint64_t(two_frame_mp4.size()) + 1024ull;
  {
    Output capped_out;
    auto capped = make_fallback(config, capped_out.pending(), two_frame_cap);
    capped->write(Frame{0, 16666, {}, {}}, nv12);
    capped->write(Frame{16666, 16667, {}, {}}, nv12);
    bool rejected = false;
    try {
      capped->write(Frame{33333, 16667, {}, {}}, nv12);
    } catch (const std::length_error&) {
      rejected = true;
    }
    require(rejected, "fallback 3rd frame must hit byte cap");
    capped->finish();
    capped.reset();
    auto bounded = capped_out.publish();
    require(bounded.size() <= two_frame_cap, "fallback output must stay within cap");
  }
  require(threw([&] {
    Output bad_out;
    auto w = make_fallback(config, bad_out.pending(), 4096u);
    w->write(Frame{0, 16666, {}, {}}, tiny);
  }), "fallback rejects undersized nv12");
  require(threw([&] {
    Output mono_out;
    auto w = make_fallback(config, mono_out.pending(), two_frame_cap);
    w->write(Frame{20000, 16666, {}, {}}, nv12);
    w->write(Frame{10000, 16666, {}, {}}, nv12);
  }), "fallback rejects non-monotonic pts");
}
}  // namespace

int main(int argc, char** argv) {
  try {
    uint32_t abi = 0;
    require(coop_recorder_abi_version(nullptr) == COOP_FFI_ERROR_INVALID_ARGUMENT, "null abi");
    require(coop_recorder_abi_version(&abi) == COOP_FFI_OK && abi == COOP_MEDIA_RECORDER_ABI_VERSION,
            "abi version");
    require(coop_recorder_normalize_config(nullptr) == COOP_RECORDER_INVALID_ARGUMENT, "null cfg");
    require(coop_recorder_start(nullptr, nullptr) == COOP_RECORDER_INVALID_ARGUMENT, "null start");
    require(coop_recorder_submit_texture(nullptr, nullptr, 0) == COOP_RECORDER_INVALID_ARGUMENT,
            "null submit");
    require(coop_recorder_push_input(nullptr, nullptr) == COOP_RECORDER_INVALID_ARGUMENT,
            "null push");
    require(coop_recorder_stop_and_drain(nullptr, nullptr, nullptr) == COOP_RECORDER_INVALID_ARGUMENT,
            "null drain");
    auto c = config;
    c.width = 1920;
    c.height = 1080;
    require(coop_recorder_normalize_config(&c) == COOP_RECORDER_OK && c.bitrate_bps == 6220800,
            "computed bitrate");
    Texture texture;
    {
      auto owner = start(config);
      std::barrier ready(12);
      std::atomic_int accepted{}, unexpected{};
      std::vector<std::jthread> workers;
      for (int i = 0; i < 12; ++i) workers.emplace_back([&] {
        ready.arrive_and_wait();
        auto result = coop_recorder_submit_texture(owner.get(), texture.get(), 0);
        if (result == COOP_RECORDER_OK) ++accepted;
        else if (result != COOP_RECORDER_INVALID_ARGUMENT && result != COOP_RECORDER_BUSY) ++unexpected;
      });
      workers.clear();
      require(accepted == 1 && !unexpected, "concurrent submit must accept a timestamp once");
    }
    concurrent_submissions(texture);
    overlays(texture);
    auto media = record(texture, config);
    require(std::memcmp(media.data()+4, "ftyp", 4) == 0, "MP4 signature");
    auto pcm = fallback(texture);
    require(pcm == fallback(texture), "deterministic AVC");
    verify_bounds_and_fallback_cap(texture);
    c = config;
    c.codec = COOP_RECORDER_VP9_WEBM;
    c.hw_accel = 0;
    c.fps = 30;
    Bytes vp9;
    CoopRecorderHandle* probe = nullptr;
    const auto status = coop_recorder_start(&c, &probe);
    if (status == COOP_RECORDER_OK) {
      coop_recorder_destroy(probe);
      vp9 = record(texture, c);
      require(!std::memcmp(vp9.data(), "\x1a\x45\xdf\xa3", 4), "WebM signature");
    } else {
      require(status == COOP_RECORDER_UNSUPPORTED && !probe, "unavailable VP9 encoder");
    }
    if (argc == 4) {
      save(argv[1], media);
      save(argv[2], pcm);
      if (!vp9.empty()) save(argv[3], vp9);
    }
    auto empty = start(config);
    const uint8_t* out = media.data();
    size_t size = media.size();
    require(coop_recorder_stop_and_drain(empty.get(), &out, &size) == COOP_RECORDER_ENCODE_FAILED &&
            !out && !size, "empty drain");
    auto cancel = start(config);
    require(coop_recorder_submit_texture(cancel.get(), texture.get(), 0) == COOP_RECORDER_OK,
            "cancel frame");
    cancel.reset();
    require(coop_recorder_destroy(nullptr) == COOP_RECORDER_OK, "null destroy");
    std::printf("PASS media=%zu fallback=%zu vp9=%zu\n", media.size(), pcm.size(), vp9.size());
    return 0;
  } catch (const std::exception& ex) {
    std::fprintf(stderr, "FAIL %s\n", ex.what());
    return 1;
  }
}
