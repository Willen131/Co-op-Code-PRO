#pragma once
#include "surface.h"

namespace coop::cef {

enum class AcceleratedResult { ExportFailed, DeliveryRejected, Queued };

constexpr AcceleratedResult frame_delivery(bool queued) noexcept {
  return queued ? AcceleratedResult::Queued : AcceleratedResult::DeliveryRejected;
}

// Recreating the browser in software mode cannot relieve CDP backpressure.
constexpr bool requires_software_fallback(AcceleratedResult result) noexcept {
  return result == AcceleratedResult::ExportFailed;
}

}  // namespace coop::cef

#if defined(_WIN32) && defined(COOP_WITH_CEF)
#include <array>
#include <cstddef>
#include <d3d11_1.h>
#include <wrl/client.h>

namespace coop::cef {

class FrameExport {
 public:
  using Deliver = std::function<bool(Json::Object, PendingFrame)>;
  FrameExport() = default;
  ~FrameExport() noexcept;
  FrameExport(const FrameExport&) = delete;
  FrameExport& operator=(const FrameExport&) = delete;

  bool software(const OsrHandler&, std::span<const Rect>, const void*, int, int, const Deliver&);
  AcceleratedResult accelerated(const OsrHandler&, std::span<const Rect>, HANDLE, int, int,
                                const Deliver&);
  void release_gpu_resources() noexcept;
  bool has_gpu_resources() const noexcept;

 private:
  struct CachedSlot {
    Microsoft::WRL::ComPtr<ID3D11Texture2D> texture;
    Microsoft::WRL::ComPtr<IDXGIKeyedMutex> mutex;
    HANDLE shared_handle = nullptr;
    UINT width = 0;
    UINT height = 0;
    DXGI_FORMAT format = DXGI_FORMAT_UNKNOWN;
    UINT mip_levels = 0;
    UINT array_size = 0;
    UINT sample_count = 0;
    UINT sample_quality = 0;

    void reset() noexcept;
    bool matches(const D3D11_TEXTURE2D_DESC& desc) const noexcept;
  };

  static constexpr std::size_t kTexturePoolSize = 3;

  bool open_device(const GpuChannelConfig&);
  std::shared_ptr<void> ensure_host_process(DWORD pid);
  CachedSlot* acquire_slot(const D3D11_TEXTURE2D_DESC& desc);

  Microsoft::WRL::ComPtr<ID3D11Device1> device_;
  Microsoft::WRL::ComPtr<ID3D11DeviceContext> context_;
  LUID luid_{};
  DWORD host_pid_ = 0;
  std::shared_ptr<void> host_process_;
  std::array<CachedSlot, kTexturePoolSize> pool_{};
  std::size_t next_slot_ = 0;
};

}  // namespace coop::cef
#endif
