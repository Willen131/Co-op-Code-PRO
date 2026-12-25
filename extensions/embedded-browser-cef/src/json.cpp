#include "json.h"

#include <charconv>
#include <cmath>
#include <stdexcept>

namespace coop::cef {
namespace {

struct InvalidJson {};

void utf8(std::string& out, unsigned cp) {
  if (cp < 128) {
    out += static_cast<char>(cp);
    return;
  }
  const int trailing = cp < 0x800 ? 1 : cp < 0x10000 ? 2 : 3;
  const unsigned mask = trailing == 1 ? 0xc0 : trailing == 2 ? 0xe0 : 0xf0;
  out += static_cast<char>(mask | (cp >> (6 * trailing)));
  for (int shift = 6 * (trailing - 1); shift >= 0; shift -= 6)
    out += static_cast<char>(0x80 | ((cp >> shift) & 63));
}

class Parser {
  std::string_view data;
  std::size_t remaining = 1024 * 1024;

  char peek() const noexcept { return data.empty() ? '\0' : data.front(); }
  char next() {
    if (data.empty()) throw InvalidJson{};
    const auto ch = data.front();
    data.remove_prefix(1);
    return ch;
  }
  bool take(char ch) noexcept {
    if (peek() != ch) return false;
    data.remove_prefix(1);
    return true;
  }
  void space() noexcept {
    while (take(' ') || take('\n') || take('\t') || take('\r')) {}
  }
  unsigned hex_quad() {
    unsigned result = 0;
    for (int i = 0; i < 4; ++i) {
      const char ch = next();
      result *= 16;
      if (ch >= '0' && ch <= '9') result += ch - '0';
      else if (ch >= 'a' && ch <= 'f') result += ch - 'a' + 10;
      else if (ch >= 'A' && ch <= 'F') result += ch - 'A' + 10;
      else throw InvalidJson{};
    }
    return result;
  }
  std::string string() {
    if (!take('"')) throw InvalidJson{};
    std::string out;
    while (!take('"')) {
      const auto ch = static_cast<unsigned char>(next());
      if (ch < 32) throw InvalidJson{};
      if (ch == '\\') {
        const char escape = next();
        if (escape == 'u') {
          auto cp = hex_quad();
          if (cp >= 0xd800 && cp <= 0xdbff) {
            if (!take('\\') || !take('u')) throw InvalidJson{};
            const auto low = hex_quad();
            if (low < 0xdc00 || low > 0xdfff) throw InvalidJson{};
            cp = 0x10000 + ((cp - 0xd800) << 10) + low - 0xdc00;
          } else if (cp >= 0xdc00 && cp <= 0xdfff) throw InvalidJson{};
          utf8(out, cp);
        } else {
          const auto pos = std::string_view("\"\\/bfnrt").find(escape);
          if (pos == std::string_view::npos) throw InvalidJson{};
          out += "\"\\/\b\f\n\r\t"[pos];
        }
      } else if (ch < 128) {
        out += static_cast<char>(ch);
      } else {
        if (ch < 0xc2 || ch > 0xf4) throw InvalidJson{};
        const int count = ch < 0xe0 ? 1 : ch < 0xf0 ? 2 : 3;
        unsigned cp = ch & (63 >> count);
        for (int i = 0; i < count; ++i) {
          const auto continuation = static_cast<unsigned char>(next());
          if ((continuation & 0xc0) != 0x80) throw InvalidJson{};
          cp = (cp << 6) | (continuation & 63);
        }
        if ((count == 2 && cp < 0x800) || (count == 3 && cp < 0x10000) ||
            (cp >= 0xd800 && cp <= 0xdfff) || cp > 0x10ffff) throw InvalidJson{};
        utf8(out, cp);
      }
    }
    return out;
  }

  void digits() {
    if (peek() < '0' || peek() > '9') throw InvalidJson{};
    do { next(); } while (peek() >= '0' && peek() <= '9');
  }
  double number() {
    const char* begin = data.data();
    take('-');
    if (!take('0')) digits();
    if (take('.')) digits();
    if (take('e') || take('E')) {
      if (!take('-')) take('+');
      digits();
    }
    double v;
    const auto result = std::from_chars(begin, data.data(), v);
    if (result.ec != std::errc{} || result.ptr != data.data()) throw InvalidJson{};
    return v;
  }

  Json read(unsigned depth) {
    if (!remaining-- || depth > 96) throw InvalidJson{};
    space();
    if (take('{')) {
      Json::Object out;
      space();
      if (!take('}')) {
        do {
          space();
          auto key = string();
          space();
          if (!take(':') || !out.emplace(std::move(key), read(depth + 1)).second)
            throw InvalidJson{};
          space();
        } while (take(','));
        if (!take('}')) throw InvalidJson{};
      }
      return out;
    }
    if (take('[')) {
      Json::Array out;
      space();
      if (!take(']')) {
        do {
          out.push_back(read(depth + 1));
          space();
        } while (take(','));
        if (!take(']')) throw InvalidJson{};
      }
      return out;
    }
    if (peek() == '"') return string();
    if (data.starts_with("true")) { data.remove_prefix(4); return true; }
    if (data.starts_with("false")) { data.remove_prefix(5); return false; }
    if (data.starts_with("null")) { data.remove_prefix(4); return {}; }
    return number();
  }

 public:
  explicit Parser(std::string_view source) : data(source) {}
  Json parse() {
    auto result = read(0);
    space();
    if (!data.empty()) throw InvalidJson{};
    return result;
  }
};

void quote(std::string& out, std::string_view str) {
  out += '"';
  for (unsigned char c : str) {
    if (c < 32) {
      constexpr auto hex = "0123456789abcdef";
      out += "\\u00";
      out += hex[c / 16];
      out += hex[c % 16];
    } else {
      if (c == '"' || c == '\\') out += '\\';
      out += static_cast<char>(c);
    }
  }
  out += '"';
}

void encode(std::string& out, const Json& json) {
  if (auto str = json.as<std::string>()) quote(out, *str);
  else if (auto num = json.as<double>()) {
    char buf[64];
    if (!std::isfinite(*num)) throw InvalidJson{};
    // An exponent makes integer CDP ids deserialize as floats in serde_json.
    const auto result = std::trunc(*num) == *num && std::abs(*num) <= 9007199254740991.0
        ? std::to_chars(buf, buf + sizeof(buf), static_cast<long long>(*num))
        : std::to_chars(buf, buf + sizeof(buf), *num);
    if (result.ec != std::errc{}) throw InvalidJson{};
    out.append(buf, result.ptr);
  } else if (auto boolean = json.as<bool>()) out += *boolean ? "true" : "false";
  else if (auto object = json.as<Json::Object>()) {
    out += '{';
    for (const auto& [key, value] : *object) {
      if (out.back() != '{') out += ',';
      quote(out, key);
      out += ':';
      encode(out, value);
    }
    out += '}';
  } else if (auto array = json.as<Json::Array>()) {
    out += '[';
    for (const auto& value : *array) {
      if (out.back() != '[') out += ',';
      encode(out, value);
    }
    out += ']';
  } else out += "null";
}

}  // namespace

const Json* Json::find(std::string_view key) const noexcept {
  if (auto object = as<Object>()) {
    auto found = object->find(key);
    if (found != object->end()) return &found->second;
  }
  return nullptr;
}

const std::string& Json::text(std::string_view key) const {
  if (auto v = find(key); v && v->as<std::string>()) return *v->as<std::string>();
  throw InvalidParams{};
}

double Json::number(std::string_view key) const {
  if (auto v = find(key); v && v->as<double>()) return *v->as<double>();
  throw InvalidParams{};
}

std::string Json::dump() const {
  std::string out;
  encode(out, *this);
  return out;
}

std::optional<Json> Json::parse(std::string_view data) try {
  return Parser(data).parse();
} catch (const InvalidJson&) {
  return {};
}

}  // namespace coop::cef
