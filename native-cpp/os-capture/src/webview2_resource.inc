struct ResourceReply {
  bool head = false;
  ComPtr<IStream> stream;
  std::wstring headers;
  PCWSTR reason = nullptr;
  uint16_t status = 0;

  static bool emit(void* ctx, uint16_t code, const uint16_t* fields, size_t count,
                   const uint8_t* body, size_t length) noexcept try {
    if (!ctx) return false;
    auto& reply = *static_cast<ResourceReply*>(ctx);
    if (reply.status || (!fields && count) || (!body && length) || length > MAXDWORD)
      return false;
    switch (code) {
      case 200: reply.reason = L"OK"; break;
      case 206: reply.reason = L"Partial Content"; break;
      case 400: reply.reason = L"Bad Request"; break;
      case 404: reply.reason = L"Not Found"; break;
      case 416: reply.reason = L"Range Not Satisfiable"; break;
      default: return false;
    }
    reply.headers.resize(count);
    if (count) std::memcpy(reply.headers.data(), fields, count * sizeof(uint16_t));
    if (reply.headers.find(L'\0') != std::wstring::npos ||
        FAILED(CreateStreamOnHGlobal(nullptr, TRUE, &reply.stream)) || !reply.stream) return false;
    ULONG written = 0;
    if (!reply.head && length && (FAILED(reply.stream->Write(body, static_cast<ULONG>(length), &written)) ||
                   written != length || FAILED(reply.stream->Seek({}, STREAM_SEEK_SET, nullptr))))
      return false;
    reply.status = code;
    return true;
  } catch (...) { return false; }
};
bool range_allowed(PCWSTR method, bool present, bool conditional) noexcept {
  return method && std::wstring_view(method) == L"GET" && present && !conditional;
}
