#include "capture_internal.h"
#ifdef _WIN32
#include <webauthn.h>
#include <bit>
#include <memory>
#include <string>
#include <vector>

namespace {
struct Library {
  HMODULE module{};
  Library() {
    wchar_t path[MAX_PATH]{};
    const UINT length = GetSystemDirectoryW(path, MAX_PATH);
    if (length && length < MAX_PATH)
      module = LoadLibraryW((std::wstring(path, length) + L"\\webauthn.dll").c_str());
  }
  ~Library() { if (module) FreeLibrary(module); }

  template<typename T> T function(const char* name) const noexcept {
    return module ? std::bit_cast<T>(GetProcAddress(module, name)) : nullptr;
  }
  DWORD version() const {
    auto api = function<decltype(&WebAuthNGetApiVersionNumber)>("WebAuthNGetApiVersionNumber");
    return api ? api() : 0;
  }
};

CoopOsStatus status(HRESULT hr) {
  if (hr == NTE_USER_CANCELLED || hr == HRESULT_FROM_WIN32(ERROR_CANCELLED))
    return COOP_OS_CANCELLED;
  if (hr == HRESULT_FROM_WIN32(ERROR_TIMEOUT)) return COOP_OS_TIMEOUT;
  if (hr == E_ACCESSDENIED) return COOP_OS_PERMISSION_DENIED;
  return COOP_OS_INTERNAL;
}

bool copy(CoopCapturedBuffer& dst, BYTE* bytes, DWORD len) {
  return len && bytes && copy_bytes(dst, {reinterpret_cast<const char*>(bytes), len});
}

LPCWSTR wide(const uint16_t* str) {
  return reinterpret_cast<LPCWSTR>(str);
}

bool focused(HWND hwnd) {
  DWORD pid{};
  return GetForegroundWindow() == hwnd && GetWindowThreadProcessId(hwnd, &pid) &&
         pid == GetCurrentProcessId();
}

CoopOsStatus request(const CoopAuthInput& in, CoopAuthOutput& out) {
  const auto hwnd = reinterpret_cast<HWND>(in.hwnd);
  if (!focused(hwnd)) return COOP_OS_WINDOW_CHANGED;
  Library lib;
  if (!lib.version()) return COOP_OS_UNSUPPORTED;
  WEBAUTHN_CLIENT_DATA client{1, static_cast<DWORD>(in.client.size_bytes), in.client.data,
                              WEBAUTHN_HASH_ALGORITHM_SHA_256};
  std::vector<WEBAUTHN_CREDENTIAL> ids;
  for (uint32_t i = 0; i < in.credential_count; ++i) {
    const auto& id = in.credentials[i];
    if (!id.data || !id.size_bytes || id.size_bytes > UINT32_MAX) return COOP_OS_INVALID_ARGUMENT;
    ids.push_back({1, static_cast<DWORD>(id.size_bytes), id.data, WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY});
  }
  WEBAUTHN_CREDENTIALS list{in.credential_count, ids.data()};
  const DWORD uv = in.require_uv ? WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED
                                 : WEBAUTHN_USER_VERIFICATION_REQUIREMENT_PREFERRED;
  if (in.rp_name) {
    auto make = lib.function<decltype(&WebAuthNAuthenticatorMakeCredential)>(
        "WebAuthNAuthenticatorMakeCredential");
    auto release = lib.function<decltype(&WebAuthNFreeCredentialAttestation)>(
        "WebAuthNFreeCredentialAttestation");
    if (!make || !release) return COOP_OS_UNSUPPORTED;
    if (!in.name || !in.display || !in.user.data || !in.user.size_bytes || in.user.size_bytes > 64 ||
        !in.algorithms || !in.algorithm_count) return COOP_OS_INVALID_ARGUMENT;
    WEBAUTHN_RP_ENTITY_INFORMATION rp{1, wide(in.rp), wide(in.rp_name), nullptr};
    WEBAUTHN_USER_ENTITY_INFORMATION user{1, static_cast<DWORD>(in.user.size_bytes), in.user.data,
                                          wide(in.name), nullptr, wide(in.display)};
    std::vector<WEBAUTHN_COSE_CREDENTIAL_PARAMETER> params;
    for (uint32_t i = 0; i < in.algorithm_count; ++i)
      params.push_back({1, WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY, in.algorithms[i]});
    WEBAUTHN_COSE_CREDENTIAL_PARAMETERS algorithms{in.algorithm_count, params.data()};
    WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS options{};
    options.dwVersion = 1;
    options.dwTimeoutMilliseconds = in.timeout_ms;
    options.CredentialList = list;
    options.dwUserVerificationRequirement = uv;
    options.dwAttestationConveyancePreference = WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_NONE;
    PWEBAUTHN_CREDENTIAL_ATTESTATION raw{};
    const HRESULT hr = make(hwnd, &rp, &user, &algorithms, &client, &options, &raw);
    std::unique_ptr<WEBAUTHN_CREDENTIAL_ATTESTATION, decltype(release)> result(raw, release);
    if (FAILED(hr) || !raw) return status(hr);
    if (!copy(out.id, raw->pbCredentialId, raw->cbCredentialId) ||
        !copy(out.payload, raw->pbAttestationObject, raw->cbAttestationObject))
      return COOP_OS_INTERNAL;
  } else {
    auto get = lib.function<decltype(&WebAuthNAuthenticatorGetAssertion)>(
        "WebAuthNAuthenticatorGetAssertion");
    auto release = lib.function<decltype(&WebAuthNFreeAssertion)>("WebAuthNFreeAssertion");
    if (!get || !release) return COOP_OS_UNSUPPORTED;
    WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS options{};
    options.dwVersion = 1;
    options.dwTimeoutMilliseconds = in.timeout_ms;
    options.CredentialList = list;
    options.dwUserVerificationRequirement = uv;
    PWEBAUTHN_ASSERTION raw{};
    const HRESULT hr = get(hwnd, wide(in.rp), &client, &options, &raw);
    std::unique_ptr<WEBAUTHN_ASSERTION, decltype(release)> result(raw, release);
    if (FAILED(hr) || !raw) return status(hr);
    if (!copy(out.id, raw->Credential.pbId, raw->Credential.cbId) ||
        !copy(out.payload, raw->pbAuthenticatorData, raw->cbAuthenticatorData) ||
        !copy(out.signature, raw->pbSignature, raw->cbSignature) ||
        (raw->cbUserId && !copy(out.user, raw->pbUserId, raw->cbUserId))) return COOP_OS_INTERNAL;
  }
  return focused(hwnd) ? COOP_OS_OK : COOP_OS_WINDOW_CHANGED;
}
}  // namespace
#endif

extern "C" CoopOsStatus coop_webauthn_version(uint32_t* version) noexcept {
  if (!version) return COOP_OS_INVALID_ARGUMENT;
  *version = 0;
#ifdef _WIN32
  try {
    *version = Library{}.version();
    if (*version) return COOP_OS_OK;
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
#endif
  return COOP_OS_UNSUPPORTED;
}

extern "C" CoopOsStatus coop_webauthn_request(const CoopAuthInput* input,
                                              CoopAuthOutput* output) noexcept {
  if (!output) return COOP_OS_INVALID_ARGUMENT;
  *output = {};
  if (!input || !input->hwnd || !input->rp || !input->client.data ||
      !input->client.size_bytes || input->client.size_bytes > UINT32_MAX ||
      (input->credential_count && !input->credentials)) return COOP_OS_INVALID_ARGUMENT;
#ifdef _WIN32
  CoopOsStatus result = COOP_OS_INTERNAL;
  try {
    result = request(*input, *output);
  } catch (...) {
    result = COOP_OS_INTERNAL;
  }
  if (result != COOP_OS_OK) {
    coop_capture_buffer_free(&output->id);
    coop_capture_buffer_free(&output->payload);
    coop_capture_buffer_free(&output->signature);
    coop_capture_buffer_free(&output->user);
  }
  return result;
#else
  return COOP_OS_UNSUPPORTED;
#endif
}
