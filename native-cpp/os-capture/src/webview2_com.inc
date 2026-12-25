// Win32 COM callback helpers and interface IIDs for WebView2.
// MinGW's MIDL_INTERFACE does not emit __uuidof metadata.
constexpr GUID env_id{0x4e8a3389,0xc9d8,0x4bd2,{0xb6,0xb5,0x12,0x4f,0xee,0x6c,0xc1,0x4d}};
constexpr GUID ctrl_id{0x6c4819f3,0xc9b7,0x4260,{0x81,0x27,0xc9,0xf5,0xbd,0xe7,0xf6,0x8c}};
constexpr GUID script_id{0xb99369f3,0x9b11,0x47b5,{0xbc,0x6f,0x8e,0x78,0x95,0xfc,0xea,0x17}};
constexpr GUID resource_id{0xab00b74c,0x15f1,0x4646,{0x80,0xe8,0xe7,0x63,0x41,0xd2,0x5d,0x71}};
constexpr GUID message_id{0x57213f19,0x00e6,0x49fa,{0x8e,0x07,0x89,0x8e,0xa0,0x1e,0xcb,0xd2}};
constexpr GUID failed_id{0x79e0aea4,0x990b,0x42d9,{0xaa,0x1d,0x0f,0xcc,0x2e,0x5b,0xc7,0xf1}};
constexpr GUID permission_id{0x15e1c6a3,0xc72a,0x4df3,{0x91,0xd7,0xd0,0x97,0xfb,0xec,0x6b,0xfd}};

template<class Interface, const GUID& id, class A, class B, class Fn>
struct Callback final : Interface {
  std::atomic<ULONG> refs{1};
  Fn invoke;
  explicit Callback(Fn fn) : invoke(std::move(fn)) {}
  ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
  ULONG STDMETHODCALLTYPE Release() override {
    auto n = --refs;
    if (!n) delete this;
    return n;
  }
  HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** out) override {
    if (!out) return E_POINTER;
    *out = nullptr;
    if (iid != IID_IUnknown && iid != id) return E_NOINTERFACE;
    *out = static_cast<Interface*>(this);
    AddRef();
    return S_OK;
  }
  HRESULT STDMETHODCALLTYPE Invoke(A first, B second) override {
    try { return invoke(first, second); } catch (...) { return E_FAIL; }
  }
};

template<class Interface, const GUID& id, class A, class B, class Fn>
ComPtr<Interface> callback(Fn fn) {
  ComPtr<Interface> ptr;
  ptr.Attach(new Callback<Interface, id, A, B, Fn>(std::move(fn)));
  return ptr;
}
// Only the wait owns COM results. A late callback cannot retain an interface
// after timeout, WM_QUIT or apartment teardown.
template<class Handler, const GUID& id, class Value, class Start>
HRESULT complete(ComPtr<Value>& value, Start start) {
  struct Result { HRESULT status = E_PENDING; ComPtr<Value> object; };
  auto result = std::make_shared<Result>();
  auto done = callback<Handler, id, HRESULT, Value*>(
      [weak = std::weak_ptr(result)](HRESULT hr, Value* object) {
    auto pending = weak.lock();
    if (!pending) {
      if constexpr (std::is_same_v<Value, ICoreWebView2Controller>) {
        if (object) object->Close();
      }
      return E_ABORT;
    }
    pending->object = object;
    pending->status = FAILED(hr) || object ? hr : E_POINTER;
    return S_OK;
  });
  auto hr = start(done.Get());
  if (FAILED(hr)) return hr;
  const auto limit = GetTickCount64() + 10000;
  while (result->status == E_PENDING) {
    auto now = GetTickCount64();
    if (now >= limit) return HRESULT_FROM_WIN32(ERROR_TIMEOUT);
    auto wait = MsgWaitForMultipleObjectsEx(0, nullptr, static_cast<DWORD>(limit - now),
                                             QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    if (wait == WAIT_FAILED) return HRESULT_FROM_WIN32(GetLastError());
    MSG msg{};
    if (PeekMessageW(&msg, nullptr, 0, 0, PM_REMOVE)) {
      if (msg.message == WM_QUIT) {
        PostQuitMessage(static_cast<int>(msg.wParam));
        return E_ABORT;
      }
      TranslateMessage(&msg);
      DispatchMessageW(&msg);
    }
  }
  if (SUCCEEDED(result->status)) value = std::move(result->object);
  return result->status;
}

// Pin IPC and grants to the app origin selected by the native caller, including
// its gateway port. WebView2 normalizes an explicit default port away.
