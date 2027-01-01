#include "frame_export.h"

#if defined(_WIN32) && defined(COOP_WITH_CEF)
#include <cstring>
#include <sstream>

namespace coop::cef {
namespace {
using Microsoft::WRL::ComPtr;
struct LocalHandle {
  HANDLE value;
  ~LocalHandle() { if (value) CloseHandle(value); }
};

// The host owns the handle only once the full descriptor has been sent.
class Transfer final : public FrameTransfer {
 public:
  explicit Transfer(std::shared_ptr<void> host) noexcept : host_(std::move(host)) {}
  ~Transfer() noexcept {
    if (remote_ && host_) DuplicateHandle(host_.get(), remote_, nullptr, nullptr, 0, FALSE,
                                          DUPLICATE_CLOSE_SOURCE);
  }
  bool duplicate(HANDLE value) noexcept {
    return host_ && DuplicateHandle(GetCurrentProcess(), value, host_.get(), &remote_,
                                    0, FALSE, DUPLICATE_SAME_ACCESS);
  }
  std::uintptr_t value() const noexcept { return reinterpret_cast<std::uintptr_t>(remote_); }
  void commit() noexcept override { remote_ = nullptr; }

 private:
  std::shared_ptr<void> host_;
  HANDLE remote_ = nullptr;
};
}  // namespace

void FrameExport::CachedSlot::reset() noexcept {
  if (shared_handle) {
    CloseHandle(shared_handle);
    shared_handle = nullptr;
  }
  mutex.Reset();
  texture.Reset();
  width = height = 0;
  format = DXGI_FORMAT_UNKNOWN;
  mip_levels = array_size = sample_count = sample_quality = 0;
}

bool FrameExport::CachedSlot::matches(const D3D11_TEXTURE2D_DESC& desc) const noexcept {
  return texture && mutex && shared_handle && width == desc.Width && height == desc.Height &&
         format == desc.Format && mip_levels == desc.MipLevels && array_size == desc.ArraySize &&
         sample_count == desc.SampleDesc.Count && sample_quality == desc.SampleDesc.Quality;
}

FrameExport::~FrameExport() noexcept {
  release_gpu_resources();
}

void FrameExport::release_gpu_resources() noexcept {
  // The host owns separate NT handles for frames already delivered.
  for (auto& slot : pool_) slot.reset();
  next_slot_ = 0;
  context_.Reset();
  device_.Reset();
  luid_ = {};
}

bool FrameExport::has_gpu_resources() const noexcept {
  if (device_ || context_) return true;
  for (const auto& slot : pool_) {
    if (slot.texture || slot.mutex || slot.shared_handle) return true;
  }
  return false;
}

std::shared_ptr<void> FrameExport::ensure_host_process(DWORD pid) {
  if (!pid) return {};
  if (!host_process_ || host_pid_ != pid) {
    HANDLE process = OpenProcess(PROCESS_DUP_HANDLE | SYNCHRONIZE, FALSE, pid);
    if (!process) {
      release_gpu_resources();
      return {};
    }
    host_process_.reset(process, CloseHandle);
    host_pid_ = pid;
  }
  // Pin the exact process, including while its last queued record is draining.
  // Never reopen a dead PID which may now identify an unrelated process.
  if (WaitForSingleObject(host_process_.get(), 0) != WAIT_TIMEOUT) {
    release_gpu_resources();
    return {};
  }
  return host_process_;
}

FrameExport::CachedSlot* FrameExport::acquire_slot(const D3D11_TEXTURE2D_DESC& desc) {
  for (auto& slot : pool_) {
    if (slot.texture && !slot.matches(desc)) slot.reset();
  }
  for (std::size_t i = 0; i < kTexturePoolSize; ++i) {
    const auto idx = (next_slot_ + i) % kTexturePoolSize;
    auto& slot = pool_[idx];
    if (slot.matches(desc) && slot.mutex->AcquireSync(0, 0) == S_OK) {
      next_slot_ = (idx + 1) % kTexturePoolSize;
      return &slot;
    }
  }
  std::size_t target = next_slot_;
  for (std::size_t i = 0; i < kTexturePoolSize; ++i) {
    const auto idx = (next_slot_ + i) % kTexturePoolSize;
    if (!pool_[idx].texture) { target = idx; break; }
  }
  auto& slot = pool_[target];
  slot.reset();
  ComPtr<ID3D11Texture2D> copy;
  ComPtr<IDXGIKeyedMutex> mutex;
  ComPtr<IDXGIResource1> resource;
  LocalHandle shared{};
  if (FAILED(device_->CreateTexture2D(&desc, nullptr, &copy)) || FAILED(copy.As(&mutex)) ||
      FAILED(copy.As(&resource)) ||
      FAILED(resource->CreateSharedHandle(nullptr, DXGI_SHARED_RESOURCE_READ |
                                          DXGI_SHARED_RESOURCE_WRITE, nullptr, &shared.value)) ||
      mutex->AcquireSync(0, 0) != S_OK) {
    return nullptr;
  }
  slot.texture = std::move(copy);
  slot.mutex = std::move(mutex);
  slot.shared_handle = shared.value;
  shared.value = nullptr;
  slot.width = desc.Width;
  slot.height = desc.Height;
  slot.format = desc.Format;
  slot.mip_levels = desc.MipLevels;
  slot.array_size = desc.ArraySize;
  slot.sample_count = desc.SampleDesc.Count;
  slot.sample_quality = desc.SampleDesc.Quality;
  next_slot_ = (target + 1) % kTexturePoolSize;
  return &slot;
}

bool FrameExport::software(const OsrHandler& osr, std::span<const Rect> dirty, const void* pixels,
                           int width, int height, const Deliver& deliver) {
  auto cfg = current_gpu_channel();
  const auto& slot = osr.layout().slot;
  auto stride = std::uint64_t(slot.width) * 4;
  auto bytes = stride * slot.height;
  if (!pixels || !cfg.host_pid || !bytes || bytes > UINT32_MAX ||
      width < slot.width || height < slot.height ||
      std::uint64_t(width) * 4 * height > SIZE_MAX) return false;
  auto host = ensure_host_process(cfg.host_pid);
  if (!host) return false;
  if (device_) release_gpu_resources();
  LocalHandle section{CreateFileMappingW(INVALID_HANDLE_VALUE, nullptr, PAGE_READWRITE,
                                          0, static_cast<DWORD>(bytes), nullptr)};
  if (!section.value) return false;
  void* writable = MapViewOfFile(section.value, FILE_MAP_WRITE, 0, 0, bytes);
  if (!writable) return false;
  if (width == slot.width) {
    std::memcpy(writable, pixels, bytes);
  } else {
    for (int row = 0; row < slot.height; ++row)
      std::memcpy(static_cast<char*>(writable) + row * stride,
                  static_cast<const char*>(pixels) + std::size_t(row) * width * 4, stride);
  }
  UnmapViewOfFile(writable);
  auto transfer = std::make_unique<Transfer>(std::move(host));
  if (!transfer->duplicate(section.value)) return false;
  auto data = surface_metadata(osr, dirty, "software");
  std::ostringstream handle;
  handle << "0x" << std::hex << transfer->value();
  data["shmHandle"] = handle.str();
  data["duplicated"] = true;
  data["stride"] = double(stride);
  data["byteLength"] = double(bytes);
  data["pixelFormat"] = "BGRA8";
  return deliver(std::move(data), std::move(transfer));
}

bool FrameExport::open_device(const GpuChannelConfig& config) {
  release_gpu_resources();
  ComPtr<IDXGIFactory1> factory;
  if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) return false;
  for (UINT index = 0;; ++index) {
    ComPtr<IDXGIAdapter1> adapter;
    if (FAILED(factory->EnumAdapters1(index, &adapter))) return false;
    DXGI_ADAPTER_DESC1 desc{};
    if (FAILED(adapter->GetDesc1(&desc))) continue;
    if ((config.luid_low || config.luid_high) &&
        (config.luid_low != desc.AdapterLuid.LowPart || config.luid_high != desc.AdapterLuid.HighPart))
      continue;
    ComPtr<ID3D11Device> base;
    if (FAILED(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr,
                                 D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0, D3D11_SDK_VERSION,
                                 &base, nullptr, &context_))) continue;
    luid_ = desc.AdapterLuid;
    return SUCCEEDED(base.As(&device_));
  }
}

AcceleratedResult FrameExport::accelerated(const OsrHandler& osr, std::span<const Rect> dirty,
                                           HANDLE borrowed, int x, int y, const Deliver& deliver) {
  constexpr auto failed = AcceleratedResult::ExportFailed;
  auto cfg = current_gpu_channel();
  if (!borrowed || cfg.software || !cfg.host_pid) return failed;
  auto host = ensure_host_process(cfg.host_pid);
  if (!host) return failed;
  if ((!device_ || FAILED(device_->GetDeviceRemovedReason())) && !open_device(cfg)) return failed;
  ComPtr<ID3D11Texture2D> source;
  if (FAILED(device_->OpenSharedResource1(borrowed, IID_PPV_ARGS(&source)))) return failed;
  D3D11_TEXTURE2D_DESC desc{};
  source->GetDesc(&desc);
  const auto& slot = osr.layout().slot;
  if (x < 0 || y < 0 || slot.width <= 0 || slot.height <= 0 ||
      std::uint64_t(x) + std::uint64_t(slot.width) > desc.Width ||
      std::uint64_t(y) + std::uint64_t(slot.height) > desc.Height) return failed;
  desc.Width = static_cast<UINT>(slot.width);
  desc.Height = static_cast<UINT>(slot.height);
  desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX;
  desc.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
  auto* cached = acquire_slot(desc);
  if (!cached) return failed;
  D3D11_BOX box{UINT(x), UINT(y), 0, UINT(x) + desc.Width, UINT(y) + desc.Height, 1};
  context_->CopySubresourceRegion(cached->texture.Get(), 0, 0, 0, 0, source.Get(), 0, &box);
  context_->Flush();
  if (FAILED(cached->mutex->ReleaseSync(1))) {
    cached->reset();
    return failed;
  }
  // Declared before Transfer so ~Transfer closes the remote handle before resetting the mutex key.
  struct SlotRecovery {
    CachedSlot* slot;
    bool committed = false;
    ~SlotRecovery() noexcept {
      if (slot && !committed && slot->mutex) {
        if (slot->mutex->AcquireSync(1, 0) != S_OK || FAILED(slot->mutex->ReleaseSync(0))) {
          slot->reset();
        }
      }
    }
  } recovery{cached};
  auto transfer = std::make_unique<Transfer>(std::move(host));
  if (!transfer->duplicate(cached->shared_handle)) return failed;
  auto frame = osr.export_dxgi(osr.revision(), transfer->value(), 1, dirty,
                               luid_.LowPart, luid_.HighPart, 1);
  if (!frame) return failed;
  auto data = surface_metadata(*frame);
  data["duplicated"] = true;
  if (cfg.texture_channel) {
    if (!transmit_dxgi_texture(*frame)) return failed;
    // The binary descriptor already transferred ownership to its reader.
    transfer->commit();
    recovery.committed = true;
  }
  const bool queued = deliver(std::move(data), std::move(transfer));
  if (queued) recovery.committed = true;
  return frame_delivery(queued);
}

}  // namespace coop::cef
#endif
