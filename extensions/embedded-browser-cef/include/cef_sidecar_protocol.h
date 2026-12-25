#ifndef COOP_CEF_SIDECAR_PROTOCOL_H
#define COOP_CEF_SIDECAR_PROTOCOL_H

#include <bit>
#include <cstddef>
#include <cstdint>
#include <optional>
#include <span>
#include <string>
#include <string_view>
#include <type_traits>
#include <vector>

#define COOP_CEF_SIDECAR_PROTOCOL_VERSION 1u

namespace coop::cef {

// CDP notifies the host of frame metadata. GPU resources require separate IPC.
inline constexpr char kSurfaceFrameEvent[] = "Coop.osrSurfaceFrame";
inline constexpr char kPipeSwitch[] = "--remote-debugging-pipe";
inline constexpr int kChildReadFd = 3;
inline constexpr int kChildWriteFd = 4;
inline constexpr std::size_t kMaxFrameBytes = 64u * 1024u * 1024u;

enum class TextureKind : std::uint32_t {
  Win32DxgiSharedHandle = 1,
  WaylandDmaBufPlane = 2,
};

// One channel per tab. Reject an unknown version/kind, wrong byte count or stale lease.
struct TextureHeader {
  std::uint32_t version;
  TextureKind kind;
  std::uint32_t byte_count;  // Includes this header.
  std::uint32_t width;
  std::uint32_t height;
  std::uint32_t reserved;  // Zero.
  std::uint64_t generation;
  std::uint64_t layout_revision;
};

struct Win32DxgiSharedHandle {
  TextureHeader header;
  std::uint64_t handle;  // HANDLE duplicated into the receiver, closed by the receiver.
  std::uint32_t luid_low;
  std::int32_t luid_high;
  std::uint64_t keyed_mutex_sequence;  // Acquire this key and release key + 1.
};

// One record per plane. Import only when all planes of this revision have arrived.
struct WaylandDmaBufPlane {
  TextureHeader header;
  std::uint64_t modifier;
  std::uint64_t place_below_revision;  // wl_subsurface::place_below parent commit.
  std::uint32_t fourcc;
  std::uint32_t stride;
  std::uint32_t offset;
  std::int32_t fd;  // -1 on wire. Receiver installs the single SCM_RIGHTS fd.
  std::uint32_t plane_index;
  std::uint32_t plane_count;
};

static_assert(std::endian::native == std::endian::little);
static_assert(sizeof(TextureHeader) == 40 && offsetof(TextureHeader, generation) == 24);
static_assert(std::is_trivially_copyable_v<Win32DxgiSharedHandle>);
static_assert(std::is_trivially_copyable_v<WaylandDmaBufPlane>);
static_assert(sizeof(Win32DxgiSharedHandle) == 64);
static_assert(offsetof(Win32DxgiSharedHandle, handle) == 40);
static_assert(offsetof(Win32DxgiSharedHandle, keyed_mutex_sequence) == 56);
static_assert(sizeof(WaylandDmaBufPlane) == 80);
static_assert(offsetof(WaylandDmaBufPlane, place_below_revision) == 48);
static_assert(offsetof(WaylandDmaBufPlane, fd) == 68);

struct Rect {
  std::int32_t x, y, width, height;
  bool operator==(const Rect&) const = default;
};

struct Portal {
  Rect bounds;
  int z;
};

// All rectangles use parent client pixels except paint damage, which is surface-local.
struct FrameLayout {
  Rect slot;
  std::uint32_t scale_factor_milli;
  std::vector<Rect> visible;
  std::vector<Rect> dirty_rects;
  std::uint64_t frame_generation = 0;
};

struct DxgiFrame {
  Win32DxgiSharedHandle texture;
  std::uint64_t fence_value;
  FrameLayout layout;
};

struct Plane {
  std::int32_t fd;
  std::uint32_t stride, offset;
};

struct DmaBufExport {
  WaylandDmaBufPlane texture;
  int ancillary_fd;  // Borrowed until the accelerated paint callback returns.
};

struct DmaBufFrame {
  std::vector<DmaBufExport> planes;
  FrameLayout layout;
};

class OsrHandler {
 public:
  explicit OsrHandler(std::uint64_t generation = 1) noexcept : generation_(generation) {}
  bool resize(Rect slot, Rect clip, std::uint32_t scale_factor_milli,
              std::span<const Portal> portals = {}, bool modal = false,
              std::uint64_t frame_generation = 0) noexcept;
  std::uint64_t revision() const noexcept { return revision_; }
  std::uint64_t generation() const noexcept { return generation_; }
  const FrameLayout& layout() const noexcept { return layout_; }
  std::optional<DxgiFrame> export_dxgi(
      std::uint64_t revision, std::uint64_t dxgi_shared_handle, std::uint64_t fence_value,
      std::span<const Rect> dirty, std::uint32_t luid_low = 0, std::int32_t luid_high = 0,
      std::uint64_t keyed_mutex_sequence = 0) const noexcept;
  std::optional<DmaBufFrame> export_dma_buf(
      std::uint64_t place_below_revision, std::uint32_t drm_fourcc, std::uint64_t modifier,
      std::span<const Plane> planes, std::span<const Rect> dirty) const noexcept;

 private:
  TextureHeader header(TextureKind kind, std::uint32_t bytes) const noexcept;
  FrameLayout damage(std::span<const Rect> dirty) const;
  std::uint64_t generation_;
  std::uint64_t revision_ = 0;
  FrameLayout layout_{};
};

class CdpPipeFramer {
 public:
  using Emit = bool (*)(void*, std::string_view);
  bool push(std::string_view bytes, void* context, Emit emit) noexcept;
  bool finish() const noexcept { return !failed_ && pending_.empty(); }

 private:
  bool failed_ = false;
  std::string pending_;
};

struct GpuChannelConfig {
  std::uint32_t host_pid = 0;
  std::optional<std::uintptr_t> texture_channel{};
  std::uint32_t luid_low = 0;
  std::int32_t luid_high = 0;
  bool software = false;
};

void configure_gpu_channel(GpuChannelConfig config) noexcept;
GpuChannelConfig current_gpu_channel() noexcept;
std::optional<std::uint64_t> duplicate_dxgi_handle_for_host(
    std::uint64_t source_handle, std::uint32_t host_pid) noexcept;
bool transmit_dxgi_texture(const DxgiFrame& frame) noexcept;
bool transmit_dmabuf_planes(const DmaBufFrame& frame) noexcept;

int run_pipe(std::uintptr_t input, std::uintptr_t output,
             std::optional<std::uintptr_t> control = {}) noexcept;

}  // namespace coop::cef

#endif
