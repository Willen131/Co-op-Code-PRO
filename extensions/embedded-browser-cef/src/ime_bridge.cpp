#include "ime_bridge.h"
#include <algorithm>
#include <cmath>

namespace coop::cef {
namespace {
int integer(const Json& params, const char* name, int fallback) {
  if (!params.find(name)) return fallback;
  double value = params.number(name);
  if (value < INT32_MIN || value > INT32_MAX || value != std::trunc(value)) throw InvalidParams{};
  return static_cast<int>(value);
}

CefRange range(const Json& params, const char* name, CefRange fallback) {
  const Json* r = params.find(name);
  if (!r) return fallback;
  if (r->find("from") && r->find("to") && r->number("from") == UINT32_MAX &&
      r->number("to") == UINT32_MAX) return CefRange::InvalidRange();
  int from = integer(*r, "from", integer(*r, "start", -1));
  int to = integer(*r, "to", integer(*r, "end", -1));
  if (from == -1 && to == -1 && r->find("from") && r->find("to")) return CefRange::InvalidRange();
  if (from < 0 || to < 0) throw InvalidParams{};
  return CefRange(from, to);
}

Json::Object rect(const CefRect& r) {
  return {{"x", r.x}, {"y", r.y}, {"width", r.width}, {"height", r.height}};
}
}  // namespace

void ime_command(CefRefPtr<CefBrowserHost> host, const std::string& method, const Json& params,
                 unsigned& cursor) {
  auto replacement = range(params, "replacementRange", CefRange::InvalidRange());
  if (method == "Coop.imeSetComposition") {
    CefString text(params.text("text"));
    auto end = integer(params, "selectionEnd", integer(params, "cursorPos", int(text.length())));
    auto start = integer(params, "selectionStart", end);
    auto selection = range(params, "selectionRange", CefRange(start, end));
    if (selection.from > text.length() || selection.to > text.length()) throw InvalidParams{};
    cursor = selection.to;
    host->SetFocus(true);
    host->ImeSetComposition(text, {}, replacement, selection);
  } else if (method == "Coop.imeCommitText") {
    CefString text(params.text("text"));
    int relative = integer(params, "relativeCursorPos", 0);
    host->SetFocus(true);
    host->ImeCommitText(text, replacement, relative);
  } else if (method == "Coop.imeFinishComposingText") {
    auto keep = params.find("keepSelection");
    if (keep && !keep->as<bool>()) throw InvalidParams{};
    host->ImeFinishComposingText(keep && *keep->as<bool>());
  } else if (method == "Coop.imeCancelComposition") {
    host->ImeCancelComposition();
  } else {
    throw InvalidParams{};
  }
}

Json::Object ime_range(const CefRange& selected, const std::vector<CefRect>& bounds,
                       unsigned cursor) {
  Json::Array characters;
  for (auto& r : bounds) characters.emplace_back(rect(r));
  CefRect caret;
  if (!bounds.empty()) {
    caret = cursor < bounds.size() ? bounds[cursor] : bounds.back();
    if (cursor >= bounds.size()) caret.x += caret.width;
    caret.width = 1;
  }
  return {{"caretRect", rect(caret)}, {"characterBounds", std::move(characters)},
          {"selectedRange", Json::Object{{"from", double(selected.from)}, {"to", double(selected.to)}}}};
}

}  // namespace coop::cef
