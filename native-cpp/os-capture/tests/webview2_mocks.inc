// Deterministic in-process COM mocks for configure_shell, filter_menu, and close_controller.
#include <vector>

namespace mocks {

struct MenuItem final : ICoreWebView2ContextMenuItem {
  std::atomic<ULONG> refs{1};
  COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND kind;
  std::wstring name;
  MenuItem(COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND k, std::wstring n) : kind(k), name(std::move(n)) {}
  HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** out) override {
    if (!out) return E_POINTER;
    if (iid == IID_IUnknown || iid == IID_ICoreWebView2ContextMenuItem) {
      *out = this; AddRef(); return S_OK;
    }
    *out = nullptr; return E_NOINTERFACE;
  }
  ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
  ULONG STDMETHODCALLTYPE Release() override { auto n = --refs; if (!n) delete this; return n; }
  HRESULT STDMETHODCALLTYPE get_Name(LPWSTR* v) override {
    if (!v) return E_POINTER;
    *v = static_cast<LPWSTR>(CoTaskMemAlloc((name.size() + 1) * sizeof(wchar_t)));
    if (!*v) return E_OUTOFMEMORY;
    std::memcpy(*v, name.c_str(), (name.size() + 1) * sizeof(wchar_t));
    return S_OK;
  }
  HRESULT STDMETHODCALLTYPE get_Label(LPWSTR*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE get_CommandId(INT32*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE get_ShortcutKeyDescription(LPWSTR*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE get_Icon(IStream**) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE get_Kind(COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND* v) override {
    *v = kind; return S_OK;
  }
  HRESULT STDMETHODCALLTYPE put_IsEnabled(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_IsEnabled(BOOL* v) override { *v = TRUE; return S_OK; }
  HRESULT STDMETHODCALLTYPE put_IsChecked(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_IsChecked(BOOL* v) override { *v = FALSE; return S_OK; }
  HRESULT STDMETHODCALLTYPE get_Children(ICoreWebView2ContextMenuItemCollection**) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE add_CustomItemSelected(ICoreWebView2CustomItemSelectedEventHandler*, EventRegistrationToken*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE remove_CustomItemSelected(EventRegistrationToken) override { return E_NOTIMPL; }
};

struct MenuItems final : ICoreWebView2ContextMenuItemCollection {
  std::atomic<ULONG> refs{1};
  std::vector<ComPtr<MenuItem>> list;
  HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** out) override {
    if (!out) return E_POINTER;
    if (iid == IID_IUnknown || iid == IID_ICoreWebView2ContextMenuItemCollection) {
      *out = this; AddRef(); return S_OK;
    }
    *out = nullptr; return E_NOINTERFACE;
  }
  ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
  ULONG STDMETHODCALLTYPE Release() override { auto n = --refs; if (!n) delete this; return n; }
  HRESULT STDMETHODCALLTYPE get_Count(UINT32* v) override { *v = static_cast<UINT32>(list.size()); return S_OK; }
  HRESULT STDMETHODCALLTYPE GetValueAtIndex(UINT32 idx, ICoreWebView2ContextMenuItem** v) override {
    if (idx >= list.size()) return E_INVALIDARG;
    *v = list[idx].Get(); (*v)->AddRef(); return S_OK;
  }
  HRESULT STDMETHODCALLTYPE RemoveValueAtIndex(UINT32 idx) override {
    if (idx >= list.size()) return E_INVALIDARG;
    list.erase(list.begin() + idx); return S_OK;
  }
  HRESULT STDMETHODCALLTYPE InsertValueAtIndex(UINT32, ICoreWebView2ContextMenuItem*) override { return E_NOTIMPL; }
};

struct MenuTarget final : ICoreWebView2ContextMenuTarget {
  std::atomic<ULONG> refs{1};
  COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND kind = COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_PAGE;
  BOOL editable = FALSE, selection = FALSE, has_link = FALSE;
  HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** out) override {
    if (!out) return E_POINTER;
    if (iid == IID_IUnknown || iid == IID_ICoreWebView2ContextMenuTarget) {
      *out = this; AddRef(); return S_OK;
    }
    *out = nullptr; return E_NOINTERFACE;
  }
  ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
  ULONG STDMETHODCALLTYPE Release() override { auto n = --refs; if (!n) delete this; return n; }
  HRESULT STDMETHODCALLTYPE get_Kind(COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND* v) override { *v = kind; return S_OK; }
  HRESULT STDMETHODCALLTYPE get_IsEditable(BOOL* v) override { *v = editable; return S_OK; }
  HRESULT STDMETHODCALLTYPE get_IsRequestedForMainFrame(BOOL* v) override { *v = TRUE; return S_OK; }
  HRESULT STDMETHODCALLTYPE get_PageUri(LPWSTR*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE get_FrameUri(LPWSTR*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE get_HasLinkUri(BOOL* v) override { *v = has_link; return S_OK; }
  HRESULT STDMETHODCALLTYPE get_LinkUri(LPWSTR*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE get_HasLinkText(BOOL* v) override { *v = FALSE; return S_OK; }
  HRESULT STDMETHODCALLTYPE get_LinkText(LPWSTR*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE get_HasSourceUri(BOOL* v) override { *v = FALSE; return S_OK; }
  HRESULT STDMETHODCALLTYPE get_SourceUri(LPWSTR*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE get_HasSelection(BOOL* v) override { *v = selection; return S_OK; }
  HRESULT STDMETHODCALLTYPE get_SelectionText(LPWSTR*) override { return E_NOTIMPL; }
};

struct MenuArgs final : ICoreWebView2ContextMenuRequestedEventArgs {
  std::atomic<ULONG> refs{1};
  ComPtr<MenuTarget> target;
  ComPtr<MenuItems> items;
  BOOL handled = FALSE;
  HRESULT STDMETHODCALLTYPE QueryInterface(REFIID, void**) override { return E_NOINTERFACE; }
  ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
  ULONG STDMETHODCALLTYPE Release() override { auto n = --refs; if (!n) delete this; return n; }
  HRESULT STDMETHODCALLTYPE get_MenuItems(ICoreWebView2ContextMenuItemCollection** v) override {
    *v = items.Get(); (*v)->AddRef(); return S_OK;
  }
  HRESULT STDMETHODCALLTYPE get_ContextMenuTarget(ICoreWebView2ContextMenuTarget** v) override {
    *v = target.Get(); (*v)->AddRef(); return S_OK;
  }
  HRESULT STDMETHODCALLTYPE get_Location(POINT* v) override { *v = {}; return S_OK; }
  HRESULT STDMETHODCALLTYPE put_SelectedCommandId(INT32) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_SelectedCommandId(INT32* v) override { *v = -1; return S_OK; }
  HRESULT STDMETHODCALLTYPE put_Handled(BOOL v) override { handled = v; return S_OK; }
  HRESULT STDMETHODCALLTYPE get_Handled(BOOL* v) override { *v = handled; return S_OK; }
  HRESULT STDMETHODCALLTYPE GetDeferral(ICoreWebView2Deferral**) override { return E_NOTIMPL; }
};

}  // namespace mocks

namespace mocks {

struct PartialSettings final : ICoreWebView2Settings9 {
  std::atomic<ULONG> refs{1};
  bool allow_s3 = true, allow_s6 = false, allow_s9 = false;
  bool accel_disabled = false, autofill_disabled = false, pinch_disabled = false;
  bool swipe_disabled = false, nonclient_enabled = false;
  HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** out) override {
    if (!out) return E_POINTER;
    *out = nullptr;
    if (iid == IID_IUnknown || iid == IID_ICoreWebView2Settings ||
        iid == IID_ICoreWebView2Settings2 || (allow_s3 && iid == IID_ICoreWebView2Settings3) ||
        iid == IID_ICoreWebView2Settings4 || iid == IID_ICoreWebView2Settings5 ||
        (allow_s6 && iid == IID_ICoreWebView2Settings6) ||
        (allow_s9 && iid == IID_ICoreWebView2Settings9)) {
      *out = this; AddRef(); return S_OK;
    }
    return E_NOINTERFACE;
  }
  ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
  ULONG STDMETHODCALLTYPE Release() override { auto n = --refs; if (!n) delete this; return n; }
  HRESULT STDMETHODCALLTYPE get_IsScriptEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_IsScriptEnabled(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_IsWebMessageEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_IsWebMessageEnabled(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_AreDefaultScriptDialogsEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_AreDefaultScriptDialogsEnabled(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_IsStatusBarEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_IsStatusBarEnabled(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_AreDevToolsEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_AreDevToolsEnabled(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_AreDefaultContextMenusEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_AreDefaultContextMenusEnabled(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_AreHostObjectsAllowed(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_AreHostObjectsAllowed(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_IsZoomControlEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_IsZoomControlEnabled(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_IsBuiltInErrorPageEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_IsBuiltInErrorPageEnabled(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_UserAgent(LPWSTR*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_UserAgent(LPCWSTR) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_AreBrowserAcceleratorKeysEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_AreBrowserAcceleratorKeysEnabled(BOOL v) override {
    accel_disabled = (v == FALSE); return S_OK;
  }
  HRESULT STDMETHODCALLTYPE get_IsPasswordAutosaveEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_IsPasswordAutosaveEnabled(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_IsGeneralAutofillEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_IsGeneralAutofillEnabled(BOOL v) override {
    autofill_disabled = (v == FALSE); return S_OK;
  }
  HRESULT STDMETHODCALLTYPE get_IsPinchZoomEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_IsPinchZoomEnabled(BOOL v) override {
    pinch_disabled = (v == FALSE); return S_OK;
  }
  HRESULT STDMETHODCALLTYPE get_IsSwipeNavigationEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_IsSwipeNavigationEnabled(BOOL v) override {
    swipe_disabled = (v == FALSE); return S_OK;
  }
  HRESULT STDMETHODCALLTYPE get_HiddenPdfToolbarItems(COREWEBVIEW2_PDF_TOOLBAR_ITEMS*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_HiddenPdfToolbarItems(COREWEBVIEW2_PDF_TOOLBAR_ITEMS) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_IsReputationCheckingRequired(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_IsReputationCheckingRequired(BOOL) override { return S_OK; }
  HRESULT STDMETHODCALLTYPE get_IsNonClientRegionSupportEnabled(BOOL*) override { return E_NOTIMPL; }
  HRESULT STDMETHODCALLTYPE put_IsNonClientRegionSupportEnabled(BOOL v) override {
    nonclient_enabled = (v != FALSE); return S_OK;
  }
};

template <class CheckFn>
void test_shell_and_menu(CheckFn check) {
  // 1) Independent optional Settings3/4/5/6/9 degradation (missing Settings6 & Settings9).
  ComPtr<PartialSettings> partial;
  partial.Attach(new PartialSettings());
  bool drag = true;
  check(SUCCEEDED(configure_shell_settings(partial.Get(), drag)));
  check(!drag && partial->accel_disabled && partial->autofill_disabled &&
        partial->pinch_disabled && !partial->swipe_disabled && !partial->nonclient_enabled);
  partial->allow_s6 = true;
  partial->allow_s9 = true;
  check(SUCCEEDED(configure_shell_settings(partial.Get(), drag)));
  check(drag && partial->swipe_disabled && partial->nonclient_enabled);

  // 2) Accelerator routing: F12 (no mods), Ctrl+Shift+I (!Alt), WasKeyDown == 0.
  COREWEBVIEW2_PHYSICAL_KEY_STATUS fresh{}, held{};
  held.WasKeyDown = TRUE;
  check(is_devtools_accelerator(VK_F12, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, fresh, false, false, false));
  check(!is_devtools_accelerator(VK_F12, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, held, false, false, false));
  check(!is_devtools_accelerator(VK_F12, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, fresh, true, false, false));
  check(!is_devtools_accelerator(VK_F12, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, fresh, false, true, false));
  check(!is_devtools_accelerator(VK_F12, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, fresh, false, false, true));
  check(is_devtools_accelerator('I', COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, fresh, true, true, false));
  check(!is_devtools_accelerator('I', COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, fresh, true, true, true));
  for (UINT k : {UINT('P'), UINT('F'), UINT('R'), UINT('G'), UINT('U'), UINT(VK_F3), UINT(VK_F5), UINT(VK_F7)}) {
    check(!is_devtools_accelerator(k, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, fresh, true, false, false));
    check(!is_devtools_accelerator(k, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, fresh, false, false, false));
  }

  // 3) Context menu filter: blank area blocked; editable keeps spellcheck+edit+clean separators; link/image/selection.
  auto make_args = [](bool editable, bool selection, bool link, bool image,
                      std::initializer_list<std::pair<COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND, const wchar_t*>> raw) {
    ComPtr<MenuArgs> a;
    a.Attach(new MenuArgs());
    a->target.Attach(new MenuTarget());
    a->items.Attach(new MenuItems());
    a->target->editable = editable;
    a->target->selection = selection;
    a->target->has_link = link;
    a->target->kind = image ? COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_IMAGE : COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_PAGE;
    for (auto [k, n] : raw) {
      ComPtr<MenuItem> item;
      item.Attach(new MenuItem(k, n));
      a->items->list.push_back(item);
    }
    return a;
  };
  constexpr auto CMD = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND;
  constexpr auto SEP = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR;
  auto blank = make_args(false, false, false, false, {{CMD, L"reload"}, {CMD, L"inspect"}});
  check(SUCCEEDED(filter_menu(blank.Get())) && blank->handled == TRUE);

  auto edit = make_args(true, true, false, false, {
      {SEP, L""}, {CMD, L"spellCheck"}, {SEP, L""}, {SEP, L""}, {CMD, L"undo"},
      {CMD, L"inspect"}, {CMD, L"cut"}, {CMD, L"copy"}, {SEP, L""}, {CMD, L"paste"},
      {CMD, L"pasteAsPlainText"}, {CMD, L"reload"}, {SEP, L""}});
  check(SUCCEEDED(filter_menu(edit.Get())) && edit->handled == FALSE);
  check(edit->items->list.size() == 8);
  check(edit->items->list[0]->name == L"spellCheck" && edit->items->list[1]->kind == SEP &&
        edit->items->list[2]->name == L"undo" && edit->items->list[5]->kind == SEP &&
        edit->items->list[7]->name == L"pasteAsPlainText");

  auto link = make_args(false, false, true, false, {{CMD, L"openLinkInNewWindow"}, {CMD, L"copyLinkLocation"}});
  check(SUCCEEDED(filter_menu(link.Get())) && link->handled == FALSE &&
        link->items->list.size() == 1 && link->items->list[0]->name == L"copyLinkLocation");

  auto img = make_args(false, false, false, true, {{CMD, L"saveImageAs"}, {CMD, L"copyImage"}});
  check(SUCCEEDED(filter_menu(img.Get())) && img->handled == FALSE &&
        img->items->list.size() == 1 && img->items->list[0]->name == L"copyImage");

  auto sel = make_args(false, true, false, false, {{CMD, L"copy"}, {CMD, L"selectAll"}, {CMD, L"paste"}});
  check(SUCCEEDED(filter_menu(sel.Get())) && sel->handled == FALSE && sel->items->list.size() == 2);
}

}  // namespace mocks
