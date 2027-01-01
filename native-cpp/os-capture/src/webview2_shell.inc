// Settings, accelerator routing, and context menu filtering for the workbench.
bool is_devtools_accelerator(UINT key, COREWEBVIEW2_KEY_EVENT_KIND kind,
                             const COREWEBVIEW2_PHYSICAL_KEY_STATUS& status,
                             bool ctrl, bool shift, bool alt) noexcept {
  if (kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN || status.WasKeyDown) return false;
  if (key == VK_F12) return !ctrl && !shift && !alt;
  return key == 'I' && ctrl && shift && !alt;
}

bool keep_menu_item(COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND kind, std::wstring_view name,
                    bool editable, bool selection, bool has_link, bool is_image) noexcept {
  if (kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR) return true;
  if (kind != COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND) return false;
  if (editable && (name == L"spellCheck" || name == L"spellcheckSuggestion" ||
                   name == L"spellCheckSuggestion" || name == L"addToDictionary" ||
                   name == L"noSpellingSuggestions" || name == L"undo" || name == L"redo" ||
                   name == L"cut" || name == L"copy" || name == L"paste" ||
                   name == L"pasteAndMatchStyle" || name == L"pasteAsPlainText" ||
                   name == L"selectAll")) return true;
  if (selection && (name == L"copy" || name == L"selectAll")) return true;
  if (has_link && name == L"copyLinkLocation") return true;
  if (is_image && name == L"copyImage") return true;
  return false;
}

HRESULT filter_menu(ICoreWebView2ContextMenuRequestedEventArgs* args) {
  ComPtr<ICoreWebView2ContextMenuTarget> target;
  ComPtr<ICoreWebView2ContextMenuItemCollection> items;
  COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND target_kind = COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_PAGE;
  BOOL editable{}, selection{}, has_link{};
  UINT32 count{};
  if (!args || FAILED(args->get_ContextMenuTarget(&target)) || !target ||
      FAILED(target->get_Kind(&target_kind)) || FAILED(target->get_IsEditable(&editable)) ||
      FAILED(target->get_HasSelection(&selection)) || FAILED(target->get_HasLinkUri(&has_link)))
    return args ? args->put_Handled(TRUE) : E_POINTER;
  const bool is_image = target_kind == COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_IMAGE;
  if ((!editable && !selection && !has_link && !is_image) ||
      FAILED(args->get_MenuItems(&items)) || !items || FAILED(items->get_Count(&count)))
    return args->put_Handled(TRUE);
  for (UINT32 i = count; i > 0;) {
    --i;
    ComPtr<ICoreWebView2ContextMenuItem> item;
    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND;
    TaskString text;
    const bool valid = SUCCEEDED(items->GetValueAtIndex(i, &item)) && item &&
                       SUCCEEDED(item->get_Kind(&kind)) &&
                       (kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR ||
                        (SUCCEEDED(item->get_Name(&text.value)) && text.value));
    const std::wstring_view name = text.value ? std::wstring_view(text.value) : std::wstring_view{};
    if (!valid || !keep_menu_item(kind, name, editable != FALSE, selection != FALSE,
                                  has_link != FALSE, is_image)) {
      if (FAILED(items->RemoveValueAtIndex(i))) return args->put_Handled(TRUE);
    }
  }
  if (FAILED(items->get_Count(&count))) return args->put_Handled(TRUE);
  bool any = false, seen_after = false, next_is_sep = false;
  for (UINT32 i = count; i > 0;) {
    --i;
    ComPtr<ICoreWebView2ContextMenuItem> item;
    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND;
    if (FAILED(items->GetValueAtIndex(i, &item)) || !item || FAILED(item->get_Kind(&kind)))
      return args->put_Handled(TRUE);
    if (kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR) {
      if (!seen_after || next_is_sep) {
        if (FAILED(items->RemoveValueAtIndex(i))) return args->put_Handled(TRUE);
      } else {
        next_is_sep = true;
      }
    } else {
      seen_after = true;
      next_is_sep = false;
      any = true;
    }
  }
  if (any && SUCCEEDED(items->get_Count(&count)) && count > 0) {
    ComPtr<ICoreWebView2ContextMenuItem> first;
    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND;
    if (SUCCEEDED(items->GetValueAtIndex(0, &first)) && first &&
        SUCCEEDED(first->get_Kind(&kind)) &&
        kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR) {
      if (FAILED(items->RemoveValueAtIndex(0))) return args->put_Handled(TRUE);
    }
  }
  return any ? S_OK : args->put_Handled(TRUE);
}

HRESULT configure_shell_settings(ICoreWebView2Settings* settings, bool& drag) {
  drag = false;
  if (!settings) return E_POINTER;
  HRESULT hr = settings->put_IsStatusBarEnabled(FALSE);
  if (SUCCEEDED(hr)) hr = settings->put_IsZoomControlEnabled(FALSE);
  if (FAILED(hr)) return hr;
  // Query each versioned settings interface independently; tolerate E_NOINTERFACE.
  if (ComPtr<ICoreWebView2Settings3> s3;
      SUCCEEDED(settings->QueryInterface(IID_ICoreWebView2Settings3,
          reinterpret_cast<void**>(s3.GetAddressOf()))) && s3) {
    hr = s3->put_AreBrowserAcceleratorKeysEnabled(FALSE);
    if (FAILED(hr) && hr != E_NOTIMPL) return hr;
  } else {
    OutputDebugStringW(L"WebView2 Settings3 unavailable; browser accelerators remain active\n");
  }
  if (ComPtr<ICoreWebView2Settings4> s4;
      SUCCEEDED(settings->QueryInterface(IID_ICoreWebView2Settings4,
          reinterpret_cast<void**>(s4.GetAddressOf()))) && s4) {
    hr = s4->put_IsGeneralAutofillEnabled(FALSE);
    if (SUCCEEDED(hr)) hr = s4->put_IsPasswordAutosaveEnabled(FALSE);
    if (FAILED(hr) && hr != E_NOTIMPL) return hr;
  }
  if (ComPtr<ICoreWebView2Settings5> s5;
      SUCCEEDED(settings->QueryInterface(IID_ICoreWebView2Settings5,
          reinterpret_cast<void**>(s5.GetAddressOf()))) && s5) {
    hr = s5->put_IsPinchZoomEnabled(FALSE);
    if (FAILED(hr) && hr != E_NOTIMPL) return hr;
  }
  if (ComPtr<ICoreWebView2Settings6> s6;
      SUCCEEDED(settings->QueryInterface(IID_ICoreWebView2Settings6,
          reinterpret_cast<void**>(s6.GetAddressOf()))) && s6) {
    hr = s6->put_IsSwipeNavigationEnabled(FALSE);
    if (FAILED(hr) && hr != E_NOTIMPL) return hr;
  }
  ComPtr<ICoreWebView2Settings9> s9;
  drag = SUCCEEDED(settings->QueryInterface(IID_ICoreWebView2Settings9,
      reinterpret_cast<void**>(s9.GetAddressOf()))) && s9 &&
      SUCCEEDED(s9->put_IsNonClientRegionSupportEnabled(TRUE));
  return S_OK;
}

HRESULT configure_devtools(const Owner& owner, ICoreWebView2Controller* controller,
                           ICoreWebView2Settings* settings) {
  // WebView2 settings do not prevent a host from calling OpenDevToolsWindow.
  if (owner->offline_rescue) return settings->put_AreDevToolsEnabled(FALSE);
  auto current = current_view(owner);
  auto keys = callback<ICoreWebView2AcceleratorKeyPressedEventHandler,
      IID_ICoreWebView2AcceleratorKeyPressedEventHandler, ICoreWebView2Controller*,
      ICoreWebView2AcceleratorKeyPressedEventArgs*>(
      [current](auto* sender, auto* args) -> HRESULT {
        if (!current()) return S_OK;
        UINT key{};
        COREWEBVIEW2_KEY_EVENT_KIND kind{};
        COREWEBVIEW2_PHYSICAL_KEY_STATUS status{};
        if (!sender || !args || FAILED(args->get_VirtualKey(&key)) ||
            FAILED(args->get_KeyEventKind(&kind)) ||
            FAILED(args->get_PhysicalKeyStatus(&status)))
          return S_OK;
        const bool ctrl = GetKeyState(VK_CONTROL) < 0;
        const bool shift = GetKeyState(VK_SHIFT) < 0;
        const bool alt = GetKeyState(VK_MENU) < 0;
        if (!is_devtools_accelerator(key, kind, status, ctrl, shift, alt)) return S_OK;
        ComPtr<ICoreWebView2> page;
        args->put_Handled(TRUE);
        return SUCCEEDED(sender->get_CoreWebView2(&page)) && page
                   ? page->OpenDevToolsWindow()
                   : E_FAIL;
      });
  const auto hr = controller->add_AcceleratorKeyPressed(keys.Get(), &owner->accelerator_token);
  owner->accelerator_registered = SUCCEEDED(hr);
  return hr;
}

HRESULT configure_shell(const Owner& owner, ICoreWebView2* view,
                        ICoreWebView2Controller* controller,
                        ICoreWebView2Settings* settings, bool& drag) {
  HRESULT hr = configure_shell_settings(settings, drag);
  if (SUCCEEDED(hr)) hr = configure_devtools(owner, controller, settings);
  if (FAILED(hr)) return hr;
  auto current = current_view(owner);
  ComPtr<ICoreWebView2_11> menus;
  if (FAILED(view->QueryInterface(IID_ICoreWebView2_11,
          reinterpret_cast<void**>(menus.GetAddressOf()))) || !menus)
    return settings->put_AreDefaultContextMenusEnabled(FALSE);
  auto menu = callback<ICoreWebView2ContextMenuRequestedEventHandler,
      IID_ICoreWebView2ContextMenuRequestedEventHandler, ICoreWebView2*,
      ICoreWebView2ContextMenuRequestedEventArgs*>(
      [current](auto*, auto* args) { return current() ? filter_menu(args) : S_OK; });
  hr = menus->add_ContextMenuRequested(menu.Get(), &owner->context_menu_token);
  if (FAILED(hr)) return hr;
  owner->context_menu_registered = true;
  return S_OK;
}
