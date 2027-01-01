#pragma once

#include "cef_sidecar_protocol.h"
#include "json.h"

#include <cmath>
#include <functional>
#include <memory>

namespace coop::cef {

inline double zoom_factor(const Json& params) {
  const double value = params.number("zoomFactor");
  if (!std::isfinite(value) || value < 0.25 || value > 5.0) throw InvalidParams{};
  return value;
}

// Until the entire pipe record is written, destruction rolls back the export.
struct FrameTransfer {
  virtual ~FrameTransfer() = default;
  virtual void commit() noexcept = 0;
};
using PendingFrame = std::unique_ptr<FrameTransfer>;

Json::Object surface_metadata(const OsrHandler& osr, std::span<const Rect> dirty,
                              std::string_view kind);
Json::Object surface_metadata(const DxgiFrame& frame);
Json::Object surface_metadata(const DmaBufFrame& frame);

#ifdef COOP_WITH_CEF
class SdkBrowser {
 public:
  using Notify = std::function<bool(Json::Object, PendingFrame)>;
  static std::unique_ptr<SdkBrowser> create(const std::string& url, const OsrHandler& osr,
                                             Notify notify);
  virtual ~SdkBrowser() = default;
  virtual void refresh(const OsrHandler& osr, const std::string& session) = 0;
  virtual bool command(const std::string& method, const Json& params,
                       const std::string& session, const Json& id) = 0;
};
#endif

}  // namespace coop::cef
