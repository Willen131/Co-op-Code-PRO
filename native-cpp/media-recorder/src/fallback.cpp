#include "recorder.hpp"

#include <algorithm>
#include <bit>
#include <fstream>
#include <stdexcept>
#include <string_view>

namespace recorder {
namespace {
// Baseline AVC I_PCM macroblocks keep the fallback independent of installed codecs.
struct Nal {
  Bytes& data;
  size_t max_bytes;
  unsigned partial = 0, bits = 0, zeros = 0;
  Nal(Bytes& storage, uint8_t header, size_t limit) : data(storage), max_bytes(limit) {
    data.clear();
    if (!max_bytes) throw std::length_error("Fallback MP4 byte limit exceeded");
    data.push_back(header);
  }
  void byte(uint8_t v) {
    const size_t needed = (zeros == 2 && v < 4) ? 2u : 1u;
    if (data.size() > max_bytes || needed > max_bytes - data.size())
      throw std::length_error("Fallback MP4 byte limit exceeded");
    if (needed == 2u) {
      data.push_back(3);
      zeros = 0;
    }
    data.push_back(v);
    zeros = v ? 0 : zeros + 1;
  }
  void put(unsigned value, unsigned n = 1) {
    while (n) {
      partial = (partial << 1) | ((value >> --n) & 1);
      if (++bits == 8) {
        byte(uint8_t(partial));
        bits = partial = 0;
      }
    }
  }
  void ue(unsigned value) {
    if (value == std::numeric_limits<unsigned>::max())
      throw std::overflow_error("Exp-Golomb overflow");
    unsigned n = std::bit_width(value + 1);
    put(0, n - 1);
    put(value + 1, n);
  }
  void align() { if (bits) put(0, 8 - bits); }
  void end() { put(1); align(); }
};

struct Boxes : Bytes {
  void put_bytes(const uint8_t* ptr, size_t n) { insert(end(), ptr, ptr + n); }
  void u8(unsigned n) { uint8_t b = uint8_t(n); put_bytes(&b, 1); }
  void u16(unsigned n) { uint8_t b[2] = {uint8_t(n >> 8), uint8_t(n)}; put_bytes(b, 2); }
  void u32(uint32_t n) {
    uint8_t b[4] = {uint8_t(n >> 24), uint8_t(n >> 16), uint8_t(n >> 8), uint8_t(n)};
    put_bytes(b, 4);
  }
  void u64(uint64_t n) { u32(uint32_t(n >> 32)); u32(uint32_t(n)); }
  void zero(size_t n) { resize(size() + n); }
  void text(std::string_view name) { insert(end(), name.begin(), name.end()); }
  void box(std::string_view type, auto fill) {
    size_t start = size();
    u32(0);
    text(type);
    fill();
    size_t length = size() - start;
    if (length > UINT32_MAX) throw std::length_error("MP4 box too large");
    for (unsigned i = 0; i < 4; ++i) (*this)[start+i] = uint8_t(length >> (24 - i*8));
  }
  void matrix() {
    u32(65536); zero(12); u32(65536); zero(12); u32(1 << 30);
  }
  void parameter(const Nal& nal) {
    u16(unsigned(nal.data.size()));
    insert(end(), nal.data.begin(), nal.data.end());
  }
};

struct Sample {
  uint64_t pts;
  uint32_t size;
};

class PcmMp4 final : public Encoder {
  const CoopRecorderConfig c;
  const uint64_t max_bytes;
  size_t expected_nv12_bytes = 0;
  std::ofstream file;
  uint64_t start = 0, duration = 0, written_bytes = 0;
  bool finalized = false;
  std::vector<Sample> samples;
  Bytes scratch_nal;

  static uint64_t estimated_moov_bytes(size_t sample_count) noexcept {
    return 1024ull + uint64_t(sample_count) * 12ull;
  }

  void write_bytes(const Bytes& b) {
    if (b.empty()) return;
    if (b.size() > static_cast<size_t>(std::numeric_limits<std::streamsize>::max()))
      throw std::length_error("MP4 write chunk too large");
    file.write(reinterpret_cast<const char*>(b.data()), static_cast<std::streamsize>(b.size()));
  }

  void config(Boxes& b) const {
    Bytes sps_buf, pps_buf;
    Nal sps(sps_buf, 0x67, 256u);
    sps.byte(66); sps.byte(0xc0); sps.byte(62);
    sps.ue(0); sps.ue(0); sps.ue(2); sps.ue(0); sps.put(0);
    sps.ue((c.width-1)/16); sps.ue((c.height-1)/16);
    sps.put(1); sps.put(1);
    const unsigned right = (16 - c.width % 16) % 16;
    const unsigned bottom = (16 - c.height % 16) % 16;
    sps.put(right || bottom);
    if (right || bottom) {
      sps.ue(0); sps.ue(right/2); sps.ue(0); sps.ue(bottom/2);
    }
    sps.put(0);
    sps.end();
    Nal pps(pps_buf, 0x68, 256u);
    pps.ue(0); pps.ue(0); pps.put(0,2);
    pps.ue(0); pps.ue(0); pps.ue(0); pps.put(0,3);
    pps.ue(0); pps.ue(0); pps.ue(0); pps.put(0,3);
    pps.end();
    b.u8(1); b.u8(66); b.u8(0xc0); b.u8(62); b.u8(255);
    b.u8(225); b.parameter(sps); b.u8(1); b.parameter(pps);
  }

  void tables(Boxes& b) const {
    auto n = uint32_t(samples.size());
    b.box("stsd", [&] {
      b.u32(0); b.u32(1);
      b.box("avc1", [&] {
        b.zero(6); b.u16(1); b.zero(16);
        b.u16(c.width); b.u16(c.height);
        b.u32(72 << 16); b.u32(72 << 16); b.u32(0); b.u16(1);
        b.zero(32); b.u16(24); b.u16(65535);
        b.box("avcC", [&] { config(b); });
      });
    });
    b.box("stts", [&] {
      b.u32(0); b.u32(n);
      for (size_t i = 0; i < n; ++i) {
        auto next = i+1 == n ? duration : samples[i+1].pts;
        if (next < samples[i].pts) throw std::runtime_error("Non-monotonic MP4 sample PTS");
        auto delta = next - samples[i].pts;
        if (delta > UINT32_MAX) throw std::length_error("MP4 sample interval too large");
        b.u32(1); b.u32(uint32_t(delta));
      }
    });
    b.box("stsc", [&] { b.u32(0); b.u32(1); b.u32(1); b.u32(n); b.u32(1); });
    b.box("stsz", [&] {
      b.u32(0); b.u32(0); b.u32(n);
      for (auto sample : samples) b.u32(sample.size);
    });
    b.box("co64", [&] { b.u32(0); b.u32(1); b.u64(start + 16); });
  }

  void movie(Boxes& b) const {
    auto timing = [&] {
      b.u32(1 << 24); b.zero(16); b.u32(1000000); b.u64(duration - samples.front().pts);
    };
    b.box("mvhd", [&] {
      timing(); b.u32(65536); b.u16(256); b.zero(10); b.matrix(); b.zero(24); b.u32(2);
    });
    b.box("trak", [&] {
      b.box("tkhd", [&] {
        b.u32((1 << 24) | 7); b.zero(16); b.u32(1); b.u32(0);
        b.u64(duration - samples.front().pts); b.zero(16); b.matrix();
        b.u32(c.width << 16); b.u32(c.height << 16);
      });
      b.box("mdia", [&] {
        b.box("mdhd", [&] { timing(); b.u16(0x55c4); b.u16(0); });
        b.box("hdlr", [&] { b.zero(8); b.text("vide"); b.zero(13); });
        b.box("minf", [&] {
          b.box("vmhd", [&] { b.u32(1); b.zero(8); });
          b.box("dinf", [&] {
            b.box("dref", [&] {
              b.u32(0); b.u32(1); b.box("url ", [&] { b.u32(1); });
            });
          });
          b.box("stbl", [&] { tables(b); });
        });
      });
    });
  }

 public:
  PcmMp4(const CoopRecorderConfig& config, const Path& path, uint64_t limit_bytes)
      : c(config), max_bytes(std::min(limit_bytes, kMaxOutputBytes)) {
    if (!checked_nv12_bytes(c.width, c.height, expected_nv12_bytes))
      throw std::invalid_argument("Invalid fallback encoder dimensions");
    if (max_bytes < 4096u) throw std::invalid_argument("Fallback byte limit too small");
    file.exceptions(std::ios::badbit | std::ios::failbit);
    file.open(path, std::ios::binary | std::ios::trunc);
    Boxes b;
    b.box("ftyp", [&] { b.text("isom"); b.u32(512); b.text("isomiso2avc1mp41"); });
    start = b.size();
    b.u32(1); b.text("mdat"); b.u64(0);
    if (b.size() > max_bytes) throw std::length_error("Fallback MP4 byte limit exceeded");
    write_bytes(b);
    written_bytes = b.size();
  }
  PcmMp4(const PcmMp4&) = delete;
  PcmMp4& operator=(const PcmMp4&) = delete;
  ~PcmMp4() noexcept override {
    try {
      file.exceptions(std::ios::goodbit);
      if (file.is_open()) file.close();
    } catch (...) {
    }
  }

  void write(const Frame& frame, const Bytes& nv12) override {
    if (finalized || !file.is_open()) throw std::runtime_error("Fallback encoder closed");
    if (nv12.size() != expected_nv12_bytes)
      throw std::invalid_argument("NV12 frame size mismatch");
    if (samples.size() >= kMaxFallbackSamples)
      throw std::length_error("Fallback MP4 sample limit exceeded");
    if (!samples.empty() && frame.pts < samples.back().pts)
      throw std::invalid_argument("Non-monotonic fallback frame PTS");
    if (frame.pts > std::numeric_limits<uint64_t>::max() - frame.duration)
      throw std::overflow_error("Fallback frame PTS overflow");

    const uint64_t moov_reserve = estimated_moov_bytes(samples.size() + 1u);
    if (written_bytes > max_bytes || moov_reserve > max_bytes - written_bytes)
      throw std::length_error("Fallback MP4 byte limit exceeded");
    const uint64_t remaining = max_bytes - written_bytes - moov_reserve;
    if (uint64_t(nv12.size()) + 4ull > remaining)
      throw std::length_error("Fallback MP4 byte limit exceeded");
    const size_t nal_cap = static_cast<size_t>(
        std::min<uint64_t>(remaining - 4ull, uint64_t(UINT32_MAX) - 4ull));

    const size_t reserve_hint = std::min(nal_cap, nv12.size() + nv12.size() / 64u + 256u);
    if (scratch_nal.capacity() < reserve_hint) scratch_nal.reserve(reserve_hint);
    Nal slice(scratch_nal, 0x65, nal_cap);
    slice.ue(0); slice.ue(2); slice.ue(0); slice.put(0, 4);
    slice.ue(unsigned(samples.size() % 2)); slice.put(0, 2); slice.ue(0);
    for (unsigned y = 0; y < c.height; y += 16) {
      for (unsigned x = 0; x < c.width; x += 16) {
        slice.ue(25);
        slice.align();
        for (unsigned j = 0; j < 16; ++j) {
          const size_t row = size_t(std::min(y+j, c.height-1)) * size_t(c.width);
          for (unsigned i = 0; i < 16; ++i)
            slice.byte(nv12[row + std::min(x+i, c.width-1)]);
        }
        for (unsigned plane = 0; plane < 2; ++plane)
          for (unsigned j = 0; j < 8; ++j) {
            const size_t row = size_t(c.height + std::min(y/2+j, c.height/2-1)) * size_t(c.width);
            for (unsigned i = 0; i < 16; i += 2)
              slice.byte(nv12[row + std::min(x+i, c.width-2) + plane]);
          }
      }
    }
    slice.end();
    const uint64_t frame_bytes = 4ull + uint64_t(slice.data.size());
    if (frame_bytes > remaining) throw std::length_error("Fallback MP4 byte limit exceeded");
    Boxes length;
    length.u32(uint32_t(slice.data.size()));
    write_bytes(length);
    write_bytes(slice.data);
    written_bytes += frame_bytes;
    samples.push_back({frame.pts, uint32_t(frame_bytes)});
    duration = frame.pts + frame.duration;
  }

  void finish() override {
    if (finalized || samples.empty()) throw std::runtime_error("Empty MP4");
    if (duration < samples.front().pts) throw std::runtime_error("Invalid MP4 duration");
    auto end = file.tellp();
    if (end < 0 || uint64_t(end) < start || uint64_t(end) > max_bytes)
      throw std::runtime_error("Invalid MP4 stream offset");
    Boxes b;
    b.box("moov", [&] { movie(b); });
    if (b.size() > max_bytes - uint64_t(end))
      throw std::length_error("Fallback MP4 byte limit exceeded");
    file.seekp(std::streamoff(start + 8));
    Boxes size;
    size.u64(uint64_t(end) - start);
    write_bytes(size);
    file.seekp(end);
    write_bytes(b);
    finalized = true;
    file.close();
  }
};

}  // namespace

std::unique_ptr<Encoder> make_fallback(
    const CoopRecorderConfig& c, const Path& path, uint64_t max_bytes) {
  if (c.codec != COOP_RECORDER_H264_MP4)
    throw std::runtime_error("VP9/WebM encoder unavailable");
  return std::make_unique<PcmMp4>(c, path, max_bytes);
}
}  // namespace recorder
