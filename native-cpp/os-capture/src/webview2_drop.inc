// Only the trusted main view enters this path. Preserve collection indices
// even for virtual items for which WebView2 cannot provide a local path.
std::wstring with_drop_paths(ICoreWebView2WebMessageReceivedEventArgs* args, PCWSTR json) {
  std::wstring_view request(json);
  if (request.size() > 512 || !request.starts_with(L"{") || !request.ends_with(L"}") ||
      request.find(L"\"resolve-drop-paths\"") == request.npos) return {};
  ComPtr<ICoreWebView2WebMessageReceivedEventArgs2> extended;
  if (FAILED(args->QueryInterface(IID_ICoreWebView2WebMessageReceivedEventArgs2,
          reinterpret_cast<void**>(extended.GetAddressOf()))) || !extended) return {};
  ComPtr<ICoreWebView2ObjectCollectionView> items;
  if (FAILED(extended->get_AdditionalObjects(&items)) || !items) return {};
  UINT32 count = 0;
  if (FAILED(items->get_Count(&count)) || !count || count > 256) return {};
  std::wstring result(request.substr(0, request.size() - 1));
  result += L",\"payload\":[";
  for (UINT32 i = 0; i < count; ++i) {
    ComPtr<IUnknown> object;
    ComPtr<ICoreWebView2File> file;
    TaskString path;
    if (i) result += L',';
    result += L'"';
    if (SUCCEEDED(items->GetValueAtIndex(i, &object)) && object &&
        SUCCEEDED(object->QueryInterface(IID_ICoreWebView2File,
            reinterpret_cast<void**>(file.GetAddressOf()))) && file &&
        SUCCEEDED(file->get_Path(&path.value)) && path.value) {
      for (auto ch : std::wstring_view(path.value)) {
        if (ch < 32 || result.size() >= 1024 * 1024) return {};
        if (ch == L'\\' || ch == L'"') result += L'\\';
        result += ch;
      }
    }
    result += L'"';
  }
  result += L"]}";
  return result;
}
