#define NOMINMAX
#include <windows.h>
#include <d3d11.h>
#include <d3d11_1.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <memory>
#include <vector>

extern "C" {
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_d3d11va.h>
#include <libavutil/mastering_display_metadata.h>
#include <libswscale/swscale.h>
}

using Microsoft::WRL::ComPtr;

namespace {
constexpr unsigned h264 = 0x0001;
constexpr unsigned h264_444 = 0x0004;
constexpr unsigned hevc = 0x0100;
constexpr unsigned hevc_main10 = 0x0200;
constexpr unsigned hevc_444 = 0x0400;
constexpr unsigned av1 = 0x1000;
constexpr unsigned av1_main10 = 0x2000;
constexpr unsigned av1_444 = 0x4000;
constexpr unsigned ten_bit_formats = 0xaa00;
constexpr unsigned chroma_444_formats = 0xcc04;
constexpr auto sdr_format = DXGI_FORMAT_B8G8R8A8_UNORM;
constexpr auto hdr_format = DXGI_FORMAT_R10G10B10A2_UNORM;
constexpr auto sdr_output_color = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
constexpr auto hdr_input_color = DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020;
constexpr auto hdr_output_color = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;

// DXVA_ModeAV1_VLD_Profile0 from the Windows SDK. Earlier dxguid import libraries omit it.
constexpr GUID av1_profile_zero{0xb8be4ccb, 0xcf53, 0x46ba,
    {0x8d, 0x59, 0xd6, 0xb8, 0xa6, 0xda, 0x5d, 0x2a}};

constexpr GUID hevc_main10_profile{0x107af0e0, 0xef1a, 0x4d19,
    {0xab, 0xa8, 0x67, 0xa1, 0x63, 0x07, 0x3d, 0x13}};

struct Display {
    ComPtr<IDXGIAdapter1> adapter;
    bool hdr_active = false;
};

bool hdr_display(IDXGIOutput *output) {
    ComPtr<IDXGIOutput6> modern;
    DXGI_OUTPUT_DESC1 description{};
    return SUCCEEDED(output->QueryInterface(IID_PPV_ARGS(&modern))) &&
        SUCCEEDED(modern->GetDesc1(&description)) && description.BitsPerColor >= 10 &&
        description.ColorSpace == hdr_output_color;
}

Display find_display(HWND window) {
    Display result;
    const HMONITOR monitor = window ? MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) : nullptr;
    ComPtr<IDXGIFactory1> factory;
    if (!monitor || FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) {
        return result;
    }
    for (UINT i = 0; ; ++i) {
        ComPtr<IDXGIAdapter1> adapter;
        if (FAILED(factory->EnumAdapters1(i, &adapter))) {
            break;
        }
        for (UINT j = 0; ; ++j) {
            ComPtr<IDXGIOutput> output;
            if (FAILED(adapter->EnumOutputs(j, &output))) {
                break;
            }
            DXGI_OUTPUT_DESC description{};
            if (SUCCEEDED(output->GetDesc(&description)) && description.Monitor == monitor) {
                DXGI_ADAPTER_DESC1 adapter_description{};
                if (SUCCEEDED(adapter->GetDesc1(&adapter_description)) &&
                    !(adapter_description.Flags & DXGI_ADAPTER_FLAG_SOFTWARE)) {
                    result.adapter = adapter;
                }
                result.hdr_active = hdr_display(output.Get());
                return result;
            }
        }
    }
    return result;
}

AVPixelFormat hardware_format(AVCodecContext *, const AVPixelFormat *formats) {
    for (auto candidate = formats; *candidate != AV_PIX_FMT_NONE; ++candidate) {
        if (*candidate == AV_PIX_FMT_D3D11) {
            return *candidate;
        }
    }
    return AV_PIX_FMT_NONE;
}

const AVCodec *decoder_for(AVCodecID id, bool hardware) {
    if (hardware && id == AV_CODEC_ID_AV1) {
        return avcodec_find_decoder_by_name("av1");
    }
    return avcodec_find_decoder(id);
}

bool supports_decoder(ID3D11VideoDevice *device, const GUID &profile, AVCodecID codec_id,
                      unsigned width, unsigned height, DXGI_FORMAT surface = DXGI_FORMAT_NV12) {
    const auto *codec = decoder_for(codec_id, true);
    bool accepts_device = false;
    for (int i = 0; codec; ++i) {
        const auto *configuration = avcodec_get_hw_config(codec, i);
        if (!configuration) break;
        if (configuration->device_type == AV_HWDEVICE_TYPE_D3D11VA &&
            configuration->pix_fmt == AV_PIX_FMT_D3D11) {
            accepts_device = true;
            break;
        }
    }
    BOOL supported = FALSE;
    if (!accepts_device || FAILED(device->CheckVideoDecoderFormat(&profile, surface, &supported)) || !supported) {
        return false;
    }
    D3D11_VIDEO_DECODER_DESC description{};
    description.Guid = profile;
    description.SampleWidth = width;
    description.SampleHeight = height;
    description.OutputFormat = surface;
    UINT configurations = 0;
    return SUCCEEDED(device->GetVideoDecoderConfigCount(&description, &configurations)) && configurations > 0;
}

bool supports_hdr_conversion(ID3D11VideoDevice *video, unsigned width, unsigned height) {
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC description{};
    description.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
    description.InputWidth = description.OutputWidth = width;
    description.InputHeight = description.OutputHeight = height;
    description.Usage = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
    ComPtr<ID3D11VideoProcessorEnumerator> enumerator;
    ComPtr<ID3D11VideoProcessorEnumerator1> modern;
    BOOL supported = FALSE;
    return SUCCEEDED(video->CreateVideoProcessorEnumerator(&description, &enumerator)) &&
        SUCCEEDED(enumerator.As(&modern)) &&
        SUCCEEDED(modern->CheckVideoProcessorFormatConversion(
            DXGI_FORMAT_P010, hdr_input_color, hdr_format, hdr_output_color, &supported)) &&
        supported;
}

// Keep in sync with video::PresentationCounts. None of these counters
// represents scan-out; that is controlled by the compositor and display.
struct PresentationCounts {
    uint64_t decoded = 0;
    uint64_t hardware_decoded = 0;
    uint64_t direct_gpu = 0;
    uint64_t cpu_converted = 0;
    uint64_t occluded = 0;
};

// Keep in sync with video::SubmissionTiming. Time on the calling thread,
// including driver waits. Never flush the GPU to take these measurements.
struct SubmissionTiming {
    uint64_t send_ns;
    uint64_t receive_ns;
    uint64_t render_ns;
    uint64_t present_ns;
};

template <typename Operation>
auto measure_call(SubmissionTiming *times, uint64_t SubmissionTiming::*field, Operation call) {
    if (!times) {
        return call();
    }
    const auto start = std::chrono::steady_clock::now();
    const auto result = call();
    times->*field += std::chrono::duration_cast<std::chrono::nanoseconds>(
        std::chrono::steady_clock::now() - start).count();
    return result;
}

struct Video {
    HWND window = nullptr;
    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11DeviceContext> context;
    ComPtr<IDXGISwapChain> swap_chain;
    ComPtr<ID3D11VideoDevice> video_device;
    ComPtr<ID3D11VideoContext> video_context;
    ComPtr<ID3D11VideoContext1> video_context1;
    ComPtr<ID3D11VideoProcessorEnumerator> enumerator;
    ComPtr<ID3D11VideoProcessor> processor;
    AVCodecContext *decoder = nullptr;
    AVBufferRef *hardware = nullptr;
    AVFrame *picture = av_frame_alloc();
    AVFrame *downloaded = av_frame_alloc();
    AVFrame *last_presented = av_frame_alloc();
    AVPacket *packet = av_packet_alloc();
    SwsContext *scaler = nullptr;
    std::vector<uint8_t> pixels;
    unsigned surface_width = 0;
    unsigned surface_height = 0;
    unsigned source_width = 0;
    unsigned source_height = 0;
    unsigned stream_format = h264;
    unsigned scaling = 0;
    bool hardware_decoded = false;
    bool output_pq = false;
    DXGI_FORMAT surface_format = sdr_format;
    bool output_hdr_active = false;
    HMONITOR output_monitor = nullptr;
    ULONGLONG output_refresh_at = 0;
    bool hdr_metadata_set = false;
    DXGI_HDR_METADATA_HDR10 hdr_metadata{};
    PresentationCounts counts;
    unsigned presented_width = 0;
    unsigned presented_height = 0;

    ~Video() {
        sws_freeContext(scaler);
        av_packet_free(&packet);
        av_frame_free(&downloaded);
        av_frame_free(&last_presented);
        av_frame_free(&picture);
        avcodec_free_context(&decoder);
        av_buffer_unref(&hardware);
    }

    bool initialize(HWND target_window, unsigned width, unsigned height, AVCodecID codec_id, bool use_hardware) {
        if (!last_presented || !picture || !downloaded || !packet) {
            return false;
        }
        window = target_window;
        Display display = find_display(window);
        DXGI_SWAP_CHAIN_DESC description{};
        description.BufferDesc.Format = sdr_format;
        description.SampleDesc.Count = 1;
        description.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
        description.BufferCount = 2;
        description.OutputWindow = window;
        description.Windowed = TRUE;
        description.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
        const auto create_device = [&](IDXGIAdapter *adapter, D3D_DRIVER_TYPE driver) {
            UINT flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            if (driver != D3D_DRIVER_TYPE_WARP) flags |= D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
            return D3D11CreateDeviceAndSwapChain(adapter, driver, nullptr, flags, nullptr, 0,
                D3D11_SDK_VERSION, &description, &swap_chain, &device, nullptr, &context);
        };
        if ((!display.adapter || FAILED(create_device(display.adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN))) &&
            FAILED(create_device(nullptr, D3D_DRIVER_TYPE_HARDWARE))) {
            // A display-only VM can still present CPU-decoded BGRA frames.
            // WARP supplies the swap chain, never a D3D11VA decoder.
            if (FAILED(create_device(nullptr, D3D_DRIVER_TYPE_WARP))) {
                return false;
            }
            use_hardware = false;
        }
        ComPtr<IDXGIFactory> factory;
        if (SUCCEEDED(swap_chain->GetParent(IID_PPV_ARGS(&factory)))) {
            factory->MakeWindowAssociation(window, DXGI_MWA_NO_ALT_ENTER);
        }
        device.As(&video_device);
        context.As(&video_context);
        context.As(&video_context1);
        if (!picture || !downloaded || !packet) {
            return false;
        }
        const auto *accelerated = decoder_for(codec_id, true);
        // Some virtual display drivers create a device but expose no decode
        // profiles. FFmpeg may otherwise fail only when the first frame arrives.
        if (use_hardware && video_device && video_device->GetVideoDecoderProfileCount() > 0 &&
            accelerated && open_decoder(accelerated, width, height, true)) {
            return true;
        }
        avcodec_free_context(&decoder);
        av_buffer_unref(&hardware);
        const auto *software = decoder_for(codec_id, false);
        return software && open_decoder(software, width, height, false);
    }

    bool open_decoder(const AVCodec *codec, unsigned width, unsigned height, bool use_hardware) {
        decoder = avcodec_alloc_context3(codec);
        if (!decoder) {
            return false;
        }
        decoder->width = static_cast<int>(width);
        decoder->height = static_cast<int>(height);
        // A stream's SPS can override the dimensions supplied at open.
        decoder->max_pixels = 8192LL * 8192;
        decoder->flags |= AV_CODEC_FLAG_LOW_DELAY | AV_CODEC_FLAG_COPY_OPAQUE;
        decoder->thread_count = use_hardware ? 1 : 2;
        decoder->thread_type = FF_THREAD_SLICE;
        if (use_hardware) {
            hardware = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA);
            if (!hardware) {
                return false;
            }
            auto *base = reinterpret_cast<AVHWDeviceContext *>(hardware->data);
            auto *d3d = static_cast<AVD3D11VADeviceContext *>(base->hwctx);
            d3d->device = device.Get();
            d3d->device->AddRef();
            if (av_hwdevice_ctx_init(hardware) < 0) {
                return false;
            }
            decoder->hw_device_ctx = av_buffer_ref(hardware);
            if (!decoder->hw_device_ctx) {
                return false;
            }
            decoder->get_format = hardware_format;
        }
        return avcodec_open2(decoder, codec, nullptr) == 0;
    }

    bool resize(unsigned width, unsigned height, DXGI_FORMAT format) {
        if (width == surface_width && height == surface_height && format == surface_format) {
            return true;
        }
        processor.Reset();
        enumerator.Reset();
        source_width = source_height = 0;
        context->ClearState();
        if (FAILED(swap_chain->ResizeBuffers(0, width, height, format, 0))) {
            return false;
        }
        surface_width = width;
        surface_height = height;
        surface_format = format;
        return true;
    }

    bool hdr_available_now() {
        const HMONITOR monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        const ULONGLONG time = GetTickCount64();
        if (monitor != output_monitor || time >= output_refresh_at) {
            output_monitor = monitor;
            output_hdr_active = find_display(window).hdr_active;
            output_refresh_at = time + 500;
        }
        return output_hdr_active;
    }

    bool set_output_color(bool pq) {
        if (pq == output_pq) {
            return true;
        }
        ComPtr<IDXGISwapChain3> modern;
        const auto color = pq ? hdr_output_color : sdr_output_color;
        UINT supported = 0;
        if (FAILED(swap_chain.As(&modern)) ||
            FAILED(modern->CheckColorSpaceSupport(color, &supported)) ||
            !(supported & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT) ||
            FAILED(modern->SetColorSpace1(color))) {
            return false;
        }
        output_pq = pq;
        if (!pq && hdr_metadata_set) {
            ComPtr<IDXGISwapChain4> metadata_swap;
            if (SUCCEEDED(swap_chain.As(&metadata_swap))) {
                metadata_swap->SetHDRMetaData(DXGI_HDR_METADATA_TYPE_NONE, 0, nullptr);
            }
            hdr_metadata_set = false;
        }
        return true;
    }

    void update_hdr_metadata() {
        const auto *side = av_frame_get_side_data(picture, AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
        const auto *mastering = side && side->size >= sizeof(AVMasteringDisplayMetadata) ?
            reinterpret_cast<const AVMasteringDisplayMetadata *>(side->data) : nullptr;
        ComPtr<IDXGISwapChain4> modern;
        if (!mastering || !mastering->has_primaries || !mastering->has_luminance) {
            if (hdr_metadata_set && SUCCEEDED(swap_chain.As(&modern))) {
                modern->SetHDRMetaData(DXGI_HDR_METADATA_TYPE_NONE, 0, nullptr);
                hdr_metadata_set = false;
            }
            return;
        }
        const auto scaled = [](AVRational number, double multiplier, double maximum) {
            double value = av_q2d(number) * multiplier;
            return std::isfinite(value) ? std::round(std::clamp(value, 0.0, maximum)) : 0.0;
        };
        DXGI_HDR_METADATA_HDR10 metadata{};
        for (unsigned coordinate = 0; coordinate < 2; ++coordinate) {
            metadata.RedPrimary[coordinate] = static_cast<UINT16>(scaled(mastering->display_primaries[0][coordinate], 50000, 50000));
            metadata.GreenPrimary[coordinate] = static_cast<UINT16>(scaled(mastering->display_primaries[1][coordinate], 50000, 50000));
            metadata.BluePrimary[coordinate] = static_cast<UINT16>(scaled(mastering->display_primaries[2][coordinate], 50000, 50000));
            metadata.WhitePoint[coordinate] = static_cast<UINT16>(scaled(mastering->white_point[coordinate], 50000, 50000));
        }
        metadata.MaxMasteringLuminance = static_cast<UINT>(scaled(mastering->max_luminance, 1, 10000));
        metadata.MinMasteringLuminance = static_cast<UINT>(scaled(mastering->min_luminance, 10000, 100000000));
        const auto *light = av_frame_get_side_data(picture, AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);
        if (light && light->size >= sizeof(AVContentLightMetadata)) {
            const auto *measurements = reinterpret_cast<const AVContentLightMetadata *>(light->data);
            metadata.MaxContentLightLevel = static_cast<UINT16>(std::min(measurements->MaxCLL, 65535u));
            metadata.MaxFrameAverageLightLevel = static_cast<UINT16>(std::min(measurements->MaxFALL, 65535u));
        }
        if ((!hdr_metadata_set || memcmp(&hdr_metadata, &metadata, sizeof(metadata)) != 0) &&
            SUCCEEDED(swap_chain.As(&modern)) &&
            SUCCEEDED(modern->SetHDRMetaData(DXGI_HDR_METADATA_TYPE_HDR10, sizeof(metadata), &metadata))) {
            hdr_metadata = metadata;
            hdr_metadata_set = true;
        }
    }

    RECT fit_picture(unsigned width, unsigned height, unsigned top_inset) const {
        const unsigned available_height = surface_height - top_inset;
        if (scaling == 2) {
            return {0, LONG(top_inset), LONG(surface_width), LONG(surface_height)};
        }
        const double fit = std::min(double(surface_width) / width, double(available_height) / height);
        const double ratio = scaling == 1 ? std::min(1.0, fit) : fit;
        const LONG right = std::min<LONG>(surface_width, static_cast<LONG>(width * ratio + 0.5));
        const LONG bottom = std::min<LONG>(available_height, static_cast<LONG>(height * ratio + 0.5));
        const LONG left = (surface_width - right) / 2;
        const LONG top = top_inset + (available_height - bottom) / 2;
        return {left, top, left + right, top + bottom};
    }

    bool render_gpu(ID3D11Texture2D *destination, const RECT &target, bool pq, bool bt601) {
        if (!video_device || !video_context) {
            return false;
        }
        if (!processor || source_width != picture->width || source_height != picture->height) {
            D3D11_VIDEO_PROCESSOR_CONTENT_DESC description{};
            description.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
            description.InputWidth = picture->width;
            description.InputHeight = picture->height;
            description.OutputWidth = surface_width;
            description.OutputHeight = surface_height;
            description.Usage = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
            enumerator.Reset();
            processor.Reset();
            if (FAILED(video_device->CreateVideoProcessorEnumerator(&description, &enumerator)) ||
                FAILED(video_device->CreateVideoProcessor(enumerator.Get(), 0, &processor))) {
                return false;
            }
            if (pq) {
                ComPtr<ID3D11VideoProcessorEnumerator1> modern;
                BOOL supported = FALSE;
                if (!video_context1 || FAILED(enumerator.As(&modern)) ||
                    FAILED(modern->CheckVideoProcessorFormatConversion(
                        DXGI_FORMAT_P010, hdr_input_color, hdr_format, hdr_output_color, &supported)) ||
                    !supported) {
                    processor.Reset();
                    return false;
                }
            }
            source_width = picture->width;
            source_height = picture->height;
        }

        auto *source = reinterpret_cast<ID3D11Texture2D *>(picture->data[0]);
        if (pq) {
            D3D11_TEXTURE2D_DESC description{};
            source->GetDesc(&description);
            if (description.Format != DXGI_FORMAT_P010) {
                return false;
            }
        }
        const auto slice = static_cast<UINT>(reinterpret_cast<uintptr_t>(picture->data[1]));
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC input_description{};
        input_description.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
        input_description.Texture2D.ArraySlice = slice;
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC output_description{};
        output_description.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
        ComPtr<ID3D11VideoProcessorInputView> input_view;
        ComPtr<ID3D11VideoProcessorOutputView> output_view;
        if (FAILED(video_device->CreateVideoProcessorInputView(source, enumerator.Get(), &input_description, &input_view)) ||
            FAILED(video_device->CreateVideoProcessorOutputView(destination, enumerator.Get(), &output_description, &output_view))) {
            return false;
        }
        const RECT source_rect{0, 0, picture->width, picture->height};
        const RECT surface_rect{0, 0, static_cast<LONG>(surface_width), static_cast<LONG>(surface_height)};
        if (pq) {
            video_context1->VideoProcessorSetStreamColorSpace1(processor.Get(), 0, hdr_input_color);
            video_context1->VideoProcessorSetOutputColorSpace1(processor.Get(), hdr_output_color);
        } else {
            D3D11_VIDEO_PROCESSOR_COLOR_SPACE input_color{};
            input_color.YCbCr_Matrix = !bt601;
            input_color.Nominal_Range = picture->color_range == AVCOL_RANGE_JPEG ?
                D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255 : D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235;
            D3D11_VIDEO_PROCESSOR_COLOR_SPACE output_color{};
            output_color.Nominal_Range = D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255;
            video_context->VideoProcessorSetStreamColorSpace(processor.Get(), 0, &input_color);
            video_context->VideoProcessorSetOutputColorSpace(processor.Get(), &output_color);
        }
        D3D11_VIDEO_COLOR background{};
        background.RGBA = {0, 0, 0, 1};
        video_context->VideoProcessorSetOutputBackgroundColor(processor.Get(), FALSE, &background);
        video_context->VideoProcessorSetStreamAutoProcessingMode(processor.Get(), 0, FALSE);
        video_context->VideoProcessorSetOutputTargetRect(processor.Get(), TRUE, &surface_rect);
        video_context->VideoProcessorSetStreamSourceRect(processor.Get(), 0, TRUE, &source_rect);
        video_context->VideoProcessorSetStreamDestRect(processor.Get(), 0, TRUE, &target);
        D3D11_VIDEO_PROCESSOR_STREAM stream{};
        stream.Enable = TRUE;
        stream.pInputSurface = input_view.Get();
        return SUCCEEDED(video_context->VideoProcessorBlt(processor.Get(), output_view.Get(), 0, 1, &stream));
    }

    bool render_cpu(ID3D11Texture2D *destination, const RECT &target, bool bt601) {
        const AVFrame *source = picture;
        if (picture->format == AV_PIX_FMT_D3D11) {
            av_frame_unref(downloaded);
            if (av_hwframe_transfer_data(downloaded, picture, 0) < 0) {
                return false;
            }
            source = downloaded;
        }
        const int width = target.right - target.left;
        const int height = target.bottom - target.top;
        if (width <= 0 || height <= 0) {
            return true;
        }
        scaler = sws_getCachedContext(scaler, source->width, source->height,
            static_cast<AVPixelFormat>(source->format), width, height, AV_PIX_FMT_BGRA,
            SWS_FAST_BILINEAR, nullptr, nullptr, nullptr);
        if (!scaler) {
            return false;
        }
        const int *matrix = sws_getCoefficients(bt601 ? SWS_CS_ITU601 : SWS_CS_ITU709);
        if (sws_setColorspaceDetails(scaler, matrix, picture->color_range == AVCOL_RANGE_JPEG,
            matrix, 1, 0, 1 << 16, 1 << 16) < 0) {
            return false;
        }
        const auto stride = ((width * 4 + 31) / 32) * 32;
        pixels.resize(size_t(stride) * height + 32);
        uint8_t *planes[]{pixels.data()};
        int strides[]{stride};
        if (sws_scale(scaler, source->data, source->linesize, 0, source->height,
                      planes, strides) < 0) {
            return false;
        }
        ComPtr<ID3D11RenderTargetView> target_view;
        if (FAILED(device->CreateRenderTargetView(destination, nullptr, &target_view))) {
            return false;
        }
        const float black[]{0, 0, 0, 1};
        context->ClearRenderTargetView(target_view.Get(), black);
        D3D11_BOX box{UINT(target.left), UINT(target.top), 0, UINT(target.right), UINT(target.bottom), 1};
        context->UpdateSubresource(destination, 0, &box, pixels.data(), stride, 0);
        return true;
    }

    // Hold the latest decoded source even if a minimized child HWND currently
    // has no swap-chain area. Screenshots read only this worker's decoder.
    void retain_picture() {
        presented_width = static_cast<unsigned>(picture->width);
        presented_height = static_cast<unsigned>(picture->height);
        av_frame_unref(last_presented);
        av_frame_move_ref(last_presented, picture);
    }

    int submit(const uint8_t *data, unsigned size, unsigned width, unsigned height,
               unsigned top_inset, unsigned color_hint, SubmissionTiming *times) {
        if (size > INT_MAX || av_new_packet(packet, static_cast<int>(size)) < 0) {
            return -1;
        }
        memcpy(packet->data, data, size);
        packet->opaque = reinterpret_cast<void *>(static_cast<uintptr_t>(color_hint));
        const int sent = measure_call(times, &SubmissionTiming::send_ns, [&] {
            return avcodec_send_packet(decoder, packet);
        });
        av_packet_unref(packet);
        return receive(sent, width, height, top_inset, times);
    }

    int receive(int sent, unsigned width, unsigned height, unsigned top_inset,
                SubmissionTiming *times = nullptr) {
        if (sent < 0) {
            return sent;
        }
        int frames = 0;
        while (true) {
            const int received = measure_call(times, &SubmissionTiming::receive_ns, [&] {
                return avcodec_receive_frame(decoder, picture);
            });
            if (received == AVERROR(EAGAIN) || received == AVERROR_EOF) {
                return frames;
            }
            if (received < 0) {
                return received;
            }
            const int decoded_width = picture->width;
            const int decoded_height = picture->height;
            hardware_decoded = picture->format == AV_PIX_FMT_D3D11;
            if (decoded_width > 0 && decoded_height > 0) {
                ++counts.decoded;
                if (hardware_decoded) {
                    ++counts.hardware_decoded;
                }
                const auto hint = reinterpret_cast<uintptr_t>(picture->opaque);
                const bool pq = picture->color_trc == AVCOL_TRC_SMPTE2084 ||
                    (picture->color_trc == AVCOL_TRC_UNSPECIFIED && (hint & 1));
                const bool bt601 = picture->colorspace == AVCOL_SPC_SMPTE170M ||
                    picture->colorspace == AVCOL_SPC_BT470BG ||
                    (picture->colorspace == AVCOL_SPC_UNSPECIFIED && (hint & 2));
                if (pq && !hdr_available_now()) {
                    av_frame_unref(picture);
                    return -5;
                }
                if (picture->color_trc == AVCOL_TRC_ARIB_STD_B67 ||
                    (!pq && (picture->color_primaries == AVCOL_PRI_BT2020 ||
                    picture->colorspace == AVCOL_SPC_BT2020_NCL || picture->colorspace == AVCOL_SPC_BT2020_CL)) ||
                    (pq && (!(stream_format & ten_bit_formats) || !hardware_decoded ||
                    picture->color_range == AVCOL_RANGE_JPEG ||
                    (picture->color_primaries != AVCOL_PRI_UNSPECIFIED && picture->color_primaries != AVCOL_PRI_BT2020) ||
                    (picture->colorspace != AVCOL_SPC_UNSPECIFIED && picture->colorspace != AVCOL_SPC_BT2020_NCL)))) {
                    av_frame_unref(picture);
                    return -6;
                }
                if (!width || height <= top_inset) {
                    retain_picture();
                    ++frames;
                    continue;
                }
                const auto render_start = times ? std::chrono::steady_clock::now()
                                                : std::chrono::steady_clock::time_point{};
                ComPtr<ID3D11Texture2D> back_buffer;
                if (!resize(width, height, pq ? hdr_format : sdr_format) ||
                    !set_output_color(pq) ||
                    FAILED(swap_chain->GetBuffer(0, IID_PPV_ARGS(&back_buffer)))) {
                    av_frame_unref(picture);
                    return pq ? -6 : -2;
                }
                const RECT target = fit_picture(decoded_width, decoded_height, top_inset);
                bool direct_gpu = false;
                if (pq) {
                    if (!render_gpu(back_buffer.Get(), target, true, false)) {
                        av_frame_unref(picture);
                        return -6;
                    }
                    update_hdr_metadata();
                    direct_gpu = true;
                } else {
                    direct_gpu = hardware_decoded && render_gpu(back_buffer.Get(), target, false, bt601);
                    if (!direct_gpu && !render_cpu(back_buffer.Get(), target, bt601)) {
                        av_frame_unref(picture);
                        return -3;
                    }
                }
                if (times) {
                    times->render_ns += std::chrono::duration_cast<std::chrono::nanoseconds>(
                        std::chrono::steady_clock::now() - render_start).count();
                }
                const auto presented = measure_call(times, &SubmissionTiming::present_ns, [&] {
                    return swap_chain->Present(0, 0);
                });
                if (FAILED(presented)) {
                    av_frame_unref(picture);
                    return -4;
                }
                if (presented == DXGI_STATUS_OCCLUDED) {
                    ++counts.occluded;
                } else if (direct_gpu) {
                    ++counts.direct_gpu;
                } else {
                    ++counts.cpu_converted;
                }
                retain_picture();
                ++frames;
            }
            av_frame_unref(picture);
        }
    }
};
}

extern "C" Video *df_video_open(HWND window, unsigned width, unsigned height, unsigned format, int hardware) {
    AVCodecID codec = AV_CODEC_ID_H264;
    if (format & 0xF000) {
        codec = AV_CODEC_ID_AV1;
    } else if (format & 0x0F00) {
        codec = AV_CODEC_ID_HEVC;
    }
    auto video = std::make_unique<Video>();
    video->stream_format = format;
    // FFmpeg 8.1's D3D11VA decoders offer 4:2:0 only. SDR 4:4:4 uses software
    // decode and the same GPU presenter so its chroma is never downsampled.
    if (!video->initialize(window, width, height, codec, hardware != 0 && !(format & chroma_444_formats))) {
        return nullptr;
    }
    return video.release();
}

extern "C" int df_video_submit(Video *video, const uint8_t *data, unsigned size, unsigned width,
                               unsigned height, unsigned top_inset, unsigned color_hint,
                               SubmissionTiming *times) {
    if (times) {
        *times = {};
    }
    return video->submit(data, size, width, height, top_inset, color_hint, times);
}

extern "C" int df_video_finish(Video *video, unsigned width, unsigned height, unsigned top_inset) {
    return video->receive(avcodec_send_packet(video->decoder, nullptr), width, height, top_inset);
}

extern "C" int df_video_hardware(const Video *video) {
    return video->hardware_decoded;
}

extern "C" void df_video_configure(Video *video, unsigned scaling, int gaming) {
    video->scaling = scaling;
    ComPtr<IDXGIDevice1> device;
    if (SUCCEEDED(video->device.As(&device))) {
        device->SetMaximumFrameLatency(gaming ? 1u : 3u);
    }
}

// Probe the presented picture itself, not the HWND (which can be hidden or
// letterboxed). Use sparse luma samples, never allocate a full RGBA snapshot.
extern "C" int df_video_is_black(Video *video) {
    const auto *frame = video->last_presented;
    if (!frame || frame->width < 64 || frame->height < 36) return 0;
    const bool full = frame->color_range == AVCOL_RANGE_JPEG;
    if (frame->format == AV_PIX_FMT_D3D11) {
        av_frame_unref(video->downloaded);
        if (av_hwframe_transfer_data(video->downloaded, frame, 0) < 0) return 0;
        frame = video->downloaded;
    }
    int shift = 0;
    bool wide = false;
    switch (frame->format) {
        case AV_PIX_FMT_NV12:
        case AV_PIX_FMT_YUV444P:
        case AV_PIX_FMT_YUV420P: break;
        case AV_PIX_FMT_P010LE: wide = true; shift = 8; break;
        case AV_PIX_FMT_YUV444P10LE:
        case AV_PIX_FMT_YUV420P10LE: wide = true; shift = 2; break;
        default: return 0;
    }
    if (!frame->data[0]) return 0;
    for (int y = 0; y < 54; ++y) {
        const auto *row = frame->data[0] + ((2*y+1)*frame->height/108)*frame->linesize[0];
        for (int x = 0; x < 96; ++x) {
            const int col = (2*x+1)*frame->width/192;
            int luma = wide ? (reinterpret_cast<const uint16_t *>(row)[col] >> shift) : row[col];
            if (luma > (full ? 3 : 19)) return 0;
        }
    }
    return 1;
}

extern "C" int df_video_snapshot(Video *video, uint8_t *pixels, unsigned width, unsigned height) {
    const auto *frame = video->last_presented;
    if (!pixels || !width || !height || width > 8192 || height > 8192 ||
        frame->width != int(width) || frame->height != int(height)) {
        return 0;
    }
    const AVFrame *source = frame;
    if (frame->format == AV_PIX_FMT_D3D11) {
        av_frame_unref(video->downloaded);
        if (av_hwframe_transfer_data(video->downloaded, frame, 0) < 0) {
            return 0;
        }
        source = video->downloaded;
    }
    auto *converter = sws_getContext(width, height, static_cast<AVPixelFormat>(source->format),
        width, height, AV_PIX_FMT_RGBA, SWS_BILINEAR, nullptr, nullptr, nullptr);
    if (!converter) {
        return 0;
    }
    const bool bt601 = frame->colorspace == AVCOL_SPC_SMPTE170M ||
        frame->colorspace == AVCOL_SPC_BT470BG;
    const int *matrix = sws_getCoefficients(video->output_pq ? SWS_CS_BT2020 :
        (bt601 ? SWS_CS_ITU601 : SWS_CS_ITU709));
    sws_setColorspaceDetails(converter, matrix, frame->color_range == AVCOL_RANGE_JPEG,
        matrix, 1, 0, 1 << 16, 1 << 16);
    uint8_t *planes[4] = {pixels};
    int strides[4] = {int(width * 4)};
    const int rows = sws_scale(converter, source->data, source->linesize,
                               0, height, planes, strides);
    sws_freeContext(converter);
    return rows == int(height);
}

extern "C" void df_video_presented_size(const Video *video, unsigned *width, unsigned *height) {
    *width = video->presented_width;
    *height = video->presented_height;
}

extern "C" void df_video_presentation_counts(const Video *video, PresentationCounts *counts) {
    *counts = video->counts;
}

extern "C" unsigned df_video_adapter_id(const Video *video) {
    ComPtr<IDXGIDevice> device;
    ComPtr<IDXGIAdapter> adapter;
    DXGI_ADAPTER_DESC description{};
    if (FAILED(video->device.As(&device)) || FAILED(device->GetAdapter(&adapter)) ||
        FAILED(adapter->GetDesc(&description))) {
        return 0;
    }
    return (description.VendorId << 16) | (description.DeviceId & 0xffff);
}

extern "C" int df_video_wait_gpu(Video *video, unsigned timeout_ms) {
    ComPtr<ID3D11Query> fence;
    D3D11_QUERY_DESC description{D3D11_QUERY_EVENT, 0};
    if (FAILED(video->device->CreateQuery(&description, &fence))) {
        return -1;
    }
    video->context->End(fence.Get());
    video->context->Flush();
    const ULONGLONG start = GetTickCount64();
    do {
        BOOL completed = FALSE;
        const HRESULT result = video->context->GetData(fence.Get(), &completed, sizeof(completed), 0);
        if (FAILED(result)) {
            return -1;
        }
        if (result == S_OK && completed) {
            return 0;
        }
        Sleep(1);
    } while (GetTickCount64() - start < timeout_ms);
    return -2;
}

struct DisplayCapabilities {
    int sdr_formats;
    int sdr_444_formats;
    int hdr10_formats;
    int hdr_active;
};

extern "C" DisplayCapabilities df_video_display_capabilities(HWND window, unsigned width, unsigned height) {
    Display display = find_display(window);
    DisplayCapabilities choices{h264, 0, 0, display.hdr_active};
    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11VideoDevice> video_device;
    const auto create_device = [&](IDXGIAdapter *adapter) {
        return D3D11CreateDevice(adapter, adapter ? D3D_DRIVER_TYPE_UNKNOWN : D3D_DRIVER_TYPE_HARDWARE, nullptr,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            nullptr, 0, D3D11_SDK_VERSION, &device, nullptr, nullptr);
    };
    if (!width || !height || (FAILED(create_device(display.adapter.Get())) &&
        (!display.adapter || FAILED(create_device(nullptr))))) {
        return choices;
    }
    UINT render_formats = 0;
    if (window && std::max(width, height) <= 1920 && std::min(width, height) <= 1080 &&
        SUCCEEDED(device->CheckFormatSupport(sdr_format, &render_formats)) &&
        (render_formats & D3D11_FORMAT_SUPPORT_RENDER_TARGET)) {
        if (decoder_for(AV_CODEC_ID_H264, false)) choices.sdr_444_formats |= h264_444;
        if (decoder_for(AV_CODEC_ID_HEVC, false)) choices.sdr_444_formats |= hevc_444;
        if (decoder_for(AV_CODEC_ID_AV1, false)) choices.sdr_444_formats |= av1_444;
    }
    if (FAILED(device.As(&video_device))) {
        return choices;
    }
    if (supports_decoder(video_device.Get(), D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, AV_CODEC_ID_HEVC, width, height)) {
        choices.sdr_formats |= hevc;
    }
    if (supports_decoder(video_device.Get(), av1_profile_zero, AV_CODEC_ID_AV1, width, height)) {
        choices.sdr_formats |= av1;
    }
    if (display.hdr_active && supports_hdr_conversion(video_device.Get(), width, height)) {
        if (supports_decoder(video_device.Get(), hevc_main10_profile, AV_CODEC_ID_HEVC, width, height, DXGI_FORMAT_P010)) {
            choices.hdr10_formats |= hevc_main10;
        }
        if (supports_decoder(video_device.Get(), av1_profile_zero, AV_CODEC_ID_AV1, width, height, DXGI_FORMAT_P010)) {
            choices.hdr10_formats |= av1_main10;
        }
    }
    return choices;
}

extern "C" int df_video_formats(unsigned width, unsigned height) {
    return df_video_display_capabilities(nullptr, width, height).sdr_formats;
}

extern "C" void df_video_reset(Video *video) {
    avcodec_flush_buffers(video->decoder);
}

extern "C" void df_video_close(Video *video) {
    delete video;
}
