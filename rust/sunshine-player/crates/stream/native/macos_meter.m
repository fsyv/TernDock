// SPDX-License-Identifier: GPL-3.0-or-later
// The local microphone check never installs a sample delegate, reads PCM,
// writes a recording or starts a network session. Run off the AppKit thread.
#import <AVFoundation/AVFoundation.h>
#include <math.h>

// Only an explicit foreground request can display the system prompt.
int td_meter_access(bool request) {
    @autoreleasepool {
        if (![[NSBundle mainBundle] objectForInfoDictionaryKey:@"NSMicrophoneUsageDescription"]) return -1;
        switch ([AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio]) {
            case AVAuthorizationStatusAuthorized: return 1;
            case AVAuthorizationStatusNotDetermined:
                if (request) {
                    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL granted) {}];
                }
                return 0;
            default: return -1;
        }
    }
}

void *td_meter_open(char *name, size_t capacity) {
    @autoreleasepool {
        if (td_meter_access(false) != 1) return NULL;
        @try {
            AVCaptureDevice *device = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeAudio];
            if (!device || !device.isConnected) return NULL;
            AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device error:nil];
            AVCaptureAudioDataOutput *output = [AVCaptureAudioDataOutput new];
            AVCaptureSession *session = [AVCaptureSession new];
            if (!input || ![session canAddInput:input]) return NULL;
            [session addInput:input];
            if (![session canAddOutput:output]) return NULL;
            [session addOutput:output];
            if (![device.localizedName getCString:name maxLength:capacity encoding:NSUTF8StringEncoding]) name[0] = 0;
            [session startRunning];
            if (!session.isRunning) return NULL;
            return (__bridge_retained void *)session;
        } @catch (NSException *exception) {
            return NULL;
        }
    }
}

int td_meter_level(void *handle) {
    @autoreleasepool {
        AVCaptureSession *session = (__bridge AVCaptureSession *)handle;
        @try {
            AVCaptureDeviceInput *input = (AVCaptureDeviceInput *)session.inputs.firstObject;
            if (!session.isRunning || !input.device.isConnected || td_meter_access(false) != 1) return -1;
            AVCaptureConnection *connection = [session.outputs.firstObject connectionWithMediaType:AVMediaTypeAudio];
            if (!connection.audioChannels.count) return -1;
            // Map the useful speech range (-60 to 0 dBFS) to a percentage.
            float db = -60;
            for (AVCaptureAudioChannel *channel in connection.audioChannels) {
                db = fmaxf(db, channel.averagePowerLevel);
            }
            return (int)roundf((fminf(db, 0) + 60) * 100 / 60);
        } @catch (NSException *exception) {
            return -1;
        }
    }
}

void td_meter_close(void *handle) {
    @autoreleasepool {
        AVCaptureSession *session = (__bridge_transfer AVCaptureSession *)handle;
        @try {
            [session stopRunning];
        } @catch (NSException *exception) {
            // A disconnected device may already have invalidated the session.
        }
    }
}
