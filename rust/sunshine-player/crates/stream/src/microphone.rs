use std::ffi::c_void;

use super::{Connection, StreamError};

pub const MIC_SAMPLE_RATE: u32 = 48_000;
pub const MIC_CHANNELS: u16 = 1;
pub const MIC_FRAME_SAMPLES: usize = 960;
pub const MIC_BITRATE: u32 = 64_000;
pub const MIC_OPUS_MAX_BYTES: usize = 1275;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MicrophoneInfo {
    pub encrypted: bool,
}

impl Connection {
    /// The host advertised and accepted RTSP microphone setup for this session.
    /// This does not open the Windows input device or send audio.
    pub fn microphone_info(&self) -> Result<Option<MicrophoneInfo>, StreamError> {
        let flags = unsafe { deskferry_stream_microphone_info(self.native()?) };
        Ok((flags & 1 != 0).then_some(MicrophoneInfo {
            encrypted: flags & 2 != 0,
        }))
    }

    /// Opens the negotiated microphone endpoint. The caller owns local capture
    /// and supplies only freshly encoded packets from the current microphone run.
    pub fn start_microphone(&mut self) -> Result<(), StreamError> {
        self.command(|stream| unsafe { deskferry_stream_microphone_start(stream) })
    }

    /// Locally mutes transmission without resetting the UDP endpoint or encryption sequence.
    pub fn stop_microphone(&mut self) -> Result<(), StreamError> {
        self.command(|stream| unsafe { deskferry_stream_microphone_stop(stream) })
    }

    /// Sends one 20 ms, 48 kHz, mono Opus frame on the connection owner thread.
    pub fn send_microphone_opus(&mut self, frame: &[u8]) -> Result<(), StreamError> {
        let length = opus_length(frame.len())?;
        self.command(|stream| unsafe {
            deskferry_stream_microphone_opus(stream, frame.as_ptr(), length)
        })
    }
}

fn opus_length(length: usize) -> Result<i32, StreamError> {
    if (1..=MIC_OPUS_MAX_BYTES).contains(&length) {
        Ok(length as i32)
    } else {
        Err(StreamError::Invalid("microphone Opus frame length"))
    }
}

unsafe extern "C" {
    fn deskferry_stream_microphone_info(stream: *mut c_void) -> i32;
    fn deskferry_stream_microphone_start(stream: *mut c_void) -> i32;
    fn deskferry_stream_microphone_stop(stream: *mut c_void) -> i32;
    fn deskferry_stream_microphone_opus(stream: *mut c_void, data: *const u8, length: i32) -> i32;
}

#[cfg(test)]
mod tests {
    use std::ffi::{CString, c_char};

    use super::*;

    unsafe extern "C" {
        fn RtspSdpHasMicrophone(payload: *const c_char) -> bool;
    }

    #[test]
    fn requires_opus_mapping_in_valid_microphone_media_section() {
        fn negotiates(sdp: &str) -> bool {
            let sdp = CString::new(sdp).unwrap();
            unsafe { RtspSdpHasMicrophone(sdp.as_ptr()) }
        }

        assert!(negotiates(
            "m=video 0 RTP/AVP 98\r\nm=audio 47996 RTP/AVP 96\r\na=rtpmap:96 opus/48000/2\r\na=ptime:20\r\n",
        ));
        assert!(!negotiates("a=x-ss-general.encryptionSupported:8\r\n"));
        assert!(!negotiates(
            "m=audio 65536 RTP/AVP 96\na=rtpmap:96 opus/48000/2\n"
        ));
        assert!(!negotiates(
            "m=audio 0 RTP/AVP 96\na=rtpmap:96 opus/48000/2\n"
        ));
        assert!(!negotiates(
            "m=audio 47996 RTP/AVP 96\nm=video 0 RTP/AVP 96\na=rtpmap:96 opus/48000/2\n"
        ));
    }

    #[test]
    fn limits_payload_to_one_opus_frame_below_native_datagram_capacity() {
        assert_eq!(opus_length(1), Ok(1));
        assert_eq!(opus_length(MIC_OPUS_MAX_BYTES), Ok(1275));
        assert!(opus_length(0).is_err());
        assert!(opus_length(MIC_OPUS_MAX_BYTES + 1).is_err());
    }
}
