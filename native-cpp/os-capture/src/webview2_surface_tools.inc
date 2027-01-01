namespace {
using SurfaceReply = void (*)(uint64_t, PCWSTR, size_t);

struct SurfaceCall {
  uint64_t token;
  SurfaceReply reply;
  SurfaceCall(uint64_t key, SurfaceReply cb) noexcept : token(key), reply(cb) {}
  void finish(PCWSTR value) noexcept try {
    if (auto cb = std::exchange(reply, nullptr)) {
      const size_t len = value ? wcsnlen(value, 32 * 1024 * 1024) : 0;
      cb(token, value, len);
    }
  } catch (...) { OutputDebugStringW(L"Surface callback failed"); }
  ~SurfaceCall() noexcept { finish(nullptr); }
};
}

extern "C" int coop_surface_cdp(PCWSTR id, PCWSTR method, PCWSTR params,
                               uint64_t token, SurfaceReply reply) noexcept try {
  if (!id || !method || !params || !reply) return E_POINTER;
  const auto it = surfaces::slots.find(id);
  if (it == surfaces::slots.end()) return E_INVALIDARG;
  auto slot = it->second;
  auto page = slot->view;
  if (slot->closed || !page) return E_PENDING;
  auto call = std::make_shared<SurfaceCall>(token, reply);
  auto done = callback<ICoreWebView2CallDevToolsProtocolMethodCompletedHandler,
      IID_ICoreWebView2CallDevToolsProtocolMethodCompletedHandler, HRESULT, LPCWSTR>(
      [weak = slot->weak_from_this(), call](HRESULT status, PCWSTR result) {
        auto active = weak.lock();
        call->finish(active && !active->closed && SUCCEEDED(status) ? result : nullptr);
        return S_OK;
      });
  return page->CallDevToolsProtocolMethod(method, params, done.Get());
} catch (...) { return E_FAIL; }

extern "C" int coop_surface_mute(PCWSTR id, int muted) noexcept try {
  if (!id) return E_POINTER;
  const auto it = surfaces::slots.find(id);
  if (it == surfaces::slots.end()) return E_INVALIDARG;
  auto slot = it->second;
  auto page = slot->view;
  if (!page) return E_PENDING;
  ComPtr<ICoreWebView2_8> audio;
  auto hr = page->QueryInterface(IID_ICoreWebView2_8,
      reinterpret_cast<void**>(audio.GetAddressOf()));
  if (FAILED(hr) || !audio || slot->closed) return FAILED(hr) ? hr : E_ABORT;
  hr = audio->put_IsMuted(muted != 0);
  if (SUCCEEDED(hr) && !slot->closed) slot->report(0);
  return hr;
} catch (...) { return E_FAIL; }
