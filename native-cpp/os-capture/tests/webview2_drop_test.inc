struct DropArgs final : ICoreWebView2WebMessageReceivedEventArgs2,
                        ICoreWebView2ObjectCollectionView, ICoreWebView2File {
  UINT32 count = 2;
  ULONG refs = 1;
  HRESULT STDMETHODCALLTYPE QueryInterface(REFIID id, void** out) noexcept override try {
    if (!out) return E_POINTER;
    if (id == IID_ICoreWebView2WebMessageReceivedEventArgs2 || id == IID_IUnknown)
      *out = static_cast<ICoreWebView2WebMessageReceivedEventArgs2*>(this);
    else if (id == IID_ICoreWebView2File)
      *out = static_cast<ICoreWebView2File*>(this);
    else return E_NOINTERFACE;
    AddRef();
    return S_OK;
  } catch (...) { return E_FAIL; }
  ULONG STDMETHODCALLTYPE AddRef() noexcept override try { return ++refs; } catch (...) { return 0; }
  ULONG STDMETHODCALLTYPE Release() noexcept override try { return --refs; } catch (...) { return 0; }
  HRESULT STDMETHODCALLTYPE get_Source(LPWSTR*) noexcept override try {
    return E_NOTIMPL;
  } catch (...) { return E_FAIL; }
  HRESULT STDMETHODCALLTYPE get_WebMessageAsJson(LPWSTR*) noexcept override try {
    return E_NOTIMPL;
  } catch (...) { return E_FAIL; }
  HRESULT STDMETHODCALLTYPE TryGetWebMessageAsString(LPWSTR*) noexcept override try {
    return E_NOTIMPL;
  } catch (...) { return E_FAIL; }
  HRESULT STDMETHODCALLTYPE get_AdditionalObjects(ICoreWebView2ObjectCollectionView** out)
      noexcept override try {
    *out = this;
    AddRef();
    return S_OK;
  } catch (...) { return E_FAIL; }
  HRESULT STDMETHODCALLTYPE get_Count(UINT32* out) noexcept override try {
    *out = count;
    return S_OK;
  } catch (...) { return E_FAIL; }
  HRESULT STDMETHODCALLTYPE GetValueAtIndex(UINT32 index, IUnknown** out) noexcept override try {
    if (index != 0) return E_FAIL;
    *out = static_cast<ICoreWebView2File*>(this);
    AddRef();
    return S_OK;
  } catch (...) { return E_FAIL; }
  HRESULT STDMETHODCALLTYPE get_Path(LPWSTR* out) noexcept override try {
    constexpr wchar_t path[] = LR"(F:\work space\folder)";
    *out = static_cast<LPWSTR>(CoTaskMemAlloc(sizeof path));
    if (!*out) return E_OUTOFMEMORY;
    memcpy(*out, path, sizeof path);
    return S_OK;
  } catch (...) { return E_FAIL; }
};

void drop_objects() {
  DropArgs args;
  constexpr auto request = LR"({"kind":"resolve-drop-paths","id":2})";
  CHECK(with_drop_paths(&args, request) ==
        LR"({"kind":"resolve-drop-paths","id":2,"payload":["F:\\work space\\folder",""]})");
  CHECK(args.refs == 1);
  args.count = 257;
  CHECK(with_drop_paths(&args, request).empty() && args.refs == 1);
  CHECK(with_drop_paths(&args, LR"({"kind":"invoke"})").empty());
}
