#include "cef_sidecar_protocol.h"
#include "pipe_write.h"

#include <algorithm>
#include <mutex>
#include <cstring>
#include <limits>
#include <utility>

#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#elif defined(__linux__)
#include <cerrno>
#include <sys/socket.h>
#include <unistd.h>
#endif

namespace coop::cef {
namespace {

using Coord = std::int64_t;
Coord right(Rect r) noexcept { return Coord{r.x} + r.width; }
Coord bottom(Rect r) noexcept { return Coord{r.y} + r.height; }

std::optional<Rect> intersect(Rect a, Rect b) noexcept {
  const auto x = std::max(a.x, b.x);
  const auto y = std::max(a.y, b.y);
  const auto w = std::min(right(a), right(b)) - x;
  const auto h = std::min(bottom(a), bottom(b)) - y;
  if (w <= 0 || h <= 0) return {};
  return Rect{x, y, static_cast<int>(w), static_cast<int>(h)};
}

void subtract(Rect r, Rect portal, std::vector<Rect>& out) {
  const auto cut = intersect(r, portal);
  if (!cut) {
    out.push_back(r);
    return;
  }
  if (r.y < cut->y) out.push_back({r.x, r.y, r.width, cut->y - r.y});
  if (bottom(*cut) < bottom(r)) {
    out.push_back({r.x, static_cast<int>(bottom(*cut)), r.width,
                   static_cast<int>(bottom(r) - bottom(*cut))});
  }
  if (r.x < cut->x) out.push_back({r.x, cut->y, cut->x - r.x, cut->height});
  if (right(*cut) < right(r)) {
    out.push_back({static_cast<int>(right(*cut)), cut->y,
                   static_cast<int>(right(r) - right(*cut)), cut->height});
  }
}

}  // namespace

bool OsrHandler::resize(Rect slot, Rect clip, std::uint32_t scale_factor_milli,
                        std::span<const Portal> portals, bool modal,
                        std::uint64_t frame_generation) noexcept try {
  constexpr Coord limit = Coord{std::numeric_limits<std::int32_t>::max()} + 1;
  if (!generation_ || revision_ == UINT64_MAX || !scale_factor_milli || slot.width <= 0 ||
      slot.height <= 0 || right(slot) > limit || bottom(slot) > limit) return false;

  if (!frame_generation) frame_generation = layout_.frame_generation + 1;
  if (frame_generation < layout_.frame_generation || !frame_generation) return false;
  if (revision_ > 1 && frame_generation == layout_.frame_generation &&
      (slot != layout_.slot || scale_factor_milli != layout_.scale_factor_milli)) return false;
  FrameLayout next{slot, scale_factor_milli, {}, {}, frame_generation};
  if (auto region = intersect(slot, clip); region && !modal) next.visible.push_back(*region);
  std::vector<Rect> pieces;
  for (const auto& portal : portals) {
    if (next.visible.empty()) break;
    if (portal.z < 50) continue;
    pieces.clear();
    for (auto rect : next.visible) subtract(rect, portal.bounds, pieces);
    next.visible.swap(pieces);
  }
  layout_ = std::move(next);
  ++revision_;
  return true;
} catch (...) {
  return false;
}

TextureHeader OsrHandler::header(TextureKind kind, std::uint32_t bytes) const noexcept {
  return {COOP_CEF_SIDECAR_PROTOCOL_VERSION, kind, bytes,
          static_cast<std::uint32_t>(layout_.slot.width),
          static_cast<std::uint32_t>(layout_.slot.height), 0, generation_, layout_.frame_generation};
}

FrameLayout OsrHandler::damage(std::span<const Rect> dirty) const {
  auto result = layout_;
  const auto slot = layout_.slot;
  const Rect surface{0, 0, slot.width, slot.height};
  for (auto r : dirty) {
    if (auto clipped = intersect(r, surface)) result.dirty_rects.push_back(*clipped);
  }
  return result;
}

std::optional<DxgiFrame> OsrHandler::export_dxgi(
    std::uint64_t revision, std::uint64_t dxgi_shared_handle, std::uint64_t fence_value,
    std::span<const Rect> dirty, std::uint32_t luid_low, std::int32_t luid_high,
    std::uint64_t keyed_mutex_sequence) const noexcept try {
  if (!dxgi_shared_handle || dxgi_shared_handle == UINT64_MAX || revision != revision_ ||
      layout_.visible.empty()) return {};
  return DxgiFrame{{header(TextureKind::Win32DxgiSharedHandle, sizeof(Win32DxgiSharedHandle)),
                    dxgi_shared_handle, luid_low, luid_high, keyed_mutex_sequence},
                   fence_value, damage(dirty)};
} catch (...) {
  return {};
}

std::optional<DmaBufFrame> OsrHandler::export_dma_buf(
    std::uint64_t place_below_revision, std::uint32_t drm_fourcc, std::uint64_t modifier,
    std::span<const Plane> planes, std::span<const Rect> dirty) const noexcept try {
  if (place_below_revision != revision_ || layout_.visible.empty() || !drm_fourcc ||
      planes.empty() || planes.size() > 4) return {};
  DmaBufFrame frame{{}, damage(dirty)};
  const auto info = header(TextureKind::WaylandDmaBufPlane, sizeof(WaylandDmaBufPlane));
  const auto count = static_cast<std::uint32_t>(planes.size());
  for (std::uint32_t i = 0; i < count; ++i) {
    const auto& p = planes[i];
    if (p.fd < 0 || !p.stride) return {};
    frame.planes.push_back({{info, modifier, layout_.frame_generation, drm_fourcc, p.stride,
                             p.offset, -1, i, count}, p.fd});
  }
  return frame;
} catch (...) {
  return {};
}

namespace {
std::mutex channel_mutex;
GpuChannelConfig channel;
bool texture_failed = false;
}  // namespace

void configure_gpu_channel(GpuChannelConfig config) noexcept {
  std::lock_guard lock(channel_mutex);
  channel = config;
  texture_failed = false;
#ifdef _WIN32
  if (config.texture_channel) {
    DWORD mode = PIPE_NOWAIT;
    texture_failed = !SetNamedPipeHandleState(reinterpret_cast<HANDLE>(*config.texture_channel),
                                              &mode, nullptr, nullptr);
  }
#endif
}

GpuChannelConfig current_gpu_channel() noexcept {
  std::lock_guard lock(channel_mutex);
  auto config = channel;
  if (texture_failed) config.software = true;
  return config;
}

std::optional<std::uint64_t> duplicate_dxgi_handle_for_host(
    std::uint64_t source_handle, std::uint32_t host_pid) noexcept {
  if (!source_handle || source_handle == UINT64_MAX) return {};
#ifdef _WIN32
  if (!host_pid) return {};
  HANDLE host = OpenProcess(PROCESS_DUP_HANDLE, FALSE, host_pid);
  if (!host) return {};
  HANDLE duplicated = nullptr;
  const BOOL ok = DuplicateHandle(
      GetCurrentProcess(), reinterpret_cast<HANDLE>(static_cast<std::uintptr_t>(source_handle)),
      host, &duplicated, 0, FALSE, DUPLICATE_SAME_ACCESS);
  CloseHandle(host);
  if (!ok || !duplicated) return {};
  return static_cast<std::uint64_t>(reinterpret_cast<std::uintptr_t>(duplicated));
#else
  (void)host_pid;
  return source_handle;
#endif
}

bool transmit_dxgi_texture(const DxgiFrame& frame) noexcept {
  std::lock_guard lock(channel_mutex);
  if (!channel.texture_channel) return true;
  if (texture_failed) return false;
#ifdef _WIN32
  texture_failed = !write_bounded(*channel.texture_channel,
      {reinterpret_cast<const char*>(&frame.texture), sizeof(frame.texture)},
      PipeClock::now() + std::chrono::milliseconds(16));
  return !texture_failed;
#else
  (void)frame;
  return false;
#endif
}

bool transmit_dmabuf_planes(const DmaBufFrame& frame) noexcept {
  std::lock_guard lock(channel_mutex);
  if (!channel.texture_channel || texture_failed || frame.planes.empty()) return false;
#ifdef __linux__
  const int sock = static_cast<int>(*channel.texture_channel);
  for (const auto& plane : frame.planes) if (plane.ancillary_fd < 0) return false;
  for (const auto& plane : frame.planes) {
    WaylandDmaBufPlane wire = plane.texture;
    wire.fd = -1;
    iovec iov{&wire, sizeof(wire)};
    alignas(cmsghdr) char ctrl[CMSG_SPACE(sizeof(int))]{};
    msghdr msg{};
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    msg.msg_control = ctrl;
    msg.msg_controllen = sizeof(ctrl);
    cmsghdr* cmsg = CMSG_FIRSTHDR(&msg);
    cmsg->cmsg_level = SOL_SOCKET;
    cmsg->cmsg_type = SCM_RIGHTS;
    cmsg->cmsg_len = CMSG_LEN(sizeof(int));
    std::memcpy(CMSG_DATA(cmsg), &plane.ancillary_fd, sizeof(int));
    ssize_t sent = -1;
    do {
      sent = sendmsg(sock, &msg, MSG_NOSIGNAL | MSG_DONTWAIT);
    } while (sent < 0 && errno == EINTR);
    if (sent != static_cast<ssize_t>(sizeof(wire))) {
      texture_failed = true;
      shutdown(sock, SHUT_WR);
      return false;
    }
  }
  return true;
#else
  (void)frame;
  return false;
#endif
}

}  // namespace coop::cef
