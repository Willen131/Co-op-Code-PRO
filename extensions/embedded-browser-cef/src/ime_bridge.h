#pragma once

#include "json.h"
#include "include/cef_browser.h"

namespace coop::cef {

void ime_command(CefRefPtr<CefBrowserHost>, const std::string&, const Json&, unsigned& cursor);
Json::Object ime_range(const CefRange&, const std::vector<CefRect>&, unsigned cursor);

}  // namespace coop::cef
