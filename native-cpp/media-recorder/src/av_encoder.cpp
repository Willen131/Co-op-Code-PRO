#include "recorder.hpp"

#ifdef COOP_HAS_LIBAV
extern "C" {
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/hwcontext.h>
}

#include <cstring>
#include <stdexcept>

namespace recorder {
namespace {
void check(int result) {
  if (result < 0) {
    char message[AV_ERROR_MAX_STRING_SIZE]{};
    av_strerror(result, message, sizeof message);
    throw std::runtime_error(message);
  }
}

template<class T> T* require(T* p) {
  if (!p) throw std::runtime_error("libav resource unavailable");
  return p;
}

class AvEncoder final : public Encoder {
  AVFormatContext* container = nullptr;
  AVCodecContext* codec = nullptr;
  AVBufferRef* device = nullptr;
  AVStream* stream = nullptr;
  AVPacket* packet = nullptr;
  AVFrame* pixels = nullptr;
  AVFrame* surface = nullptr;
  size_t expected_nv12_bytes = 0;

  void packets(AVFrame* frame) {
    check(avcodec_send_frame(codec, frame));
    for (;;) {
      int result = avcodec_receive_packet(codec, packet);
      if (result == AVERROR_EOF || result == AVERROR(EAGAIN)) return;
      check(result);
      struct PacketGuard {
        AVPacket* pkt;
        ~PacketGuard() noexcept { if (pkt) av_packet_unref(pkt); }
      } guard{packet};
      if (!packet->duration && codec->framerate.num > 0)
        packet->duration = 1000000 / codec->framerate.num;
      av_packet_rescale_ts(packet, codec->time_base, stream->time_base);
      packet->stream_index = stream->index;
      check(av_interleaved_write_frame(container, packet));
    }
  }

 public:
  AvEncoder() = default;
  AvEncoder(const AvEncoder&) = delete;
  AvEncoder& operator=(const AvEncoder&) = delete;
  ~AvEncoder() noexcept override {
    av_frame_free(&surface);
    av_frame_free(&pixels);
    av_packet_free(&packet);
    avcodec_free_context(&codec);
    av_buffer_unref(&device);
    if (container) {
      avio_closep(&container->pb);
      avformat_free_context(container);
    }
  }

  void open(const CoopRecorderConfig& c, const Path& path, bool vaapi, bool v4l2) {
    if (!checked_nv12_bytes(c.width, c.height, expected_nv12_bytes) || !c.fps)
      throw std::invalid_argument("Invalid libav encoder configuration");
    bool vp9 = c.codec == COOP_RECORDER_VP9_WEBM;
    const char* name = vaapi ? (vp9 ? "vp9_vaapi" : "h264_vaapi")
                     : v4l2 ? (vp9 ? "vp9_v4l2m2m" : "h264_v4l2m2m") : "libvpx-vp9";
    auto* encoder = require(avcodec_find_encoder_by_name(name));
    check(avformat_alloc_output_context2(&container, nullptr, vp9 ? "webm" : "mp4", path.c_str()));
    stream = require(avformat_new_stream(container, nullptr));
    codec = require(avcodec_alloc_context3(encoder));
    codec->width = int(c.width);
    codec->height = int(c.height);
    codec->bit_rate = c.bitrate_bps;
    codec->gop_size = int(c.fps * 2);
    codec->max_b_frames = 0;
    codec->time_base = {1, 1000000};
    codec->framerate = {int(c.fps), 1};
    codec->pix_fmt = vaapi ? AV_PIX_FMT_VAAPI : v4l2 ? AV_PIX_FMT_NV12 : AV_PIX_FMT_YUV420P;
    if (container->oformat->flags & AVFMT_GLOBALHEADER) codec->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
    if (vaapi) {
      check(av_hwdevice_ctx_create(&device, AV_HWDEVICE_TYPE_VAAPI, "/dev/dri/renderD128", nullptr, 0));
      codec->hw_frames_ctx = require(av_hwframe_ctx_alloc(device));
      auto* pool = reinterpret_cast<AVHWFramesContext*>(codec->hw_frames_ctx->data);
      pool->format = AV_PIX_FMT_VAAPI;
      pool->sw_format = AV_PIX_FMT_NV12;
      pool->width = codec->width;
      pool->height = codec->height;
      pool->initial_pool_size = 8;
      check(av_hwframe_ctx_init(codec->hw_frames_ctx));
      surface = require(av_frame_alloc());
    }
    check(avcodec_open2(codec, encoder, nullptr));
    check(avcodec_parameters_from_context(stream->codecpar, codec));
    stream->time_base = codec->time_base;
    stream->avg_frame_rate = codec->framerate;
    check(avio_open(&container->pb, path.c_str(), AVIO_FLAG_WRITE));
    check(avformat_write_header(container, nullptr));
    packet = require(av_packet_alloc());
    pixels = require(av_frame_alloc());
    pixels->format = vaapi ? AV_PIX_FMT_NV12 : codec->pix_fmt;
    pixels->width = codec->width;
    pixels->height = codec->height;
    check(av_frame_get_buffer(pixels, 32));
  }

  void write(const Frame& frame, const Bytes& nv12) override {
    if (nv12.size() != expected_nv12_bytes)
      throw std::invalid_argument("NV12 frame size mismatch");
    if (frame.pts > uint64_t(std::numeric_limits<int64_t>::max()))
      throw std::overflow_error("Timestamp exceeds int64 range");
    check(av_frame_make_writable(pixels));
    const size_t w = size_t(codec->width), h = size_t(codec->height);
    if (!pixels->data[0] || !pixels->data[1] || pixels->linesize[0] < codec->width ||
        (pixels->format == AV_PIX_FMT_NV12
             ? pixels->linesize[1] < codec->width
             : (!pixels->data[2] || pixels->linesize[1] < codec->width / 2 ||
                pixels->linesize[2] < codec->width / 2)))
      throw std::runtime_error("Invalid libav frame plane layout");
    for (size_t y = 0; y < h; ++y)
      std::memcpy(pixels->data[0] + size_t(pixels->linesize[0]) * y, &nv12[y * w], w);
    for (size_t y = 0; y < h / 2u; ++y) {
      const auto* row = &nv12[(h + y) * w];
      auto* u = pixels->data[1] + size_t(pixels->linesize[1]) * y;
      if (pixels->format == AV_PIX_FMT_NV12) {
        std::memcpy(u, row, w);
      } else {
        auto* v = pixels->data[2] + size_t(pixels->linesize[2]) * y;
        for (size_t x = 0; x < w / 2u; ++x) {
          u[x] = row[2u * x];
          v[x] = row[2u * x + 1u];
        }
      }
    }
    if (surface) {
      av_frame_unref(surface);
      check(av_hwframe_get_buffer(codec->hw_frames_ctx, surface, 0));
      check(av_hwframe_transfer_data(surface, pixels, 0));
    }
    auto* input = surface ? surface : pixels;
    input->pts = int64_t(frame.pts);
    packets(input);
  }
  void finish() override {
    packets(nullptr);
    check(av_write_trailer(container));
    check(avio_closep(&container->pb));
  }
};
}  // namespace

std::unique_ptr<Encoder> make_av_encoder(
    const CoopRecorderConfig& c, const Path& path, bool vaapi, bool v4l2) {
  auto encoder = std::make_unique<AvEncoder>();
  encoder->open(c, path, vaapi, v4l2);
  return encoder;
}
}  // namespace recorder
#endif
