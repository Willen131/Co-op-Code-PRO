#pragma once
#include "surface.h"

#ifdef _WIN32
#include <array>
#include <cstddef>
#include <d3d11_1.h>
#include <wrl/client.h>

namespace coop::cef {

class FrameExport {
 public:
  using Deliver = std::function<bool(Json::Object)>;
  FrameExport() = default;
  ~FrameExport() noexcept;
  FrameExport(const FrameExport&) = delete;
  FrameExport& operator=(const FrameExport&) = delete;

  bool software(const OsrHandler&, std::span<const Rect>, const void*, int, int, const Deliver&);
  bool accelerated(const OsrHandler&, std::span<const Rect>, HANDLE, int, int, const Deliver&);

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
  HANDLE ensure_host_process(DWORD pid) noexcept;
  void reset_pool() noexcept;
  CachedSlot* acquire_slot(const D3D11_TEXTURE2D_DESC& desc);

  Microsoft::WRL::ComPtr<ID3D11Device1> device_;
  Microsoft::WRL::ComPtr<ID3D11DeviceContext> context_;
  LUID luid_{};
  DWORD host_pid_ = 0;
  HANDLE host_process_ = nullptr;
  std::array<CachedSlot, kTexturePoolSize> pool_{};
  std::size_t next_slot_ = 0;
};

}  // namespace coop::cef
#endif
