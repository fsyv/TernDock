// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{Error, PairedHost, Result};

const CAPABILITY_PATH: &str = "api/abr/capabilities";
const CONFIGURATION_PATH: &str = "api/abr";
const FEEDBACK_PATH: &str = "api/abr/feedback";
const ABR_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// Feedback cadence used by the Foundation-compatible Moonlight V+ client.
pub const ABR_FEEDBACK_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AbrMode {
    #[default]
    Balanced,
    Quality,
    LowLatency,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AbrSettings {
    /// Zero leaves the minimum to the host.
    pub min_bitrate_kbps: u32,
    /// Zero inherits any configured host ceiling.
    pub max_bitrate_kbps: u32,
    pub mode: AbrMode,
}

impl AbrSettings {
    fn validate(self) -> Result<()> {
        int_range(self.min_bitrate_kbps)?;
        int_range(self.max_bitrate_kbps)?;
        if self.max_bitrate_kbps != 0 && self.min_bitrate_kbps > self.max_bitrate_kbps {
            return Err(Error::Abr("最低码率不能高于最高码率"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct AbrCapabilities {
    pub supported: bool,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default, rename = "llmEnabled")]
    pub llm_enabled: bool,
    #[serde(default, rename = "hostMaxBitrate")]
    pub host_max_bitrate_kbps: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct AbrConfiguration {
    success: bool,
    pub enabled: bool,
    pub mode: Option<AbrMode>,
    #[serde(rename = "minBitrate")]
    pub min_bitrate_kbps: Option<u32>,
    #[serde(rename = "maxBitrate")]
    pub max_bitrate_kbps: Option<u32>,
    #[serde(rename = "initialBitrate")]
    pub initial_bitrate_kbps: Option<u32>,
    #[serde(rename = "requestedMaxBitrate")]
    pub requested_max_bitrate_kbps: Option<u32>,
    #[serde(rename = "hostMaxBitrate")]
    pub host_max_bitrate_kbps: Option<u32>,
    #[serde(default, rename = "maxBitrateCapped")]
    pub max_bitrate_capped: bool,
    #[serde(default, rename = "maxBitrateInheritedFromHost")]
    pub max_bitrate_inherited: bool,
    /// Some older hosts omit this field. A false value means settings were
    /// accepted but the immediate bitrate change could not be applied.
    #[serde(rename = "bitrateApplied")]
    pub bitrate_applied: Option<bool>,
    #[serde(rename = "bitrateApplyError")]
    pub bitrate_apply_error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct AbrFeedback {
    #[serde(rename = "packetLoss")]
    pub packet_loss_percent: f64,
    #[serde(rename = "rttMs")]
    pub rtt_ms: f64,
    #[serde(rename = "decodeFps")]
    pub decode_fps: f64,
    #[serde(rename = "droppedFrames")]
    pub dropped_frames: u32,
    #[serde(rename = "currentBitrate")]
    pub current_bitrate_kbps: u32,
}

impl AbrFeedback {
    fn validate(self) -> Result<()> {
        if !(0.0..=100.0).contains(&self.packet_loss_percent) {
            return Err(Error::Abr("丢包百分比应在 0 到 100 之间"));
        }
        if !self.rtt_ms.is_finite()
            || self.rtt_ms < 0.0
            || !self.decode_fps.is_finite()
            || self.decode_fps < 0.0
        {
            return Err(Error::Abr("往返延迟和解码帧率应为有效的非负数字"));
        }
        int_range(self.dropped_frames)?;
        int_range(self.current_bitrate_kbps)?;
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct AbrAdjustment {
    /// An absent bitrate means no change. A failed apply never publishes a new bitrate.
    #[serde(rename = "newBitrate")]
    pub new_bitrate_kbps: Option<u32>,
    #[serde(rename = "bitrateApplied")]
    pub bitrate_applied: Option<bool>,
    #[serde(rename = "bitrateApplyError")]
    pub bitrate_apply_error: Option<String>,
    #[serde(default)]
    pub reason: String,
}

impl PairedHost {
    pub fn abr_capabilities(&self) -> Result<AbrCapabilities> {
        let body = self.get(CAPABILITY_PATH, &[], ABR_REQUEST_TIMEOUT)?;
        serde_json::from_str(&body).map_err(|_| Error::Response(CAPABILITY_PATH))
    }

    /// Configure the running stream or disable ABR with `None`.
    ///
    /// Foundation resolves the first running stream matching the HTTP peer's IP,
    /// and applies changes by client name. Only use this API when controlling
    /// a single stream from this client to the host.
    pub fn configure_abr(&self, settings: Option<AbrSettings>) -> Result<AbrConfiguration> {
        let body = configuration_body(settings)?;
        let reply = self.transport.post_json(
            &self.endpoint,
            CONFIGURATION_PATH,
            &self.id,
            body,
            ABR_REQUEST_TIMEOUT,
        )?;
        parse_configuration(&reply, settings.is_some())
    }

    /// Send measured interval statistics on a worker. Do not overlap feedback
    /// with another feedback request or across different stream lifetimes.
    pub fn send_abr_feedback(&self, feedback: AbrFeedback) -> Result<AbrAdjustment> {
        feedback.validate()?;
        let body = serde_json::to_vec(&feedback).map_err(|_| Error::Abr("无法编码网络统计"))?;
        let reply = self.transport.post_json(
            &self.endpoint,
            FEEDBACK_PATH,
            &self.id,
            body,
            ABR_REQUEST_TIMEOUT,
        )?;
        parse_adjustment(&reply)
    }
}

fn int_range(value: u32) -> Result<()> {
    if i32::try_from(value).is_err() {
        return Err(Error::Abr("数值超出主机接口范围"));
    }
    Ok(())
}

fn configuration_body(settings: Option<AbrSettings>) -> Result<Vec<u8>> {
    let payload = if let Some(settings) = settings {
        settings.validate()?;
        serde_json::json!({
            "enabled": true,
            "minBitrate": settings.min_bitrate_kbps,
            "maxBitrate": settings.max_bitrate_kbps,
            "mode": settings.mode,
        })
    } else {
        serde_json::json!({ "enabled": false })
    };
    serde_json::to_vec(&payload).map_err(|_| Error::Abr("无法编码码率设置"))
}

fn parse_configuration(bytes: &[u8], enabled: bool) -> Result<AbrConfiguration> {
    let configuration: AbrConfiguration =
        serde_json::from_slice(bytes).map_err(|_| Error::Response(CONFIGURATION_PATH))?;
    if !configuration.success || configuration.enabled != enabled {
        return Err(Error::Abr("主机未确认所请求的配置状态"));
    }
    Ok(configuration)
}

fn parse_adjustment(bytes: &[u8]) -> Result<AbrAdjustment> {
    let mut result: AbrAdjustment =
        serde_json::from_slice(bytes).map_err(|_| Error::Response(FEEDBACK_PATH))?;
    if result.bitrate_applied == Some(false) || result.new_bitrate_kbps == Some(0) {
        result.new_bitrate_kbps = None;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn configuration_uses_foundation_fields_and_rejects_invalid_ranges() {
        let payload = configuration_body(Some(AbrSettings {
            min_bitrate_kbps: 10_000,
            max_bitrate_kbps: 30_000,
            mode: AbrMode::LowLatency,
        }))
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&payload).unwrap(),
            json!({
                "enabled": true, "minBitrate": 10000, "maxBitrate": 30000, "mode": "lowLatency"
            })
        );
        assert_eq!(configuration_body(None).unwrap(), br#"{"enabled":false}"#);

        assert!(
            configuration_body(Some(AbrSettings {
                min_bitrate_kbps: 2000,
                max_bitrate_kbps: 1000,
                mode: AbrMode::Balanced
            }))
            .is_err()
        );
        assert!(
            configuration_body(Some(AbrSettings {
                max_bitrate_kbps: u32::MAX,
                ..Default::default()
            }))
            .is_err()
        );
        assert!(parse_configuration(br#"{"success":true,"enabled":false}"#, true).is_err());
    }

    #[test]
    fn reads_foundation_cap_bitrate_and_applied_state() {
        let caps: AbrCapabilities = serde_json::from_str(r#"{
            "supported":true,"version":1,"features":["llm_ai","game_aware","fallback_threshold","bitrate_cap"],
            "llmEnabled":false,"hostMaxBitrate":25000
        }"#).unwrap();
        assert!(caps.supported);
        assert_eq!(caps.host_max_bitrate_kbps, 25_000);

        let state = parse_configuration(
            br#"{
            "success":true,"enabled":true,"mode":"balanced","minBitrate":0,"maxBitrate":25000,
            "initialBitrate":25000,"requestedMaxBitrate":30000,"hostMaxBitrate":25000,
            "maxBitrateCapped":true,"maxBitrateInheritedFromHost":false,"bitrateApplied":true
        }"#,
            true,
        )
        .unwrap();
        assert_eq!(state.initial_bitrate_kbps, Some(25_000));
        assert!(state.max_bitrate_capped);
        assert_eq!(state.bitrate_applied, Some(true));
    }

    #[test]
    fn interprets_feedback_without_reporting_unapplied_changes() {
        let feedback = AbrFeedback {
            packet_loss_percent: 2.5,
            rtt_ms: 18.0,
            decode_fps: 58.0,
            dropped_frames: 4,
            current_bitrate_kbps: 25_000,
        };
        assert!(feedback.validate().is_ok());
        assert_eq!(
            serde_json::to_value(feedback).unwrap(),
            json!({
                "packetLoss": 2.5, "rttMs": 18.0, "decodeFps": 58.0, "droppedFrames": 4, "currentBitrate": 25000
            })
        );
        assert!(
            AbrFeedback {
                packet_loss_percent: 101.0,
                ..feedback
            }
            .validate()
            .is_err()
        );
        assert!(
            AbrFeedback {
                rtt_ms: f64::NAN,
                ..feedback
            }
            .validate()
            .is_err()
        );
        assert_eq!(
            parse_adjustment(br#"{"reason":"loss","newBitrate":20000,"bitrateApplied":true}"#)
                .unwrap()
                .new_bitrate_kbps,
            Some(20_000)
        );
        assert_eq!(
            parse_adjustment(br#"{"reason":"loss","newBitrate":20000,"bitrateApplied":false}"#)
                .unwrap()
                .new_bitrate_kbps,
            None
        );
        assert_eq!(
            parse_adjustment(br#"{"reason":"stable","bitrateApplied":true}"#)
                .unwrap()
                .new_bitrate_kbps,
            None
        );
    }
}
