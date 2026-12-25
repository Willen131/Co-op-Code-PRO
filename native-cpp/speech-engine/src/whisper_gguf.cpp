#include "weights.hpp"
#include <ggml.h>
#include <string>

namespace speech {
namespace {
// Reverse GPT-2's byte-to-Unicode map. Whisper's vocabulary stores raw bytes.
std::string token_bytes(std::string_view token) {
  std::string out;
  while (!token.empty()) {
    unsigned c = static_cast<unsigned char>(token.front());
    token.remove_prefix(1);
    if (c >= 128) {
      if (c < 194 || c > 197 || token.empty() || (token.front() & 192) != 128) throw Invalid{};
      c = (c & 31) * 64 + (token.front() & 63);
      token.remove_prefix(1);
      if (c > 323) throw Invalid{};
      if (c == 323) c = 173;
      else if (c >= 289) c = c - 289 + 127;
      else if (c >= 256) c -= 256;
    }
    out += static_cast<char>(c);
  }
  return out;
}

std::string whisper_name(std::string_view key) {
  std::string name(key);
  const std::pair<std::string_view,std::string_view> substitutions[] = {
    {"enc.final_norm.", "encoder.ln_post."}, {"dec.final_norm.", "decoder.ln."},
    {"enc.", "encoder."}, {"dec.", "decoder."}, {"conv.0.", "conv1."}, {"conv.1.", "conv2."},
    {"pos_emb.weight", "positional_embedding"}, {"token_embd.", "token_embedding."},
    {"norm_attn.", "attn_ln."}, {"norm_self.", "attn_ln."}, {"norm_cross.", "cross_attn_ln."},
    {"self_attn.", "attn."}, {"attn.q.", "attn.query."}, {"attn.k.", "attn.key."},
    {"attn.v.", "attn.value."}, {"norm_ffn.", "mlp_ln."}, {"ffn.fc1.", "mlp.0."},
    {"ffn.fc2.", "mlp.2."}
  };
  for (auto [from, to] : substitutions) {
    auto pos = name.find(from);
    if (pos != std::string::npos) name.replace(pos, from.size(), to);
  }
  return name;
}

struct Buffer {
  std::vector<std::byte> bytes;
  void append(const void* data, size_t size) {
    const auto* p = static_cast<const std::byte*>(data);
    bytes.insert(bytes.end(), p, p + size);
  }
  void word(uint32_t x) { append(&x, sizeof(x)); }
  void tensor(const Tensor& t, const std::byte* data) {
    const auto name = whisper_name(t.name);
    const bool conv = name.starts_with("encoder.conv");
    const bool half = conv && name.ends_with(".weight") && t.type == 0;
    const bool bias = conv && name.ends_with(".bias") && t.rank == 1;
    word(t.rank + bias);
    word(static_cast<uint32_t>(name.size()));
    word(half ? 1 : t.type);
    if (bias) word(1);
    for (unsigned i = 0; i < t.rank; ++i) {
      if (t.dims[i] > 51866) throw Invalid{};
      word(static_cast<uint32_t>(t.dims[i]));
    }
    append(name.data(), name.size());
    if (!half) {
      append(data, t.length);
      return;
    }
    Reader r{data, t.length};
    while (r.at < r.size) {
      const auto x = ggml_fp32_to_fp16(r.read<float>());
      append(&x, sizeof(x));
    }
  }
};
} // namespace

std::vector<std::byte> convert_whisper(const Gguf& model) {
  if (!model.whisper || model.tokens.empty()) throw Invalid{};
  const Tensor* mel = nullptr;
  uint32_t width = 0;
  size_t size = 0;
  for (const auto& t : model.tensors) {
    if (t.name == "frontend.mel_filterbank") mel = &t;
    if (t.name == "dec.token_embd.weight" && t.type == 8 && t.dims[0] <= 1280)
      width = static_cast<uint32_t>(t.dims[0]);
    if (t.length > 2048u * 1024 * 1024 - size) throw Invalid{};
    size += t.length;
  }
  const auto layers = whisper_layers(width);
  const auto mels = model.tokens.size() == 51866 ? 128u : 80u;
  if (!mel || mel->type != 0 || mel->dims != std::array<uint64_t,4>{201,mels,1,1} ||
      model.tokens.size() < 51864 || model.tokens.size() > 51866) throw Invalid{};
  uint32_t decoder_layers = 0;
  for (const auto& t : model.tensors)
    if (t.name.starts_with("dec.") && t.name.ends_with(".norm_self.weight")) ++decoder_layers;
  Buffer out;
  out.bytes.reserve(size + 1024 * 1024);
  const auto vocab = static_cast<uint32_t>(model.tokens.size());
  for (auto x : {ggml_magic, vocab, 1500u, width, width / 64, layers, 448u, width,
                 width / 64, decoder_layers, mels, 2007u, mels, 201u}) out.word(x);
  out.append(model.data + mel->offset, mel->length);
  const auto count = vocab == 51864 ? 50256u : 50257u;
  out.word(count);
  for (unsigned i = 0; i < count; ++i) {
    if (model.tokens[i].size() > 4096) throw Invalid{};
    const auto bytes = token_bytes(model.tokens[i]);
    out.word(static_cast<uint32_t>(bytes.size()));
    out.append(bytes.data(), bytes.size());
  }
  for (const auto& t : model.tensors) {
    if (&t != mel && t.name != "frontend.window") out.tensor(t, model.data + t.offset);
  }
  return std::move(out.bytes);
}
} // namespace speech
