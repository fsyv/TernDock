#include "Limelight-internal.h"
#include <stddef.h>
#include <stdlib.h>
#include <string.h>

#undef StreamConfig
#undef MicPortNumber
#undef EncryptionFeaturesEnabled

typedef struct DeskFerryCallbacks {
    int (*video_setup)(void*, int, int, int, int);
    int (*video)(void*, int, int, uint32_t, uint64_t, uint64_t, uint16_t, uint8_t,
                 int, const uint8_t*, size_t);
    int (*audio_setup)(void*, int, int, int, int, int, const uint8_t*);
    void (*audio)(void*, const uint8_t*, size_t);
    void (*status)(void*, int, int, int);
    void (*cursor)(void*, uint8_t, uint32_t, uint16_t, uint16_t, int16_t, int16_t,
                   const uint8_t*, size_t);
    void (*clipboard)(void*, uint8_t, const uint8_t*, size_t, uint64_t, uint64_t, uint32_t);
    void (*clipboard_raw)(void*, const uint8_t*, size_t);
    void (*rumble)(void*, uint16_t, uint16_t, uint16_t);
    void (*rumble_triggers)(void*, uint16_t, uint16_t, uint16_t);
} DeskFerryCallbacks;

typedef struct DeskFerryConfig {
    const char* host;
    const char* app_version;
    const char* gfe_version;
    const char* rtsp_url;
    uint32_t server_codec_modes;
    int width;
    int height;
    int fps;
    int bitrate_kbps;
    uint8_t remote_input_key[16];
    uint8_t remote_input_iv[16];
    int audio;
    int video_formats;
    int microphone;
    int video_fec_percentage;
} DeskFerryConfig;

typedef struct DeskFerryStream {
    ML_CONNECTION_CONTEXT core;
    DeskFerryCallbacks callbacks;
    void* user;
    uint8_t* video_data;
    size_t video_capacity;
    int audio;
    bool microphone_open;
    bool microphone_active;
} DeskFerryStream;

static DeskFerryStream* active_stream(void) {
    PML_CONNECTION_CONTEXT core = LiGetThreadConnectionContext();
    return core && core != LiGetGlobalConnectionContextPtr() ? (DeskFerryStream*)core : NULL;
}

static int setup_video(int format, int width, int height, int fps, void* context, int flags) {
    DeskFerryStream* stream = context;
    (void) flags;
    return stream->callbacks.video_setup(stream->user, format, width, height, fps);
}

static int submit_video(PDECODE_UNIT unit) {
    DeskFerryStream* stream = active_stream();
    if (!stream || unit->fullLength <= 0) {
        return DR_NEED_IDR;
    }

    size_t length = (size_t) unit->fullLength;
    if (length > stream->video_capacity) {
        uint8_t* resized = realloc(stream->video_data, length);
        if (!resized) {
            return DR_NEED_IDR;
        }
        stream->video_data = resized;
        stream->video_capacity = length;
    }

    size_t offset = 0;
    for (PLENTRY entry = unit->bufferList; entry != NULL; entry = entry->next) {
        if (entry->length <= 0 || (size_t) entry->length > length - offset) {
            return DR_NEED_IDR;
        }
        memcpy(stream->video_data + offset, entry->data, (size_t) entry->length);
        offset += (size_t) entry->length;
    }
    if (offset != length) {
        return DR_NEED_IDR;
    }

    return stream->callbacks.video(stream->user, unit->frameNumber, unit->frameType,
        unit->presentationTimeMs, unit->receiveTimeMs, unit->enqueueTimeMs,
        unit->frameHostProcessingLatency, unit->colorspace, unit->hdrActive,
        stream->video_data, length) ? DR_OK : DR_NEED_IDR;
}

static int setup_audio(int configuration, const POPUS_MULTISTREAM_CONFIGURATION opus, void* context, int flags) {
    DeskFerryStream* stream = context;
    (void) configuration;
    (void) flags;
    if (!stream->audio) {
        return 0;
    }
    return stream->callbacks.audio_setup(stream->user, opus->sampleRate, opus->channelCount,
        opus->streams, opus->coupledStreams, opus->samplesPerFrame, opus->mapping);
}

static void submit_audio(char* data, int length) {
    DeskFerryStream* stream = active_stream();
    if (stream && stream->audio && length >= 0) {
        stream->callbacks.audio(stream->user, (const uint8_t*) data, (size_t) length);
    }
}

static void emit_status(int event, int argument, int detail) {
    DeskFerryStream* stream = active_stream();
    if (stream) {
        stream->callbacks.status(stream->user, event, argument, detail);
    }
}

static void stage_started(int stage) { emit_status(1, stage, 0); }
static void stage_completed(int stage) { emit_status(2, stage, 0); }
static void stage_failed(int stage, int error) { emit_status(3, stage, error); }
static void connection_started(void) { emit_status(4, 0, 0); }
static void connection_terminated(int error) { emit_status(5, error, 0); }
static void quality_changed(int quality) { emit_status(6, quality, 0); }
static void resolution_changed(uint32_t width, uint32_t height) { emit_status(7, (int)width, (int)height); }

static void cursor_update(const LI_CURSOR_UPDATE* update) {
    DeskFerryStream* stream = active_stream();
    if (stream) {
        stream->callbacks.cursor(stream->user, update->flags, update->shapeId, update->width,
            update->height, update->hotspotX, update->hotspotY, update->pixels, update->pixelDataLength);
    }
}

static void clipboard_item(const LI_CLIPBOARD_ITEM* item) {
    DeskFerryStream* stream = active_stream();
    if (stream) {
        stream->callbacks.clipboard(stream->user, item->type, item->data, item->length,
            item->itemId, item->contentHash, item->flags);
    }
}

static void clipboard_data(const uint8_t* data, uint32_t length) {
    DeskFerryStream* stream = active_stream();
    if (stream) {
        stream->callbacks.clipboard_raw(stream->user, data, length);
    }
}

static void rumble(uint16_t controller, uint16_t low_frequency, uint16_t high_frequency) {
    DeskFerryStream* stream = active_stream();
    if (stream) {
        stream->callbacks.rumble(stream->user, controller, low_frequency, high_frequency);
    }
}

static void rumble_triggers(uint16_t controller, uint16_t left, uint16_t right) {
    DeskFerryStream* stream = active_stream();
    if (stream) {
        stream->callbacks.rumble_triggers(stream->user, controller, left, right);
    }
}

DeskFerryStream* deskferry_stream_new(DeskFerryCallbacks callbacks, void* user) {
    DeskFerryStream* stream = calloc(1, sizeof(*stream));
    if (stream) {
        stream->callbacks = callbacks;
        stream->user = user;
    }
    return stream;
}

int deskferry_stream_start(DeskFerryStream* stream, const DeskFerryConfig* config) {
    SERVER_INFORMATION server = {0};
    server.address = config->host;
    server.serverInfoAppVersion = config->app_version;
    server.serverInfoGfeVersion = config->gfe_version;
    server.rtspSessionUrl = config->rtsp_url;
    server.serverCodecModeSupport = (int) config->server_codec_modes;

    STREAM_CONFIGURATION request = {0};
    LiInitializeStreamConfiguration(&request);
    request.width = config->width;
    request.height = config->height;
    request.fps = config->fps;
    request.bitrate = config->bitrate_kbps;
    request.packetSize = 1024;
    request.streamingRemotely = STREAM_CFG_AUTO;
    request.audioConfiguration = AUDIO_CONFIGURATION_STEREO;
    request.supportedVideoFormats = config->video_formats;
    request.colorSpace = COLORSPACE_REC_709;
    request.encryptionFlags = ENCFLG_ALL;
    request.enableMic = config->microphone != 0;
    request.videoFecPercentage = config->video_fec_percentage;
    memcpy(request.remoteInputAesKey, config->remote_input_key, sizeof(request.remoteInputAesKey));
    memcpy(request.remoteInputAesIv, config->remote_input_iv, sizeof(request.remoteInputAesIv));
    stream->audio = config->audio;

    CONNECTION_LISTENER_CALLBACKS events = {0};
    events.stageStarting = stage_started;
    events.stageComplete = stage_completed;
    events.stageFailed = stage_failed;
    events.connectionStarted = connection_started;
    events.connectionTerminated = connection_terminated;
    events.connectionStatusUpdate = quality_changed;
    events.resolutionChanged = resolution_changed;
    events.cursorUpdate = cursor_update;
    events.clipboardItemReceived = clipboard_item;
    events.clipboardDataReceived = clipboard_data;
    events.rumble = rumble;
    events.rumbleTriggers = rumble_triggers;

    DECODER_RENDERER_CALLBACKS video = {0};
    video.setup = setup_video;
    video.submitDecodeUnit = submit_video;
    AUDIO_RENDERER_CALLBACKS audio = {0};
    audio.init = setup_audio;
    audio.decodeAndPlaySample = submit_audio;

    PML_CONNECTION_CONTEXT prior = LiGetThreadConnectionContext();
    int result = LiStartConnectionCtx(&stream->core, &server, &request, &events, &video,
        &audio, stream, 0, stream, 0);
    LiSetThreadConnectionContext(prior);
    return result;
}

void deskferry_stream_stop(DeskFerryStream* stream) {
    PML_CONNECTION_CONTEXT prior = LiGetThreadConnectionContext();
    LiSetThreadConnectionContext(&stream->core);
    if (stream->microphone_open) {
        stream->microphone_active = false;
        destroyMicrophoneStreamCtx(&stream->core.micContext);
        stream->microphone_open = false;
    }
    LiStopConnectionCtx(&stream->core);
    LiSetThreadConnectionContext(prior);
}

void deskferry_stream_free(DeskFerryStream* stream) {
    free(stream->video_data);
    free(stream);
}

void* deskferry_stream_enter_scope(DeskFerryStream* stream) {
    PML_CONNECTION_CONTEXT prior = LiGetThreadConnectionContext();
    LiSetThreadConnectionContext(&stream->core);
    return prior;
}

void deskferry_stream_leave_scope(void* prior) {
    LiSetThreadConnectionContext(prior);
}

int deskferry_stream_mouse_position(DeskFerryStream* stream, short x, short y, short width, short height) {
    return LiSendMousePositionEventCtx(&stream->core.inputContext, x, y, width, height);
}

int deskferry_stream_mouse_move(DeskFerryStream* stream, short x, short y) {
    return LiSendMouseMoveEventCtx(&stream->core.inputContext, x, y);
}

int deskferry_stream_mouse_button(DeskFerryStream* stream, int button, int down) {
    return LiSendMouseButtonEventCtx(&stream->core.inputContext,
        down ? BUTTON_ACTION_PRESS : BUTTON_ACTION_RELEASE, button);
}

int deskferry_stream_scroll(DeskFerryStream* stream, short vertical, short horizontal) {
    int result = vertical == 0 ? 0 : LiSendHighResScrollEventCtx(&stream->core.inputContext, vertical);
    if (result == 0 && horizontal != 0) {
        result = LiSendHighResHScrollEventCtx(&stream->core.inputContext, horizontal);
    }
    return result;
}

int deskferry_stream_key(DeskFerryStream* stream, uint16_t vk, int down, uint8_t modifiers, uint8_t flags) {
    return LiSendKeyboardEvent2Ctx(&stream->core.inputContext, (short)(0x8000u | (vk & 0xffu)),
        down ? KEY_ACTION_DOWN : KEY_ACTION_UP, (char) modifiers, (char) flags);
}

int deskferry_stream_text(DeskFerryStream* stream, const char* data, unsigned int length) {
    return LiSendUtf8TextEventCtx(&stream->core.inputContext, data, length);
}

int deskferry_stream_gamepad_arrival(DeskFerryStream* stream, uint8_t slot, uint16_t mask) {
    const uint32_t buttons = UP_FLAG | DOWN_FLAG | LEFT_FLAG | RIGHT_FLAG |
        PLAY_FLAG | BACK_FLAG | LS_CLK_FLAG | RS_CLK_FLAG | LB_FLAG | RB_FLAG |
        A_FLAG | B_FLAG | X_FLAG | Y_FLAG;
    const uint16_t capabilities = LI_CCAP_ANALOG_TRIGGERS | LI_CCAP_RUMBLE;
    return LiSendControllerArrivalEventCtx(&stream->core.inputContext, slot, mask,
        LI_CTYPE_XBOX, buttons, capabilities);
}

int deskferry_stream_gamepad_state(DeskFerryStream* stream, uint8_t slot, uint16_t mask,
        uint16_t buttons, uint8_t left_trigger, uint8_t right_trigger,
        int16_t left_x, int16_t left_y, int16_t right_x, int16_t right_y) {
    return LiSendMultiControllerEventCtx(&stream->core.inputContext, slot, (short)mask,
        buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y);
}

int deskferry_stream_microphone_info(const DeskFerryStream* stream) {
    if (!stream->core.StreamConfig.enableMic || stream->core.MicPortNumber == 0) {
        return 0;
    }
    return stream->core.EncryptionFeaturesEnabled & SS_ENC_MICROPHONE ? 3 : 1;
}

int deskferry_stream_microphone_start(DeskFerryStream* stream) {
    if (deskferry_stream_microphone_info(stream) == 0) {
        return -2;
    }
    if (!stream->microphone_open) {
        int result = initializeMicrophoneStreamCtx(&stream->core.micContext, &stream->core);
        if (result != 0) {
            return result;
        }
        if (!stream->core.micContext.micAddrValid) {
            destroyMicrophoneStreamCtx(&stream->core.micContext);
            return -2;
        }
        stream->microphone_open = true;
    }
    stream->microphone_active = true;
    return 0;
}

int deskferry_stream_microphone_stop(DeskFerryStream* stream) {
    // Preserve the UDP endpoint and sequence across local mute/unmute.
    stream->microphone_active = false;
    return 0;
}

int deskferry_stream_microphone_opus(DeskFerryStream* stream, const uint8_t* data, int length) {
    if (!stream->microphone_active) {
        return -2;
    }
    int sent = sendMicrophoneOpusDataCtx(&stream->core.micContext, data, length);
    return sent < 0 ? sent : 0;
}

int deskferry_stream_clipboard_owner(DeskFerryStream* stream, int owner) {
    PML_CONTROL_STREAM_CONTEXT control = &stream->core.controlContext;
    if (!owner) {
        return LiUnbindClipboardSessionCtx(control);
    }
    int result = LiBindClipboardSessionCtx(control);
    if (result == 0) {
        result = LiRequestClipboardSnapshotCtx(control);
    }
    return result;
}

int deskferry_stream_clipboard_item(DeskFerryStream* stream, uint8_t type, const uint8_t* data, uint32_t length) {
    LI_CLIPBOARD_ITEM item = {0};
    item.type = type;
    item.data = data;
    item.length = length;
    item.mimeType = type == LI_CLIPBOARD_ITEM_TYPE_TEXT ? "text/plain;charset=utf-8" : "image/png";
    return LiSendClipboardItemCtx(&stream->core.controlContext, &item);
}

int deskferry_stream_clipboard_raw(DeskFerryStream* stream, const uint8_t* data, int length) {
    return LiSendClipboardDataCtx(&stream->core.controlContext, data, length);
}

uint32_t deskferry_stream_host_features(DeskFerryStream* stream) {
    PML_CONNECTION_CONTEXT prior = LiGetThreadConnectionContext();
    LiSetThreadConnectionContext(&stream->core);
    uint32_t flags = LiGetHostFeatureFlags();
    LiSetThreadConnectionContext(prior);
    return flags;
}

int deskferry_stream_cursor_mode(DeskFerryStream* stream, int local) {
    PML_CONNECTION_CONTEXT prior = LiGetThreadConnectionContext();
    LiSetThreadConnectionContext(&stream->core);
    int result = LiSetCursorMode(local ? LI_CURSOR_MODE_LOCAL : LI_CURSOR_MODE_VIDEO);
    LiSetThreadConnectionContext(prior);
    return result;
}

void deskferry_stream_request_keyframe(DeskFerryStream* stream) {
    LiRequestIdrFrameCtx(&stream->core.controlContext);
}

int deskferry_stream_set_bitrate(DeskFerryStream* stream, int kbps) {
    return LiSendStreamBitrateCtx(&stream->core.controlContext, kbps);
}

int deskferry_stream_set_framerate(DeskFerryStream* stream, float fps) {
    return LiSendStreamFramerateCtx(&stream->core.controlContext, fps);
}

int deskferry_stream_set_resolution(DeskFerryStream* stream, int width, int height) {
    return LiRequestResolutionChangeCtx(&stream->core.controlContext, width, height);
}

typedef struct DeskFerryNetworkStats {
    uint64_t video_bytes;
    double video_frame_loss_percent;
    uint32_t control_rtt_ms;
    uint32_t control_rtt_variance_ms;
    int has_rtt;
    uint32_t fec_sequence;
    uint32_t fec_data_packets;
    uint32_t fec_missing_packets;
    int has_fec_feedback;
} DeskFerryNetworkStats;

DeskFerryNetworkStats deskferry_stream_network_stats(DeskFerryStream* stream) {
    DeskFerryNetworkStats stats = {0};
    PML_CONNECTION_CONTEXT prior = LiGetThreadConnectionContext();
    LiSetThreadConnectionContext(&stream->core);
    stats.video_bytes = LiGetRTPVideoBytesReceived();
    stats.video_frame_loss_percent = LiGetEstimatedVideoFrameLossPercentage();
    stats.has_rtt = LiGetEstimatedRttInfoCtx(&stream->core.controlContext,
        &stats.control_rtt_ms, &stats.control_rtt_variance_ms);
    stats.has_fec_feedback = LiGetFecFeedbackStatsCtx(&stream->core.controlContext,
        &stats.fec_sequence, &stats.fec_data_packets, &stats.fec_missing_packets);
    LiSetThreadConnectionContext(prior);
    return stats;
}
