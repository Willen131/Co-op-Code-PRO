#pragma once

#include <map>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <variant>
#include <vector>

namespace coop::cef {

struct Json {
  using Object = std::map<std::string, Json, std::less<>>;
  using Array = std::vector<Json>;
  std::variant<std::nullptr_t, bool, double, std::string, Object, Array> value = nullptr;

  Json() = default;
  Json(bool v) : value(v) {}
  Json(int v) : value(static_cast<double>(v)) {}
  Json(double v) : value(v) {}
  Json(const char* v) : value(std::string(v)) {}
  Json(std::string v) : value(std::move(v)) {}
  Json(Object v) : value(std::move(v)) {}
  Json(Array v) : value(std::move(v)) {}

  template <class T>
  T* as() noexcept { return std::get_if<T>(&value); }
  template <class T>
  const T* as() const noexcept { return std::get_if<T>(&value); }
  const Json* find(std::string_view key) const noexcept;
  const std::string& text(std::string_view key) const;
  double number(std::string_view key) const;
  std::string dump() const;
  static std::optional<Json> parse(std::string_view data);
};

struct InvalidParams {};

}  // namespace coop::cef
