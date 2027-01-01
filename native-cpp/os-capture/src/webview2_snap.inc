// Let the same-thread WebView host step aside only for the Win11 Snap hit.
// The top-level subclass owns DPI, zoom, resize borders and system commands.
LRESULT CALLBACK snap_proc(HWND child, UINT msg, WPARAM wp, LPARAM lp,
                           UINT_PTR id, DWORD_PTR data) noexcept try {
  auto root = reinterpret_cast<HWND>(data);
  if (msg == WM_NCDESTROY) RemoveWindowSubclass(child, snap_proc, id);
  if (msg == WM_NCHITTEST && GetAncestor(child, GA_ROOT) == root &&
      (GetWindowLongPtrW(root, GWL_STYLE) & WS_CAPTION) == WS_CAPTION &&
      SendMessageW(root, WM_NCHITTEST, wp, lp) == HTMAXBUTTON)
    return HTTRANSPARENT;
  return DefSubclassProc(child, msg, wp, lp);
} catch (...) { return DefSubclassProc(child, msg, wp, lp); }

BOOL CALLBACK attach_snap(HWND child, LPARAM data) noexcept try {
  auto root = reinterpret_cast<HWND>(data);
  if (GetWindowThreadProcessId(child, nullptr) != GetCurrentThreadId()) return TRUE;
  auto top = child;
  while (auto parent = GetParent(top)) {
    if (parent == root) break;
    top = parent;
  }
  wchar_t name[64]{};
  if (GetClassNameW(top, name, 64) && std::wstring_view(name) != L"CoopBrowserSurface")
    SetWindowSubclass(child, snap_proc, 1, static_cast<DWORD_PTR>(data));
  return TRUE;
} catch (...) { return FALSE; }
