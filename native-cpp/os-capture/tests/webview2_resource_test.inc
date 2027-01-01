constexpr int test_store = 1;

extern "C" bool resolve(const void* store, const uint16_t* url, size_t url_len,
                        const uint16_t* range, size_t range_len, void* ctx,
                        CoopWebResourceEmit emit) noexcept try {
  CHECK(store == &test_store && url && ctx && emit);
  const std::wstring_view uri(reinterpret_cast<PCWSTR>(url), url_len);
  CHECK(uri.starts_with(L"http://coop-code.localhost/"));
  CHECK(url_len == wcslen(reinterpret_cast<PCWSTR>(url)));
  CHECK(range ? range_len == wcslen(reinterpret_cast<PCWSTR>(range)) : range_len == 0);
  const auto send = [&](uint16_t status, std::wstring_view fields, std::string_view body) {
    std::wstring headers = L"Cache-Control: no-store\r\nContent-Length: " +
                           std::to_wstring(body.size()) + L"\r\n";
    headers += fields;
    return emit(ctx, status, reinterpret_cast<const uint16_t*>(headers.data()), headers.size(),
                body.empty() ? nullptr : reinterpret_cast<const uint8_t*>(body.data()), body.size());
  };
  if (uri == L"http://coop-code.localhost/sample.bin") {
    constexpr std::string_view bytes("a\0bcd", 5);
    constexpr auto binary = L"Content-Type: application/octet-stream\r\nAccept-Ranges: bytes\r\n";
    if (!range) return send(200, binary, bytes);
    const std::wstring_view value(reinterpret_cast<PCWSTR>(range), range_len);
    if (value == L"bytes=1-3")
      return send(206, std::wstring(binary) + L"Content-Range: bytes 1-3/5\r\n", bytes.substr(1, 3));
    CHECK(value == L"bytes=5-");
    return send(416, L"Accept-Ranges: bytes\r\nContent-Range: bytes */5\r\n", {});
  }
  CHECK(!range && !range_len);
  if (uri.ends_with(L"/invalid")) return send(400, {}, {});
  if (uri.ends_with(L"/missing.js")) return send(404, {}, {});
  return send(200, L"Content-Type: text/html\r\n",
              "<!doctype html><meta charset=utf-8><title>Test</title>");
} catch (...) { return false; }

void check_resource_emit() {
  CHECK(range_allowed(L"GET", true, false));
  CHECK(!range_allowed(L"HEAD", true, false));
  CHECK(!range_allowed(L"GET", true, true));
  CHECK(!range_allowed(L"GET", false, false));
  ResourceReply head;
  head.head = true;
  const uint8_t unused = 42;
  CHECK(ResourceReply::emit(&head, 200, nullptr, 0, &unused, 1));
  STATSTG stat{};
  CHECK(SUCCEEDED(head.stream->Stat(&stat, STATFLAG_NONAME)) && !stat.cbSize.QuadPart);
  CoopWebResourceEmit emit = ResourceReply::emit;
  ResourceReply reply;
  uint16_t fields[] = {'X', ':', ' ', '1', '\r', '\n', '!'};
  uint8_t bytes[] = {1, 0, 255, 2};
  CHECK(!emit(nullptr, 200, fields, 6, bytes, 4));
  CHECK(!emit(&reply, 500, fields, 6, bytes, 4));
  CHECK(!emit(&reply, 200, nullptr, 1, bytes, 4));
  CHECK(!emit(&reply, 200, fields, 6, nullptr, 1));
  if constexpr (sizeof(size_t) > sizeof(ULONG))
    CHECK(!emit(&reply, 200, fields, 6, bytes, SIZE_MAX));
  fields[3] = 0;
  CHECK(!emit(&reply, 200, fields, 6, bytes, 4));
  fields[3] = '1';
  CHECK(emit(&reply, 206, fields, 6, bytes + 1, 2));
  fields[3] = '2';
  bytes[2] = 3;
  CHECK(!emit(&reply, 404, nullptr, 0, nullptr, 0));
  CHECK(reply.status == 206 && reply.headers == L"X: 1\r\n");
  uint8_t actual[3]{};
  ULONG read = 0;
  CHECK(reply.stream && SUCCEEDED(reply.stream->Read(actual, sizeof(actual), &read)));
  CHECK(read == 2 && actual[0] == 0 && actual[1] == 255);
}

void check_resource_protocol(const Owner& host, Inbox& inbox) {
  constexpr auto script = LR"JS(
    (async () => {
      async function check(path, range, status, reason, contentRange, bytes) {
        const response = await fetch(path, {headers: range ? {Range: range} : {}});
        const data = new Uint8Array(await response.arrayBuffer());
        const header = name => response.headers.get(name);
        if (response.status !== status || response.statusText !== reason ||
            header('Content-Length') !== String(bytes.length) ||
            header('Content-Range') !== contentRange || header('Cache-Control') !== 'no-store' ||
            (range && header('Accept-Ranges') !== 'bytes') ||
            (bytes.length && header('Content-Type') !== 'application/octet-stream') ||
            data.length !== bytes.length || data.some((value, i) => value !== bytes[i]))
          throw new Error(path + ' ' + range + ' returned ' + response.status + ' ' + data);
      }
      await check('/sample.bin', null, 200, 'OK', null, [97, 0, 98, 99, 100]);
      await check('/sample.bin', 'bytes=1-3', 206, 'Partial Content', 'bytes 1-3/5', [0, 98, 99]);
      await check('/sample.bin', 'bytes=5-', 416, 'Range Not Satisfiable', 'bytes */5', []);
      await check('/invalid', null, 400, 'Bad Request', null, []);
      await check('/missing.js', null, 404, 'Not Found', null, []);
      chrome.webview.postMessage('resources-ok');
    })().catch(error => chrome.webview.postMessage(String(error)));
  )JS";
  CHECK(SUCCEEDED(host->view->ExecuteScript(script, nullptr)));
  wait_for(inbox, "\"resources-ok\"");
}
