#include "engine.hpp"
#include "decode_workers.hpp"
#include "weights.hpp"
#include <algorithm>
#include <json.hpp>
#include <unordered_map>

namespace speech {
#ifdef COOP_SPEECH_TEST_HOOKS
std::atomic<void (*)() noexcept> on_decode_check{};
#endif
namespace {
using Shape = std::array<uint32_t, 4>; // type, columns, rows, planes

// Check the entire tensor directory first. Upstream allocates backend
// buffers before checking names and shapes in the model stream.
auto expected_tensors(uint32_t width, uint32_t layers, uint32_t decoder_layers,
                      uint32_t vocab, uint32_t mels, uint32_t type) {
  std::unordered_map<std::string, Shape> tensors;
  auto norm = [&](const std::string& prefix) {
    tensors[prefix + ".weight"] = tensors[prefix + ".bias"] = {0, width, 1, 1};
  };
  auto attention = [&](const std::string& prefix) {
    norm(prefix + "_ln");
    for (std::string_view key : {"query", "key", "value", "out"}) {
      auto name = prefix + "." + std::string(key);
      tensors[name + ".weight"] = {type, width, width, 1};
      if (key != "key") tensors[name + ".bias"] = {0, width, 1, 1};
    }
  };
  tensors["encoder.conv1.weight"] = {1, 3, mels, width};
  tensors["encoder.conv2.weight"] = {1, 3, width, width};
  tensors["encoder.conv1.bias"] = tensors["encoder.conv2.bias"] = {0, 1, width, 1};
  tensors["decoder.token_embedding.weight"] = {type, width, vocab, 1};
  tensors["encoder.positional_embedding"] = {0, width, 1500, 1};
  tensors["decoder.positional_embedding"] = {0, width, 448, 1};
  norm("encoder.ln_post");
  norm("decoder.ln");
  for (unsigned i = 0; i < layers; ++i) {
    for (bool decoder : {false, true}) {
      if (decoder && i >= decoder_layers) continue;
      const auto prefix = (decoder ? "decoder.blocks." : "encoder.blocks.") + std::to_string(i);
      attention(prefix + ".attn");
      if (decoder) attention(prefix + ".cross_attn");
      norm(prefix + ".mlp_ln");
      tensors[prefix + ".mlp.0.weight"] = {type, width, 4 * width, 1};
      tensors[prefix + ".mlp.2.weight"] = {type, 4 * width, width, 1};
      tensors[prefix + ".mlp.0.bias"] = {0, 4 * width, 1, 1};
      tensors[prefix + ".mlp.2.bias"] = {0, width, 1, 1};
    }
  }
  return tensors;
}

// whisper.cpp's stream reader assumes trusted lengths and accepts tensorless
// test models. Bound every read and allocation before handing it the mapping.
void validate(Reader r) {
  auto word = [&] { return r.read<uint32_t>(); };
  if (word() != ggml_magic) throw Invalid{};
  const auto vocab = word();
  if ((vocab < 51864 || vocab > 51866) || word() != 1500) throw Invalid{};
  const auto width = word(), heads = word(), layers = word();
  if (layers != whisper_layers(width) || heads != width / 64 || word() != 448 ||
      word() != width || word() != heads) throw Invalid{};
  const auto decoder_layers = word(), mels = word();
  const bool v3 = vocab == 51866;
  if ((v3 && width != 1280) || mels != (v3 ? 128u : 80u) ||
      (decoder_layers != layers && !(v3 && decoder_layers == 4))) throw Invalid{};
  const auto format = word() % 1000;
  if (format != 1 && format != 7) throw Invalid{};
  if (word() != mels || word() != 201) throw Invalid{};
  r.take(mels * 201 * sizeof(float));
  auto tokens = word();
  if (tokens < 50256 || tokens > vocab) throw Invalid{};
  while (tokens--) {
    auto length = word();
    if (length > 4096) throw Invalid{};
    r.take(length);
  }
  auto expected = expected_tensors(width, layers, decoder_layers, vocab, mels, format == 1 ? 1 : 8);
  while (!expected.empty()) {
    auto rank = word(), len = word(), type = word();
    if (!rank || rank > 3 || !len || len > 64 || (type != 0 && type != 1 && type != 8))
      throw Invalid{};
    Shape shape{type, 1, 1, 1};
    for (unsigned j = 1; j <= rank; ++j) shape[j] = word();
    std::string name(reinterpret_cast<const char*>(r.take(len)), len);
    auto entry = expected.find(name);
    if (entry == expected.end() || entry->second != shape) throw Invalid{};
    expected.erase(entry);
    const auto count = shape[1] * shape[2] * shape[3];
    r.take(type == 8 ? count / 32 * 34 : count * (type == 1 ? 2 : 4));
  }
  if (r.at != r.size) throw Invalid{};
}
} // namespace

Whisper load_whisper(const Mapping& weights) {
  Whisper model{nullptr, whisper_free};
  try {
    Reader r{weights.bytes.get(), weights.size};
    std::vector<std::byte> converted;
    if (Reader(r).read<uint32_t>() != ggml_magic) {
      converted = convert_whisper(read_gguf(r));
      r = {converted.data(), converted.size()};
    }
    validate(r);
    auto params = whisper_context_default_params();
    params.use_gpu = false;
    // The upstream buffer loader takes void* but only reads via memcpy.
    model.reset(whisper_init_from_buffer_with_params(const_cast<std::byte*>(r.data), r.size, params));
  } catch (const Invalid&) {
    return model;
  }
  return model;
}

CoopSpeechStatus decode(whisper_context* model, Samples pcm, CoopSpeechTextSink sink, void* ctx,
                        const char* options, std::atomic_bool& cancelled) {
  if (cancelled) return COOP_SPEECH_CANCELLED;
  const auto config = nlohmann::json::parse(options, nullptr, false);
  if (!config.is_object() || (config.contains("speechLanguage") && !config["speechLanguage"].is_string()) ||
      (config.contains("language") && !config["language"].is_string()) ||
      (config.contains("prompt") && !config["prompt"].is_string()) ||
      (config.contains("threads") && (!config["threads"].is_number_unsigned() ||
          config["threads"] < 1 || config["threads"] > 64)) ||
      (config.contains("speechTranslateToEnglish") && !config["speechTranslateToEnglish"].is_boolean()))
    return COOP_SPEECH_INVALID_ARG;
  const auto prompt = config.value("prompt", "");
  if (prompt.find('\0') != std::string::npos) return COOP_SPEECH_INVALID_ARG;
  auto language = config.value("language", config.value("speechLanguage", "auto"));
  language = language.substr(0, language.find_first_of("-_"));
  if (language.empty() || language.find('\0') != std::string::npos ||
      (language != "auto" && whisper_lang_id(language.c_str()) < 0)) return COOP_SPEECH_INVALID_ARG;
  if (!whisper_is_multilingual(model)) {
    if (language != "auto" && language != "en") return COOP_SPEECH_INVALID_ARG;
    language = "en";
  }
  if (pcm.size() < WHISPER_N_FFT || std::all_of(pcm.begin(), pcm.end(), [](float x){ return x == 0; })) {
    sink(ctx, "", "");
    return COOP_SPEECH_OK;
  }
  auto params = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
  params.language = language.c_str();
  params.n_threads = config.value("threads", params.n_threads);
  params.initial_prompt = prompt.empty() ? nullptr : prompt.c_str();
  params.translate = config.value("speechTranslateToEnglish", false);
  params.abort_callback = [](void* flag) noexcept {
#ifdef COOP_SPEECH_TEST_HOOKS
    if (auto hook = on_decode_check.exchange(nullptr)) hook();
#endif
    return static_cast<std::atomic_bool*>(flag)->load();
  };
  params.abort_callback_user_data = &cancelled;
  params.no_context = true;
  params.no_timestamps = true;
  params.print_realtime = params.print_progress = params.print_timestamps = false;
  params.temperature_inc = 0;
  const int result = [&] {
    DecodeWorkers workers(params.n_threads, params.abort_callback, params.abort_callback_user_data);
#ifdef __MINGW32__
    // Whisper's mel workers bypass the GGML pool. On first contention
    // winpthreads keeps a registration event even after all workers join.
    // Compute fresh mel data here and let whisper_full reuse it with the
    // requested graph thread count (Whisper 1.8.2 skips PCM for zero samples).
    if (params.n_threads > 1) {
      const int status = whisper_pcm_to_mel(model, pcm.data(), static_cast<int>(pcm.size()), 1);
      if (status != 0) return status;
      return whisper_full(model, params, nullptr, 0);
    }
#endif
    return whisper_full(model, params, pcm.data(), static_cast<int>(pcm.size()));
  }();
  if (cancelled) return COOP_SPEECH_CANCELLED;
  if (result != 0) return COOP_SPEECH_INTERNAL_EXCEPTION;
  std::string text;
  for (int i = 0; i < whisper_full_n_segments(model); ++i) {
    if (const char* segment = whisper_full_get_segment_text(model, i)) text += segment;
  }
  text.erase(0, text.find_first_not_of(" \t\r\n"));
  sink(ctx, text.c_str(), "");
  return COOP_SPEECH_OK;
}
} // namespace speech
