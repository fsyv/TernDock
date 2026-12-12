// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use aes::{
    Aes128,
    cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit},
};
use deskferry_sunshine::{DisplayHelperAction, Host, Identity};
use rand::{RngCore, rngs::OsRng};
use rcgen::{CertificateParams, DnType, KeyPair, PKCS_RSA_SHA256};
use rsa::{
    Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey,
    pkcs8::{DecodePublicKey, EncodePrivateKey},
};
use rustls::{
    DigitallySignedStruct, DistinguishedName, ServerConfig, ServerConnection, SignatureScheme,
    StreamOwned,
    client::danger::HandshakeSignatureValid,
    crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use x509_parser::{parse_x509_certificate, pem::parse_x509_pem};

pub const PIN: &str = "0412";
pub const HOST_ID: &str = "mock-foundation-loopback";
const SOCKET_LIMIT: Duration = Duration::from_secs(3);
const DESKTOP_APP_ID: u32 = 17;
const PRIMARY: FixtureDisplay = FixtureDisplay {
    id: "primary-id",
    name: "Primary",
    number: 1,
    width: 1920,
    height: 1080,
    scale: 100,
};
const SECONDARY: FixtureDisplay = FixtureDisplay {
    id: "secondary-id",
    name: "Portrait",
    number: 2,
    width: 1200,
    height: 1920,
    scale: 150,
};
const PINNED_ZAKO: FixtureDisplay = FixtureDisplay {
    name: "Zako HDR",
    ..SECONDARY
};
const RESTORED_PRIMARY: FixtureDisplay = FixtureDisplay {
    number: 4,
    ..PRIMARY
};
const RESTORED_ZAKO: FixtureDisplay = FixtureDisplay {
    number: 5,
    ..PINNED_ZAKO
};
const VIRTUAL: FixtureDisplay = FixtureDisplay {
    id: "zako-id",
    name: "Zako HDR",
    number: 3,
    width: 2560,
    height: 1440,
    scale: 100,
};
const APP_LIST: &str = r#"<root status_code="200">
    <App><AppTitle>Desktop</AppTitle><ID>17</ID><IsHdrSupported>0</IsHdrSupported></App>
    <App><AppTitle>HDR fixture</AppTitle><ID>23</ID><IsHdrSupported>1</IsHdrSupported></App>
</root>"#;
const DISPLAY_HELPER_APP_LIST: &str = r#"<root status_code="200">
    <App><ID>17</ID><AppTitle>Desktop</AppTitle><SuperCmds>[
        {"id":"deskferry-display-enable","name":"Enable owned display"},
        {"id":"deskferry-display-restore","name":"Restore owned display"}
    ]</SuperCmds></App>
    <App><ID>23</ID><AppTitle>Other</AppTitle><SuperCmds>null</SuperCmds></App>
</root>"#;
const SUPER_SCREEN_HELPER_APP_LIST: &str = r#"<root status_code="200">
    <App><ID>17</ID><AppTitle>Desktop</AppTitle><SuperCmds>[
        {"id":"deskferry-display-enable","name":"Enable owned display"},
        {"id":"deskferry-display-restore","name":"Restore owned display"},
        {"id":"deskferry-display-super","name":"Use owned display exclusively"}
    ]</SuperCmds></App>
    <App><ID>23</ID><AppTitle>Other</AppTitle><SuperCmds>null</SuperCmds></App>
</root>"#;
const FIXED_SUPER_HELPER_APP_LIST: &str = r#"<root status_code="200">
    <App><ID>17</ID><AppTitle>Desktop</AppTitle><SuperCmds>[
        {"id":"deskferry-display-enable","name":"Enable owned display"},
        {"id":"deskferry-display-restore","name":"Restore owned display"},
        {"id":"deskferry-display-restore-super","name":"Restore the exclusive display layout"},
        {"id":"deskferry-display-super","name":"Use owned display exclusively"},
        {"id":"deskferry-display-renew","name":"Renew owned display"}
    ]</SuperCmds></App>
</root>"#;
const ORDERED_LAYOUT_HELPER_APP_LIST: &str = r#"<root status_code="200">
    <App><ID>17</ID><AppTitle>Desktop</AppTitle><SuperCmds>[
        {"id":"deskferry-display-enable","name":"Enable owned display"},
        {"id":"deskferry-display-restore","name":"Restore owned display"},
        {"id":"deskferry-display-restore-super","name":"Restore the exclusive display layout"},
        {"id":"deskferry-display-super","name":"Use owned display exclusively"},
        {"id":"deskferry-display-renew","name":"Renew owned display"},
        {"id":"deskferry-display-acquire-extension","name":"Acquire owned extended display"},
        {"id":"deskferry-display-promote-extension","name":"Switch the extended display to exclusive"},
        {"id":"deskferry-display-demote-extension","name":"Return to the owned extended display"},
        {"id":"deskferry-display-restore-owned-extension","name":"Restore the owned extension's original layout"}
    ]</SuperCmds></App>
</root>"#;
const DISPLAY_HELPER_ACK: &str = r#"<root status_code="200"><supercmd>1</supercmd></root>"#;
const DISPLAY_LEASE_ACK: &str =
    r#"<root status_code="200"><deskferryDisplayLease>1</deskferryDisplayLease></root>"#;

pub type InputKeyMaterial = ([u8; 16], [u8; 16]);

#[derive(Debug)]
struct FixtureDisplay {
    id: &'static str,
    name: &'static str,
    number: u32,
    width: u32,
    height: u32,
    scale: u32,
}

impl FixtureDisplay {
    fn entry(&self, active: bool, primary: bool) -> Value {
        let scales = if active { &[100, 125, 150][..] } else { &[] };
        json!({
            "index": self.number - 1,
            "display_name": if active { format!(r"\\.\DISPLAY{}", self.number) } else { String::new() },
            "device_id": self.id,
            "friendly_name": self.name,
            "width": active.then_some(self.width),
            "height": active.then_some(self.height),
            "is_primary": primary,
            "current_scale_percent": active.then_some(self.scale),
            "recommended_scale_percent": active.then_some(100),
            "supported_scale_percents": scales,
            "scale_set_supported": active,
        })
    }
}

struct RtspReplies {
    initial: String,
    scenario: FixtureScenario,
}

impl RtspReplies {
    fn host_id(&self) -> &'static str {
        match self.scenario {
            FixtureScenario::Independent { host_id, .. } => host_id,
            _ => HOST_ID,
        }
    }

    fn desktop_app_id(&self) -> u32 {
        match self.scenario {
            FixtureScenario::Independent { desktop_app_id, .. } => desktop_app_id,
            _ => DESKTOP_APP_ID,
        }
    }

    fn pinned_output(&self) -> Option<&'static str> {
        match self.scenario {
            FixtureScenario::Independent {
                pinned: true,
                display,
                ..
            } => Some(display.id),
            _ => None,
        }
    }

    fn pinned_extension(&self) -> Option<&AtomicBool> {
        match &self.scenario {
            FixtureScenario::Independent {
                topology: PortTopology::Extension { active, .. },
                ..
            } => Some(active),
            _ => None,
        }
    }

    fn fixed_super_screen(&self) -> Option<&Mutex<FixedSuperScreen>> {
        match &self.scenario {
            FixtureScenario::Independent {
                topology: PortTopology::SuperScreen(layout),
                ..
            } => Some(layout),
            _ => None,
        }
    }
}

#[derive(Clone)]
enum PortTopology {
    Static,
    Extension {
        active: Arc<AtomicBool>,
        hidden_peer_reads: usize,
    },
    SuperScreen(Arc<Mutex<FixedSuperScreen>>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FixedSuperPeer {
    Active,
    Dormant,
    WrongCapture,
    ExpiredBeforeReveal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FixedSuperStage {
    Original,
    Extended,
    Exclusive,
    Restored,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FixedLeaseVersion {
    Standalone = 1,
    Transitions = 2,
}

#[derive(Clone, Copy)]
struct FixedSuperScreen {
    peer: FixedSuperPeer,
    stage: FixedSuperStage,
    peer_capture_read: bool,
    version: FixedLeaseVersion,
    last_transition: Option<LeaseOperation>,
}

impl FixedSuperScreen {
    fn follows_demote(self) -> bool {
        self.stage == FixedSuperStage::Extended
            && matches!(self.last_transition, Some(LeaseOperation::Demote(_)))
    }

    fn required_peer_resumes(self) -> Option<usize> {
        match (self.stage, self.last_transition) {
            (FixedSuperStage::Extended | FixedSuperStage::Exclusive, None) => Some(0),
            (FixedSuperStage::Exclusive, Some(LeaseOperation::Promote(_))) => Some(1),
            (FixedSuperStage::Extended, Some(LeaseOperation::Demote(_))) => Some(2),
            _ => None,
        }
    }

    fn displays(self) -> [(&'static FixtureDisplay, bool, bool); 2] {
        let exclusive = self.stage == FixedSuperStage::Exclusive;
        if self.version == FixedLeaseVersion::Transitions {
            return [
                (&PRIMARY, !exclusive, !exclusive),
                (
                    &PINNED_ZAKO,
                    exclusive || self.stage == FixedSuperStage::Extended,
                    exclusive,
                ),
            ];
        }
        let restored = self.stage == FixedSuperStage::Restored;
        [
            (
                if restored {
                    &RESTORED_PRIMARY
                } else {
                    &PRIMARY
                },
                !exclusive,
                !exclusive,
            ),
            (
                if restored {
                    &RESTORED_ZAKO
                } else {
                    &PINNED_ZAKO
                },
                exclusive || self.peer != FixedSuperPeer::Dormant,
                exclusive,
            ),
        ]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LeaseOperation {
    Enable,
    Extend,
    Promote(u32),
    Demote(u32),
    Renew,
    Restore,
}

impl LeaseOperation {
    fn parse(operation: &str, step: Option<&str>) -> Option<Self> {
        match (operation, step) {
            ("enable", None) => Some(Self::Enable),
            ("extend", None) => Some(Self::Extend),
            ("promote", Some(step)) => step.parse().ok().map(Self::Promote),
            ("demote", Some(step)) => step.parse().ok().map(Self::Demote),
            ("renew", None) => Some(Self::Renew),
            ("restore", None) => Some(Self::Restore),
            _ => None,
        }
    }

    fn step(self) -> Option<u32> {
        match self {
            Self::Promote(step) | Self::Demote(step) => Some(step),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct ActiveLease {
    token: String,
    owner: CertificateDer<'static>,
    acquisition: LeaseOperation,
}

#[derive(Debug, Default)]
struct FixedLeaseLedger {
    active: Option<ActiveLease>,
    canceled: BTreeMap<String, CertificateDer<'static>>,
    accepted: Vec<(LeaseOperation, String)>,
    attempts: usize,
    expired_before_renew: bool,
}

impl FixedLeaseLedger {
    fn execute(
        &mut self,
        operation: LeaseOperation,
        token: String,
        owner: &CertificateDer<'static>,
        layout: &mut FixedSuperScreen,
    ) -> bool {
        if let Some(canceled_by) = self.canceled.get(&token) {
            if operation == LeaseOperation::Restore && owner == canceled_by {
                self.accepted.push((operation, token));
                return true;
            }
            return false;
        }
        let owns_active = self
            .active
            .as_ref()
            .is_some_and(|active| token == active.token && owner == &active.owner);
        if operation == LeaseOperation::Renew
            && owns_active
            && layout.peer == FixedSuperPeer::ExpiredBeforeReveal
        {
            assert!(
                layout.peer_capture_read,
                "B must report its exact capture before renewal"
            );
            let expired = self.active.take().unwrap();
            self.canceled.insert(expired.token, expired.owner);
            layout.stage = FixedSuperStage::Restored;
            self.expired_before_renew = true;
            return false;
        }
        let v2 = layout.version == FixedLeaseVersion::Transitions;
        match operation {
            LeaseOperation::Extend if !v2 => return false,
            LeaseOperation::Enable | LeaseOperation::Extend if self.active.is_none() => {
                self.active = Some(ActiveLease {
                    token: token.clone(),
                    owner: owner.clone(),
                    acquisition: operation,
                });
                layout.last_transition = None;
                layout.stage = if operation == LeaseOperation::Extend {
                    FixedSuperStage::Extended
                } else {
                    FixedSuperStage::Exclusive
                };
            }
            LeaseOperation::Enable | LeaseOperation::Extend
                if owns_active
                    && self
                        .active
                        .as_ref()
                        .is_some_and(|lease| lease.acquisition == operation) => {}
            LeaseOperation::Renew if owns_active => {}
            LeaseOperation::Promote(step) | LeaseOperation::Demote(step)
                if v2
                    && owns_active
                    && self
                        .active
                        .as_ref()
                        .is_some_and(|lease| lease.acquisition == LeaseOperation::Extend) =>
            {
                if layout.last_transition != Some(operation) {
                    let expected_step = layout
                        .last_transition
                        .and_then(LeaseOperation::step)
                        .unwrap_or(0)
                        .checked_add(1);
                    if expected_step != Some(step) {
                        return false;
                    }
                    layout.stage = match (layout.stage, operation) {
                        (FixedSuperStage::Extended, LeaseOperation::Promote(_)) => {
                            FixedSuperStage::Exclusive
                        }
                        (FixedSuperStage::Exclusive, LeaseOperation::Demote(_)) => {
                            FixedSuperStage::Extended
                        }
                        _ => return false,
                    };
                    layout.last_transition = Some(operation);
                }
            }
            LeaseOperation::Restore if self.active.is_none() || owns_active => {
                if self.active.take().is_some() {
                    layout.stage = FixedSuperStage::Restored;
                }
                self.canceled.insert(token.clone(), owner.clone());
            }
            _ => return false,
        }
        self.accepted.push((operation, token));
        true
    }
}

fn lease_token(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    if bytes.len() != 36
        || bytes[14] != b'4'
        || !matches!(bytes[19].to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b')
        || bytes.iter().enumerate().any(|(index, &byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte != b'-'
            } else {
                !byte.is_ascii_hexdigit()
            }
        })
    {
        return None;
    }
    Some(value.to_ascii_lowercase())
}

enum FixtureScenario {
    Desktop {
        resume: Option<(Vec<String>, Arc<AtomicBool>)>,
    },
    LiveDisplays,
    ManagedSecondary,
    DesktopExtension {
        super_screen: bool,
    },
    SuperScreen {
        resume_urls: [String; 2],
        reconnect_before_physical: bool,
    },
    Dual {
        secondary_url: String,
        same_source: bool,
    },
    Independent {
        host_id: &'static str,
        desktop_app_id: u32,
        display: &'static FixtureDisplay,
        pinned: bool,
        wrong_capture: bool,
        topology: PortTopology,
        resume_urls: Vec<String>,
    },
}

#[derive(Debug)]
pub(crate) struct VerifiedClient {
    certificate: CertificateDer<'static>,
    unique_id: String,
}

#[derive(Debug)]
struct DualVideo {
    unique_id: String,
    capture: &'static FixtureDisplay,
    current_reads: usize,
}

#[derive(Debug)]
struct SuperScreenVideo {
    unique_id: String,
    initial_mode: String,
    reconnects: usize,
    current_reads: [usize; 3],
}

#[derive(Debug)]
struct DisplayHelperFixture {
    advertised_apps: &'static str,
    reply: &'static str,
    requests: Vec<String>,
}

impl DualVideo {
    fn new(unique_id: &str, capture: &'static FixtureDisplay) -> Self {
        Self {
            unique_id: unique_id.to_owned(),
            capture,
            current_reads: 0,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Transcript {
    pub(crate) client_challenges: Vec<[u8; 16]>,
    pub(crate) pinned_clients: Vec<VerifiedClient>,
    pub(crate) unpairs: usize,
    pub(crate) tls_rejections: usize,
    pub(crate) tls_pair_challenges: usize,
    pub(crate) authenticated_info: usize,
    pub(crate) application_lists: usize,
    pub(crate) display_lists: usize,
    hidden_peer_reads: usize,
    launches: usize,
    resumes: usize,
    unavailable_resumes: usize,
    pub(crate) desktop_launch_modes: Vec<String>,
    pub(crate) desktop_resume_modes: Vec<String>,
    pub(crate) desktop_primary_size: Option<(u32, u32)>,
    pub(crate) clipboard_blobs: BTreeMap<String, Vec<u8>>,
    pub(crate) display_scale_requests: Vec<(String, u32)>,
    pub(crate) scale_change_needs_restart: bool,
    display_scales: BTreeMap<String, u32>,
    cancels: usize,
    running_app: Option<u32>,
    live_second_display: Option<bool>,
    live_second_listed: bool,
    extension_capture: Option<&'static FixtureDisplay>,
    helper_super_active: bool,
    super_screen: Option<SuperScreenVideo>,
    dual_primary: Option<DualVideo>,
    dual_secondary: Option<DualVideo>,
    display_helper: Option<DisplayHelperFixture>,
    supercmd_requests: usize,
    fixed_super_named_after_restore: [bool; 2],
    fixed_transition_named_after_demote: [bool; 2],
    fixed_super_listed: bool,
    fixed_super_restored: bool,
    fixed_lease: FixedLeaseLedger,
}

impl Transcript {
    fn dual_capture(&mut self, unique_id: &str) -> Option<&'static FixtureDisplay> {
        let video = self
            .dual_primary
            .iter_mut()
            .chain(&mut self.dual_secondary)
            .find(|video| video.unique_id == unique_id)?;
        video.current_reads += 1;
        Some(video.capture)
    }
}

#[derive(Debug)]
struct PinnedClientVerifier {
    transcript: Arc<Mutex<Transcript>>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for PinnedClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        let is_paired = self
            .transcript
            .lock()
            .unwrap()
            .pinned_clients
            .iter()
            .any(|client| &client.certificate == certificate);
        if is_paired {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, certificate, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, certificate, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

struct HostCredentials {
    certificate_pem: String,
    certificate_der: CertificateDer<'static>,
    private_key: RsaPrivateKey,
}

impl HostCredentials {
    fn generate() -> Self {
        let private_key = RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
        let encoded = private_key.to_pkcs8_der().unwrap();
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(encoded.as_bytes()));
        let key_pair = KeyPair::from_der_and_sign_algo(&der, &PKCS_RSA_SHA256).unwrap();
        let mut parameters = CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap();
        parameters
            .distinguished_name
            .push(DnType::CommonName, "Mock Foundation Sunshine");
        let certificate = parameters.self_signed(&key_pair).unwrap();
        Self {
            certificate_pem: certificate.pem(),
            certificate_der: certificate.der().clone(),
            private_key,
        }
    }

    fn tls(&self, transcript: Arc<Mutex<Transcript>>) -> Arc<ServerConfig> {
        let provider = rustls::crypto::ring::default_provider();
        let verifier = PinnedClientVerifier {
            transcript,
            algorithms: provider.signature_verification_algorithms,
        };
        let private_bytes = self.private_key.to_pkcs8_der().unwrap();
        Arc::new(
            ServerConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_client_cert_verifier(Arc::new(verifier))
                .with_single_cert(
                    vec![self.certificate_der.clone()],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                        private_bytes.as_bytes().to_vec(),
                    )),
                )
                .unwrap(),
        )
    }
}

struct PendingPair {
    client: VerifiedClient,
    aes_key: [u8; 16],
    server_challenge: Option<[u8; 16]>,
    server_secret: Option<[u8; 16]>,
    client_hash: Option<Vec<u8>>,
}

pub struct Fixture {
    addr: String,
    certificate: CertificateDer<'static>,
    pub(crate) transcript: Arc<Mutex<Transcript>>,
    launch_input: Arc<Mutex<Option<InputKeyMaterial>>>,
    dual_same_source: Option<bool>,
    shutdown: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

#[derive(Default)]
pub struct UserPin {
    value: Mutex<Option<String>>,
    received: Condvar,
}

impl UserPin {
    #[allow(dead_code, reason = "used by the installed first-use test")]
    pub fn enter(&self, value: &str) {
        *self.value.lock().unwrap() = Some(value.to_owned());
        self.received.notify_one();
    }

    fn wait(&self) -> Option<String> {
        let (mut value, _) = self
            .received
            .wait_timeout_while(
                self.value.lock().unwrap(),
                Duration::from_secs(5),
                |value| value.is_none(),
            )
            .unwrap();
        value.take()
    }
}

impl Fixture {
    pub fn launch(rtsp_url: &str) -> Self {
        Self::start(RtspReplies {
            initial: escape_loopback_rtsp(rtsp_url),
            scenario: FixtureScenario::Desktop { resume: None },
        })
    }

    #[allow(dead_code, reason = "used by the installed first-use test")]
    pub fn launch_with_user_pin(rtsp_url: &str, pin: Arc<UserPin>) -> Self {
        Self::start_with_user_pin(
            RtspReplies {
                initial: escape_loopback_rtsp(rtsp_url),
                scenario: FixtureScenario::Desktop { resume: None },
            },
            Some(pin),
        )
    }

    pub fn launch_recoverable_desktop(
        rtsp_url: &str,
        resumed_urls: &[&str],
        resume_available: Arc<AtomicBool>,
    ) -> Self {
        Self::start(RtspReplies {
            initial: escape_loopback_rtsp(rtsp_url),
            scenario: FixtureScenario::Desktop {
                resume: Some((
                    resumed_urls
                        .iter()
                        .map(|url| escape_loopback_rtsp(url))
                        .collect(),
                    resume_available,
                )),
            },
        })
    }

    pub fn assert_desktop_resumes(&self, resumes: usize, unavailable: usize) {
        let state = self.transcript.lock().unwrap();
        assert_eq!(state.launches, 1);
        assert_eq!(state.unavailable_resumes, unavailable);
        assert_eq!(state.resumes, resumes);
        assert_eq!(state.cancels, 0);
        assert_eq!(state.running_app, Some(DESKTOP_APP_ID));
    }

    pub fn launch_with_live_displays(media_url: &str) -> Self {
        Self::start(RtspReplies {
            initial: escape_loopback_rtsp(media_url),
            scenario: FixtureScenario::LiveDisplays,
        })
    }

    pub fn launch_desktop_extension(media_url: &str) -> Self {
        Self::start(RtspReplies {
            initial: escape_loopback_rtsp(media_url),
            scenario: FixtureScenario::DesktopExtension {
                super_screen: false,
            },
        })
    }

    pub fn launch_desktop_super_screen(media_url: &str) -> Self {
        Self::start(RtspReplies {
            initial: escape_loopback_rtsp(media_url),
            scenario: FixtureScenario::DesktopExtension { super_screen: true },
        })
    }

    pub fn launch_super_screen(initial_rtsp: &str, stale_rtsp: &str, restored_rtsp: &str) -> Self {
        Self::start(RtspReplies {
            initial: escape_loopback_rtsp(initial_rtsp),
            scenario: FixtureScenario::SuperScreen {
                resume_urls: [
                    escape_loopback_rtsp(stale_rtsp),
                    escape_loopback_rtsp(restored_rtsp),
                ],
                reconnect_before_physical: false,
            },
        })
    }

    pub fn launch_super_screen_recovery(
        initial_url: &str,
        reconnected_url: &str,
        physical_url: &str,
    ) -> Self {
        Self::start(RtspReplies {
            initial: escape_loopback_rtsp(initial_url),
            scenario: FixtureScenario::SuperScreen {
                resume_urls: [
                    escape_loopback_rtsp(reconnected_url),
                    escape_loopback_rtsp(physical_url),
                ],
                reconnect_before_physical: true,
            },
        })
    }

    pub fn launch_dual(primary_url: &str, secondary_url: &str, same_source: bool) -> Self {
        Self::start(RtspReplies {
            initial: escape_loopback_rtsp(primary_url),
            scenario: FixtureScenario::Dual {
                secondary_url: escape_loopback_rtsp(secondary_url),
                same_source,
            },
        })
    }

    pub fn launch_independent_ports(primary_url: &str, secondary_url: &str) -> (Self, Self) {
        Self::launch_port_pair(
            &[primary_url],
            &[secondary_url],
            false,
            false,
            PortTopology::Static,
        )
    }

    pub fn launch_pinned_ports(
        primary_url: &str,
        secondary_url: &str,
        wrong_capture: bool,
    ) -> (Self, Self) {
        Self::launch_port_pair(
            &[primary_url],
            &[secondary_url],
            true,
            wrong_capture,
            PortTopology::Static,
        )
    }

    #[allow(dead_code, reason = "installed playback fixture only")]
    pub fn launch_pinned_extension_ports(
        primary_url: &str,
        secondary_url: &str,
        already_active: bool,
        hidden_peer_reads: usize,
        wrong_capture: bool,
    ) -> (Self, Self) {
        Self::launch_port_pair(
            &[primary_url],
            &[secondary_url],
            true,
            wrong_capture,
            PortTopology::Extension {
                active: Arc::new(AtomicBool::new(already_active)),
                hidden_peer_reads,
            },
        )
    }

    pub fn launch_pinned_tab_ports(
        primary_url: &str,
        secondary_url: &str,
        restored_url: &str,
        wrong_capture: bool,
    ) -> (Self, Self) {
        Self::launch_port_pair(
            &[primary_url, restored_url],
            &[secondary_url],
            true,
            wrong_capture,
            PortTopology::Extension {
                active: Arc::new(AtomicBool::new(true)),
                hidden_peer_reads: 0,
            },
        )
    }

    pub fn launch_fixed_pair_super_screen(
        primary_url: &str,
        secondary_url: &str,
        restored_url: &str,
        peer: FixedSuperPeer,
    ) -> (Self, Self) {
        Self::launch_port_pair(
            &[primary_url, restored_url],
            &[secondary_url],
            true,
            peer == FixedSuperPeer::WrongCapture,
            PortTopology::SuperScreen(Arc::new(Mutex::new(FixedSuperScreen {
                peer,
                stage: FixedSuperStage::Original,
                peer_capture_read: false,
                version: FixedLeaseVersion::Standalone,
                last_transition: None,
            }))),
        )
    }

    pub fn launch_fixed_super_transition_pair(
        primary_urls: [&str; 2],
        secondary_urls: [&str; 3],
    ) -> (Self, Self) {
        Self::launch_port_pair(
            &primary_urls,
            &secondary_urls,
            true,
            false,
            PortTopology::SuperScreen(Arc::new(Mutex::new(FixedSuperScreen {
                peer: FixedSuperPeer::Active,
                stage: FixedSuperStage::Original,
                peer_capture_read: false,
                version: FixedLeaseVersion::Transitions,
                last_transition: None,
            }))),
        )
    }

    fn launch_port_pair(
        primary_urls: &[&str],
        secondary_urls: &[&str],
        pinned: bool,
        wrong_capture: bool,
        topology: PortTopology,
    ) -> (Self, Self) {
        let launch = |urls: &[&str], host_id, desktop_app_id, display, wrong_capture| {
            let (initial, resumes) = urls.split_first().expect("initial media fixture URL");
            Self::start(RtspReplies {
                initial: escape_loopback_rtsp(initial),
                scenario: FixtureScenario::Independent {
                    host_id,
                    desktop_app_id,
                    display,
                    pinned,
                    wrong_capture,
                    topology: topology.clone(),
                    resume_urls: resumes
                        .iter()
                        .map(|url| escape_loopback_rtsp(url))
                        .collect(),
                },
            })
        };
        (
            launch(primary_urls, HOST_ID, DESKTOP_APP_ID, &PRIMARY, false),
            launch(
                secondary_urls,
                "mock-foundation-secondary-port",
                37,
                if pinned { &PINNED_ZAKO } else { &SECONDARY },
                wrong_capture,
            ),
        )
    }

    fn start(rtsp: RtspReplies) -> Self {
        Self::start_with_user_pin(rtsp, None)
    }

    fn start_with_user_pin(rtsp: RtspReplies, pin: Option<Arc<UserPin>>) -> Self {
        let helper_apps = match &rtsp.scenario {
            FixtureScenario::DesktopExtension { super_screen: true } => {
                Some(SUPER_SCREEN_HELPER_APP_LIST)
            }
            FixtureScenario::Independent {
                desktop_app_id: DESKTOP_APP_ID,
                topology: PortTopology::SuperScreen(layout),
                ..
            } => Some(
                if layout.lock().unwrap().version == FixedLeaseVersion::Transitions {
                    ORDERED_LAYOUT_HELPER_APP_LIST
                } else {
                    FIXED_SUPER_HELPER_APP_LIST
                },
            ),
            FixtureScenario::Independent {
                desktop_app_id: DESKTOP_APP_ID,
                topology: PortTopology::Extension { .. },
                ..
            } => Some(SUPER_SCREEN_HELPER_APP_LIST),
            FixtureScenario::DesktopExtension {
                super_screen: false,
            } => Some(DISPLAY_HELPER_APP_LIST),
            _ => None,
        };
        let dual_same_source = match &rtsp.scenario {
            FixtureScenario::Dual { same_source, .. } => Some(*same_source),
            _ => None,
        };
        let http = bind_loopback();
        let tls = bind_loopback();
        let http_port = http.local_addr().unwrap().port();
        let tls_port = tls.local_addr().unwrap().port();
        let credentials = HostCredentials::generate();
        let certificate = credentials.certificate_der.clone();
        let transcript = Arc::new(Mutex::new(Transcript {
            live_second_display: (helper_apps.is_some()
                || matches!(
                    &rtsp.scenario,
                    FixtureScenario::LiveDisplays | FixtureScenario::ManagedSecondary
                ))
            .then_some(false),
            extension_capture: helper_apps.map(|_| &PRIMARY),
            display_helper: helper_apps.map(|advertised_apps| DisplayHelperFixture {
                advertised_apps,
                reply: DISPLAY_HELPER_ACK,
                requests: Vec::new(),
            }),
            ..Transcript::default()
        }));
        let launch_input = Arc::new(Mutex::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));
        let configuration = credentials.tls(transcript.clone());
        let host_id = rtsp.host_id();

        let http_worker = worker("foundation-fixture-http", http, shutdown.clone(), {
            let transcript = transcript.clone();
            let mut pairing = None;
            move |mut socket| {
                let request = read_request(&mut socket).expect("valid loopback HTTP request");
                let reply = serve_http(
                    &request,
                    &credentials,
                    &mut pairing,
                    &transcript,
                    tls_port,
                    host_id,
                    pin.as_deref(),
                );
                send_response(&mut socket, "200 OK", &reply).expect("write loopback HTTP response");
            }
        });
        let tls_worker = worker("foundation-fixture-https", tls, shutdown.clone(), {
            let transcript = transcript.clone();
            let launch_input = launch_input.clone();
            move |socket| {
                let connection = ServerConnection::new(configuration.clone()).unwrap();
                let mut stream = StreamOwned::new(connection, socket);
                let Ok(request) = read_request(&mut stream) else {
                    transcript.lock().unwrap().tls_rejections += 1;
                    return;
                };
                if let Some(reply) = serve_clipboard_blob(&request, &mut stream, &transcript) {
                    reply.expect("write loopback clipboard response");
                    return;
                }
                let (status, body) = serve_https(
                    &request,
                    &stream,
                    &transcript,
                    tls_port,
                    &rtsp,
                    &launch_input,
                );
                send_response(&mut stream, status, &body).expect("write loopback HTTPS response");
            }
        });

        Self {
            addr: format!("127.0.0.1:{http_port}"),
            certificate,
            transcript,
            launch_input,
            dual_same_source,
            shutdown,
            workers: vec![http_worker, tls_worker],
        }
    }

    pub fn address(&self) -> &str {
        &self.addr
    }

    pub fn pair(&self, identity: &Identity) -> deskferry_sunshine::Result<Vec<u8>> {
        let pin = Host::probe(self.address())?.pair(identity, PIN)?;
        assert_eq!(pin.as_slice(), self.certificate.as_ref());
        Ok(pin)
    }

    pub fn assert_launched(&self) {
        assert!(
            self.input_key_material().lock().unwrap().is_some(),
            "authenticated Desktop launch"
        );
    }

    pub fn assert_independent_desktop_launched(&self, expected_app: u32) {
        let state = self.transcript.lock().unwrap();
        assert_eq!((state.launches, state.resumes, state.cancels), (1, 0, 0));
        assert_eq!(state.running_app, Some(expected_app));
        assert!(
            state
                .dual_primary
                .as_ref()
                .is_some_and(|capture| capture.current_reads > 0)
        );
    }

    pub fn assert_pinned_tab_returned_to_original_app(&self) {
        let state = self.transcript.lock().unwrap();
        assert_eq!((state.launches, state.resumes, state.cancels), (1, 1, 0));
        assert_eq!(state.running_app, Some(DESKTOP_APP_ID));
        assert!(state.dual_primary.as_ref().is_some_and(|capture| {
            capture.capture.id == PRIMARY.id && capture.current_reads >= 2
        }));
        let helper = state
            .display_helper
            .as_ref()
            .expect("original route's helper");
        assert!(helper.requests.is_empty());
        assert!(state.application_lists > 0);
    }

    pub fn fixed_pair_super_renewal_count(&self) -> usize {
        self.transcript
            .lock()
            .unwrap()
            .fixed_lease
            .accepted
            .iter()
            .filter(|(operation, _)| *operation == LeaseOperation::Renew)
            .count()
    }

    pub fn assert_fixed_pair_super_restored(&self, resumed: bool, expired_before_renew: bool) {
        let state = self.transcript.lock().unwrap();
        assert_eq!(
            (state.launches, state.resumes, state.cancels),
            (1, usize::from(resumed), 0)
        );
        assert_eq!(state.running_app, Some(DESKTOP_APP_ID));
        assert!(
            state.fixed_super_listed,
            "client observed the exclusive layout"
        );
        assert!(state.fixed_super_restored);
        assert_eq!(state.fixed_super_named_after_restore, [true, true]);
        assert!(state.dual_primary.as_ref().is_some_and(|capture| {
            capture.capture.id == PRIMARY.id && capture.current_reads > usize::from(resumed)
        }));
        assert_eq!(
            state.supercmd_requests, 0,
            "fixed lease operations use the paired endpoint"
        );
        assert!(state.fixed_lease.active.is_none());
        let accepted = &state.fixed_lease.accepted;
        let (first, token) = accepted.first().expect("versioned lease activation");
        assert_eq!(*first, LeaseOperation::Enable);
        assert!(accepted.iter().all(|(_, observed)| observed == token));
        assert_eq!(
            accepted.last().map(|(operation, _)| *operation),
            Some(LeaseOperation::Restore)
        );
        assert_eq!(state.fixed_lease.expired_before_renew, expired_before_renew);
        assert_eq!(
            state.fixed_lease.attempts,
            accepted.len() + usize::from(expired_before_renew)
        );
    }

    pub fn assert_fixed_pair_super_peer_preserved(&self) {
        self.assert_independent_desktop_launched(37);
        let state = self.transcript.lock().unwrap();
        assert_eq!(
            state.supercmd_requests, 0,
            "helper traffic went to the secondary endpoint"
        );
        assert_eq!(
            state.fixed_lease.attempts, 0,
            "lease traffic went to the secondary endpoint"
        );
    }

    #[allow(dead_code, reason = "installed playback fixture only")]
    pub fn assert_fixed_transition_roundtrip(&self, secondary: &Self, demoted: bool) {
        let primary = self.transcript.lock().unwrap();
        assert_eq!(
            (primary.launches, primary.resumes, primary.cancels),
            (1, usize::from(demoted), 0)
        );
        assert_eq!(primary.running_app, Some(DESKTOP_APP_ID));
        assert_eq!(primary.fixed_transition_named_after_demote, [demoted; 2]);
        assert_eq!(primary.fixed_super_named_after_restore, [true, true]);
        assert!(primary.fixed_super_listed && primary.fixed_super_restored);
        assert_eq!(primary.supercmd_requests, 0);
        let lease = &primary.fixed_lease;
        assert!(lease.active.is_none());
        assert_eq!(lease.attempts, lease.accepted.len());
        let (_, token) = lease.accepted.first().expect("extension acquire");
        assert!(lease.accepted.iter().all(|(_, observed)| observed == token));
        let transitions: Vec<_> = lease
            .accepted
            .iter()
            .filter_map(|(op, _)| (*op != LeaseOperation::Renew).then_some(*op))
            .collect();
        assert_eq!(
            transitions,
            [
                Some(LeaseOperation::Extend),
                Some(LeaseOperation::Promote(1)),
                demoted.then_some(LeaseOperation::Demote(2)),
                Some(LeaseOperation::Restore)
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
        );
        drop(primary);

        let peer = secondary.transcript.lock().unwrap();
        assert_eq!(
            (peer.launches, peer.resumes, peer.cancels),
            (1, 1 + usize::from(demoted), 0)
        );
        assert_eq!(peer.running_app, Some(37));
        assert_eq!((peer.supercmd_requests, peer.fixed_lease.attempts), (0, 0));
        assert!(peer.dual_primary.as_ref().is_some_and(|capture| {
            capture.capture.id == SECONDARY.id && capture.current_reads >= 2 + usize::from(demoted)
        }));
    }

    #[allow(dead_code, reason = "installed playback fixture only")]
    pub fn assert_pinned_extension_restored(&self, allow_renew: bool) {
        let state = self.transcript.lock().unwrap();
        let commands = &state.display_helper.as_ref().unwrap().requests;
        if !allow_renew {
            assert_eq!(commands.len(), 2, "only Enable then Restore should be sent");
        }
        assert_eq!(
            commands.first().map(String::as_str),
            Some(DisplayHelperAction::Enable.command_id())
        );
        assert_eq!(
            commands.last().map(String::as_str),
            Some(DisplayHelperAction::Restore.command_id())
        );
        assert!(
            !commands
                .iter()
                .any(|id| id == DisplayHelperAction::SuperScreen.command_id())
        );
        assert_eq!(state.live_second_display, Some(false));
        assert!(state.live_second_listed);
    }

    #[allow(dead_code, reason = "installed playback fixture only")]
    pub fn assert_existing_extension_untouched(&self) {
        let state = self.transcript.lock().unwrap();
        assert_eq!(state.supercmd_requests, 0);
        assert_eq!(state.fixed_lease.attempts, 0);
    }

    #[allow(dead_code, reason = "installed playback fixture only")]
    pub fn assert_delayed_peer_inventory(&self, observed_hidden_reads: usize, launched: bool) {
        let state = self.transcript.lock().unwrap();
        assert!(state.hidden_peer_reads >= observed_hidden_reads);
        assert_eq!(
            (state.launches, state.resumes, state.cancels),
            (usize::from(launched), 0, 0)
        );
    }

    pub fn set_second_display_active(&self) {
        let mut state = self.transcript.lock().unwrap();
        assert_eq!(state.running_app, Some(DESKTOP_APP_ID));
        *state
            .live_second_display
            .as_mut()
            .expect("live display fixture") = true;
    }

    pub fn assert_live_displays_updated(&self) {
        let state = self.transcript.lock().unwrap();
        assert_eq!(state.live_second_display, Some(true));
        assert!(
            state.live_second_listed,
            "client fetched the updated display inventory"
        );
        assert_eq!((state.launches, state.resumes, state.cancels), (1, 0, 0));
        assert_eq!(state.running_app, Some(DESKTOP_APP_ID));
    }

    /// Update capture after the test observes an authenticated display-switch input packet.
    pub fn set_extension_capture(&self, display_id: &str) {
        let mut state = self.transcript.lock().unwrap();
        assert_eq!(state.running_app, Some(DESKTOP_APP_ID));
        assert!(
            state.extension_capture.is_some(),
            "desktop extension fixture"
        );
        state.extension_capture = Some(match display_id {
            id if id == PRIMARY.id && !state.helper_super_active => &PRIMARY,
            id if id == SECONDARY.id && state.live_second_display == Some(true) => &SECONDARY,
            _ => panic!("unknown or inactive desktop extension display {display_id}"),
        });
    }

    pub fn assert_desktop_extension_roundtrip(&self) {
        self.assert_desktop_helper_roundtrip(DisplayHelperAction::Enable);
    }

    pub fn assert_desktop_super_screen_roundtrip(&self) {
        self.assert_desktop_helper_roundtrip(DisplayHelperAction::SuperScreen);
    }

    fn assert_desktop_helper_roundtrip(&self, action: DisplayHelperAction) {
        let state = self.transcript.lock().unwrap();
        let helper = state
            .display_helper
            .as_ref()
            .expect("desktop extension helper");
        let activate = helper
            .requests
            .iter()
            .position(|id| id == action.command_id())
            .expect("client requested the display helper activation");
        let restore = helper
            .requests
            .iter()
            .rposition(|id| id == DisplayHelperAction::Restore.command_id())
            .expect("client requested restoration");
        assert!(activate < restore);
        assert_eq!(state.live_second_display, Some(false));
        assert!(!state.helper_super_active);
        assert!(
            state.live_second_listed,
            "client fetched the extended display inventory"
        );
        assert_eq!(
            state.extension_capture.map(|display| display.id),
            Some(PRIMARY.id)
        );
        assert_eq!((state.launches, state.resumes, state.cancels), (1, 0, 0));
        assert_eq!(state.running_app, Some(DESKTOP_APP_ID));
    }

    pub fn super_screen_resume_count(&self) -> usize {
        self.transcript.lock().unwrap().resumes
    }

    pub fn assert_super_screen_restored(&self) {
        let state = self.transcript.lock().unwrap();
        assert_eq!((state.launches, state.resumes, state.cancels), (1, 2, 0));
        assert_eq!(state.running_app, Some(DESKTOP_APP_ID));
    }

    pub fn super_screen_reconnect_count(&self) -> usize {
        let state = self.transcript.lock().unwrap();
        state
            .super_screen
            .as_ref()
            .map_or(0, |video| video.reconnects)
    }

    /// Positive readbacks after the initial launch, first resume and second resume.
    pub fn super_screen_capture_reads(&self) -> [usize; 3] {
        let state = self.transcript.lock().unwrap();
        state
            .super_screen
            .as_ref()
            .map_or([0; 3], |video| video.current_reads)
    }

    pub fn assert_super_screen_recovered(&self) {
        self.assert_super_screen_restored();
        assert_eq!(self.super_screen_reconnect_count(), 1);
        assert!(
            self.super_screen_capture_reads()
                .iter()
                .all(|reads| *reads > 0)
        );
    }

    pub fn dual_secondary_resume_count(&self) -> usize {
        let state = self.transcript.lock().unwrap();
        usize::from(state.dual_secondary.is_some())
    }

    pub fn dual_capture_reads(&self) -> (usize, usize) {
        let state = self.transcript.lock().unwrap();
        (
            state
                .dual_primary
                .as_ref()
                .map_or(0, |video| video.current_reads),
            state
                .dual_secondary
                .as_ref()
                .map_or(0, |video| video.current_reads),
        )
    }

    pub fn assert_dual_capture_attempted(&self) {
        assert_eq!(self.dual_secondary_resume_count(), 1);
        let (primary_reads, secondary_reads) = self.dual_capture_reads();
        assert!(primary_reads > 0 && secondary_reads > 0);
        let state = self.transcript.lock().unwrap();
        let primary = state.dual_primary.as_ref().expect("primary video launch");
        let secondary = state
            .dual_secondary
            .as_ref()
            .expect("secondary video resume");
        let same_source = self.dual_same_source.expect("dual fixture mode");
        assert_ne!(primary.unique_id, secondary.unique_id);
        assert_eq!(primary.capture.id, PRIMARY.id);
        assert_eq!(
            secondary.capture.id,
            if same_source {
                PRIMARY.id
            } else {
                SECONDARY.id
            }
        );
        assert_eq!(state.pinned_clients.len(), 2);
        assert_eq!((state.launches, state.resumes, state.cancels), (1, 1, 0));
        assert_eq!(state.running_app, Some(DESKTOP_APP_ID));
    }

    /// Capture (input key, input IV) generated by the loopback client, published
    /// after authenticating its launch request and before replying with RTSP.
    pub fn input_key_material(&self) -> Arc<Mutex<Option<InputKeyMaterial>>> {
        self.launch_input.clone()
    }
}

fn escape_loopback_rtsp(rtsp_url: &str) -> String {
    let rtsp_url = url::Url::parse(rtsp_url).expect("well-formed loopback RTSP URL");
    assert_eq!(rtsp_url.scheme(), "rtsp");
    assert_eq!(rtsp_url.host_str(), Some("127.0.0.1"));
    assert!(rtsp_url.port().is_some_and(|port| port != 0));
    assert!(rtsp_url.username().is_empty() && rtsp_url.password().is_none());
    rtsp_url
        .as_str()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let mut failed = false;
        for worker in self.workers.drain(..) {
            worker.thread().unpark();
            failed |= worker.join().is_err();
        }
        if !thread::panicking() {
            assert!(!failed, "loopback Foundation worker failed");
        }
    }
}

fn bind_loopback() -> TcpListener {
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    socket
}

fn worker(
    name: &str,
    listener: TcpListener,
    shutdown: Arc<AtomicBool>,
    mut on_connection: impl FnMut(TcpStream) + Send + 'static,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            while !shutdown.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((socket, address)) => {
                        assert_eq!(address.ip(), Ipv4Addr::LOCALHOST);
                        socket.set_nonblocking(false).unwrap();
                        socket.set_read_timeout(Some(SOCKET_LIMIT)).unwrap();
                        socket.set_write_timeout(Some(SOCKET_LIMIT)).unwrap();
                        on_connection(socket);
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::park_timeout(Duration::from_millis(5));
                    }
                    Err(error) => panic!("loopback accept failed: {error}"),
                }
            }
        })
        .unwrap()
}

struct Request {
    path: String,
    args: BTreeMap<String, String>,
    duplicate_query: bool,
    body: Vec<u8>,
    clipboard_mime: Option<String>,
}

const CLIPBOARD_TEST_PATH: &str = "/api/v1/clipboard/blob";

impl Request {
    fn arg(&self, name: &str) -> Option<&str> {
        self.args.get(name).map(String::as_str)
    }

    fn bytes(&self, name: &str) -> Vec<u8> {
        hex::decode(self.arg(name).unwrap()).expect("well-formed hex in client pairing request")
    }
}

fn read_request(stream: &mut impl Read) -> io::Result<Request> {
    const LIMIT: u64 = 16 * 1024;
    let mut buffered = BufReader::new(stream);
    let mut reader = (&mut buffered).take(LIMIT);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut request = line.split_ascii_whitespace();
    let (Some(method @ ("GET" | "POST")), Some(target), Some("HTTP/1.1")) =
        (request.next(), request.next(), request.next())
    else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a loopback HTTP request",
        ));
    };
    let target = url::Url::parse(&format!("http://127.0.0.1{target}")).map_err(io::Error::other)?;
    let post_scale = method == "POST" && target.path() == "/display-scale";
    let post_clipboard = method == "POST" && target.path() == CLIPBOARD_TEST_PATH;
    if method != "GET" && !post_scale && !post_clipboard {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected fixture POST",
        ));
    }
    let mut content_length = 0;
    let mut clipboard_mime = None;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "missing HTTP headers",
            ));
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if (post_scale || post_clipboard) && name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().map_err(io::Error::other)?;
            }
            if post_clipboard && name.eq_ignore_ascii_case("x-clipboard-mime") {
                clipboard_mime = Some(value.trim().to_owned());
            }
        }
    }
    let body_limit = if post_clipboard {
        512 * 1024
    } else {
        reader.limit()
    };
    if content_length as u64 >= body_limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "fixture POST is too large",
        ));
    }
    let mut body = vec![0; content_length];
    reader.into_inner().read_exact(&mut body)?;
    let query: Vec<_> = target.query_pairs().into_owned().collect();
    let count = query.len();
    let args: BTreeMap<_, _> = query.into_iter().collect();
    Ok(Request {
        path: target.path().to_owned(),
        duplicate_query: count != args.len(),
        args,
        body,
        clipboard_mime,
    })
}

fn send_response(socket: &mut impl Write, status: &str, body: impl AsRef<[u8]>) -> io::Result<()> {
    let body = body.as_ref();
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    socket.write_all(body)?;
    socket.flush()
}

fn serve_clipboard_blob(
    request: &Request,
    stream: &mut StreamOwned<ServerConnection, TcpStream>,
    transcript: &Mutex<Transcript>,
) -> Option<io::Result<()>> {
    let download_id = request
        .path
        .strip_prefix(CLIPBOARD_TEST_PATH)?
        .strip_prefix('/');
    if download_id.is_none() && request.clipboard_mime.is_none() {
        return None;
    }
    let certificate = stream.conn.peer_certificates()?.first()?;
    let mut state = transcript.lock().unwrap();
    assert!(
        state
            .pinned_clients
            .iter()
            .any(|client| &client.certificate == certificate)
    );
    if let Some(id) = download_id {
        let payload = state.clipboard_blobs.get(id).cloned();
        drop(state);
        return Some(match payload {
            Some(bytes) => send_response(stream, "200 OK", bytes),
            None => send_response(stream, "404 Not Found", ""),
        });
    }
    assert_eq!(request.clipboard_mime.as_deref(), Some("image/png"));
    let size = request.body.len();
    state
        .clipboard_blobs
        .insert("uploaded-png".into(), request.body.clone());
    drop(state);
    Some(send_response(
        stream,
        "200 OK",
        json!({"id": "uploaded-png", "size": size}).to_string(),
    ))
}

fn server_info(
    paired: bool,
    tls_port: u16,
    running_app: Option<u32>,
    host_id: &str,
    pinned_output: Option<&str>,
    display_lease: Option<FixedLeaseVersion>,
) -> String {
    let (state, game) = match running_app {
        Some(app_id) => ("SUNSHINE_SERVER_BUSY", app_id),
        None => ("SUNSHINE_SERVER_FREE", 0),
    };
    let pin = pinned_output
        .map(|id| format!("<DeskFerryCaptureOutputId>{id}</DeskFerryCaptureOutputId>"))
        .unwrap_or_default();
    let lease = display_lease
        .map(|version| {
            format!(
                "<DeskFerryDisplayLeaseVersion>{}</DeskFerryDisplayLeaseVersion>",
                version as u8
            )
        })
        .unwrap_or_default();
    format!(
        r#"<root status_code="200"><hostname>Foundation mock</hostname>
        <uniqueid>{host_id}</uniqueid><appversion>7.1.430.-1</appversion>
        <state>{state}</state><currentgame>{game}</currentgame><PairStatus>{}</PairStatus>
        <HttpsPort>{tls_port}</HttpsPort><ServerCodecModeSupport>1</ServerCodecModeSupport>{pin}{lease}</root>"#,
        u8::from(paired)
    )
}

fn pairing_response(fields: &str) -> String {
    format!(r#"<root status_code="200"><paired>1</paired>{fields}</root>"#)
}

/// Foundation 7.x pairing phases, implemented independently of the production Rust client.
/// Source: AlkaidLab/foundation-sunshine f0385d12 src/nvhttp/pairing.cpp:658-805.
fn serve_http(
    request: &Request,
    credentials: &HostCredentials,
    pairing: &mut Option<PendingPair>,
    transcript: &Mutex<Transcript>,
    tls_port: u16,
    host_id: &str,
    user_pin: Option<&UserPin>,
) -> String {
    match (request.path.as_str(), request.arg("phrase")) {
        ("/serverinfo", _) => {
            return server_info(false, tls_port, None, host_id, Some("unpaired-spoof"), None);
        }
        ("/unpair", _) => {
            let unique_id = request.arg("uniqueid").expect("unpairing client identity");
            if pairing
                .as_ref()
                .is_some_and(|pending| pending.client.unique_id == unique_id)
            {
                pairing.take();
            }
            let mut record = transcript.lock().unwrap();
            record.unpairs += 1;
            record
                .pinned_clients
                .retain(|client| client.unique_id != unique_id);
            return pairing_response("");
        }
        ("/pair", Some("getservercert")) => {
            assert!(pairing.is_none());
            let pin = match user_pin {
                Some(user_pin) => match user_pin.wait() {
                    Some(value) => value,
                    None => {
                        return r#"<root status_code="408"><paired>0</paired></root>"#.to_owned();
                    }
                },
                None => PIN.to_owned(),
            };
            let salt = request.bytes("salt");
            assert_eq!(salt.len(), 16);
            let certificate_pem = request.bytes("clientcert");
            let (_, parsed) = parse_x509_pem(&certificate_pem).expect("client transmitted a PEM");
            *pairing = Some(PendingPair {
                client: VerifiedClient {
                    certificate: CertificateDer::from(parsed.contents),
                    unique_id: request.arg("uniqueid").unwrap().to_owned(),
                },
                aes_key: digest(&[&salt, pin.as_bytes()])[..16].try_into().unwrap(),
                server_challenge: None,
                server_secret: None,
                client_hash: None,
            });
            return pairing_response(&format!(
                "<plaincert>{}</plaincert>",
                hex::encode(credentials.certificate_pem.as_bytes())
            ));
        }
        ("/pair", None) => {}
        _ => panic!("unexpected unencrypted fixture path: {}", request.path),
    }

    let pending = pairing.as_mut().expect("started pairing first");
    assert_eq!(
        request.arg("uniqueid"),
        Some(pending.client.unique_id.as_str())
    );
    if request.arg("clientchallenge").is_some() {
        assert!(pending.server_challenge.is_none());
        let challenge: [u8; 16] =
            aes_blocks(request.bytes("clientchallenge"), pending.aes_key, false)
                .try_into()
                .unwrap();
        let mut random = OsRng;
        let mut server_challenge = [0; 16];
        let mut server_secret = [0; 16];
        random.fill_bytes(&mut server_challenge);
        random.fill_bytes(&mut server_secret);
        let (_, certificate) =
            parse_x509_certificate(credentials.certificate_der.as_ref()).unwrap();
        let mut response = digest(&[
            &challenge,
            certificate.signature_value.data.as_ref(),
            &server_secret,
        ])
        .to_vec();
        response.extend(server_challenge);
        pending.server_challenge = Some(server_challenge);
        pending.server_secret = Some(server_secret);
        transcript.lock().unwrap().client_challenges.push(challenge);
        return pairing_response(&format!(
            "<challengeresponse>{}</challengeresponse>",
            hex::encode(aes_blocks(response, pending.aes_key, true))
        ));
    }
    if request.arg("serverchallengeresp").is_some() {
        assert!(pending.client_hash.is_none());
        let server_secret = pending.server_secret.expect("sent server challenge first");
        let client_hash = aes_blocks(request.bytes("serverchallengeresp"), pending.aes_key, false);
        assert_eq!(client_hash.len(), 32);
        pending.client_hash = Some(client_hash);
        let signature = credentials
            .private_key
            .sign_with_rng(
                &mut OsRng,
                Pkcs1v15Sign::new::<Sha256>(),
                &Sha256::digest(server_secret),
            )
            .unwrap();
        let mut response = server_secret.to_vec();
        response.extend(signature);
        return pairing_response(&format!(
            "<pairingsecret>{}</pairingsecret>",
            hex::encode(response)
        ));
    }

    let client_message = request.bytes("clientpairingsecret");
    assert!(client_message.len() > 16);
    let (secret, signature) = client_message.split_at(16);
    let (_, certificate) = parse_x509_certificate(pending.client.certificate.as_ref()).unwrap();
    let client_key = RsaPublicKey::from_public_key_der(certificate.public_key().raw).unwrap();
    client_key
        .verify(
            Pkcs1v15Sign::new::<Sha256>(),
            &Sha256::digest(secret),
            signature,
        )
        .expect("client demonstrated possession of the submitted certificate's private key");
    let challenge = pending
        .server_challenge
        .expect("sent server challenge first");
    let expected = digest(&[
        &challenge,
        certificate.signature_value.data.as_ref(),
        secret,
    ]);
    assert!(
        pending
            .client_hash
            .as_deref()
            .is_some_and(|hash| hash == expected)
    );
    let client = pairing.take().unwrap().client;
    let mut state = transcript.lock().unwrap();
    state
        .pinned_clients
        .retain(|previous| previous.unique_id != client.unique_id);
    state.pinned_clients.push(client);
    pairing_response("")
}

fn serve_https(
    request: &Request,
    stream: &StreamOwned<ServerConnection, TcpStream>,
    transcript: &Mutex<Transcript>,
    tls_port: u16,
    rtsp: &RtspReplies,
    launch_input: &Mutex<Option<InputKeyMaterial>>,
) -> (&'static str, String) {
    let mut state = transcript.lock().unwrap();
    let unique_id = request
        .arg("uniqueid")
        .expect("authenticated client identity");
    let peer = stream.conn.peer_certificates().unwrap().first().unwrap();
    assert!(
        state
            .pinned_clients
            .iter()
            .any(|client| client.unique_id == unique_id && &client.certificate == peer)
    );
    let virtual_only = matches!(&rtsp.scenario, FixtureScenario::SuperScreen { .. })
        && state.running_app.is_some()
        && state.resumes < 2;
    let second_present = rtsp
        .pinned_extension()
        .map_or(state.live_second_display != Some(false), |active| {
            active.load(Ordering::Acquire)
        });
    let desktop_app_id = rtsp.desktop_app_id();
    let is_primary_route = desktop_app_id == DESKTOP_APP_ID;
    let fixed_super = rtsp
        .fixed_super_screen()
        .map(|layout| *layout.lock().unwrap());
    let helper_super_active = state.helper_super_active;
    let display_rows = |second_present| {
        if let Some(fixed_super) = fixed_super {
            fixed_super.displays().to_vec()
        } else {
            fixture_displays(
                virtual_only,
                second_present,
                helper_super_active,
                rtsp.pinned_output().is_some()
                    || matches!(&rtsp.scenario, FixtureScenario::ManagedSecondary),
            )
            .collect()
        }
    };
    let body = match (request.path.as_str(), request.arg("phrase")) {
        ("/pair", Some("pairchallenge")) => {
            state.tls_pair_challenges += 1;
            pairing_response("")
        }
        ("/serverinfo", _) => {
            state.authenticated_info += 1;
            server_info(
                true,
                tls_port,
                state.running_app,
                rtsp.host_id(),
                rtsp.pinned_output(),
                fixed_super
                    .filter(|_| is_primary_route)
                    .map(|layout| layout.version),
            )
        }
        ("/applist", _) => {
            state.application_lists += 1;
            if let Some(helper) = &state.display_helper {
                helper.advertised_apps.to_owned()
            } else if desktop_app_id == DESKTOP_APP_ID {
                APP_LIST.to_owned()
            } else {
                format!(
                    r#"<root status_code="200"><App><AppTitle>Desktop</AppTitle><ID>{desktop_app_id}</ID><IsHdrSupported>0</IsHdrSupported></App></root>"#
                )
            }
        }
        ("/deskferry-display-lease", _) => {
            state.fixed_lease.attempts += 1;
            let Some(layout) = rtsp.fixed_super_screen().filter(|_| is_primary_route) else {
                return ("404 Not Found", String::new());
            };
            let args = request.args.keys().map(String::as_str).collect::<Vec<_>>();
            let operation = request
                .arg("op")
                .and_then(|op| LeaseOperation::parse(op, request.arg("step")));
            let token = request.arg("lease").and_then(lease_token);
            let app = request.arg("app").and_then(|app| app.parse::<u32>().ok());
            let (Some(operation), Some(token), Some(app)) = (operation, token, app) else {
                return (
                    "400 Bad Request",
                    fixed_display_lease_error(400, "Invalid display lease request"),
                );
            };
            let expected: &[&str] = if operation.step().is_some() {
                &[
                    "app",
                    "clientname",
                    "lease",
                    "op",
                    "step",
                    "uniqueid",
                    "uuid",
                ]
            } else {
                &["app", "clientname", "lease", "op", "uniqueid", "uuid"]
            };
            if request.duplicate_query || args != expected {
                return (
                    "400 Bad Request",
                    fixed_display_lease_error(400, "Invalid display lease request"),
                );
            }
            if app != desktop_app_id || state.running_app != Some(app) {
                return (
                    "409 Conflict",
                    fixed_display_lease_error(409, "Display lease app is not active"),
                );
            }
            let mut layout = layout.lock().unwrap();
            if !state
                .fixed_lease
                .execute(operation, token, peer, &mut layout)
            {
                return (
                    "409 Conflict",
                    fixed_display_lease_error(
                        409,
                        "Display lease ownership or order does not match",
                    ),
                );
            }
            state.fixed_super_restored |=
                operation == LeaseOperation::Restore && layout.stage == FixedSuperStage::Restored;
            DISPLAY_LEASE_ACK.to_owned()
        }
        ("/supercmd", _) => {
            state.supercmd_requests += 1;
            if fixed_super.is_some() && is_primary_route {
                return (
                    "409 Conflict",
                    fixed_display_lease_error(409, "Fixed Super Screen needs a versioned lease"),
                );
            }
            let Some(helper) = state.display_helper.as_mut() else {
                return ("404 Not Found", String::new());
            };
            assert_eq!(
                request.args.keys().map(String::as_str).collect::<Vec<_>>(),
                ["clientname", "cmdId", "uniqueid", "uuid"]
            );
            let id = request.arg("cmdId").unwrap();
            helper.requests.push(id.to_owned());
            let reply = helper.reply.to_owned();
            if let FixtureScenario::DesktopExtension { super_screen } = &rtsp.scenario {
                assert_eq!(state.running_app, Some(DESKTOP_APP_ID));
                if id == DisplayHelperAction::Enable.command_id() {
                    state.live_second_display = Some(true);
                    state.helper_super_active = false;
                } else if *super_screen && id == DisplayHelperAction::SuperScreen.command_id() {
                    state.live_second_display = Some(true);
                    state.helper_super_active = true;
                    state.extension_capture = Some(&SECONDARY);
                } else {
                    assert_eq!(id, DisplayHelperAction::Restore.command_id());
                    state.live_second_display = Some(false);
                    state.helper_super_active = false;
                    state.extension_capture = Some(&PRIMARY);
                }
            }
            if let Some(active) = rtsp.pinned_extension() {
                assert_eq!(state.running_app, Some(DESKTOP_APP_ID));
                let enable = id == DisplayHelperAction::Enable.command_id();
                assert!(enable || id == DisplayHelperAction::Restore.command_id());
                active.store(enable, Ordering::Release);
                state.live_second_display = Some(enable);
            }
            reply
        }
        ("/displays", _) => {
            state.display_lists += 1;
            state.live_second_listed |= state.live_second_display == Some(true);
            state.fixed_super_listed |=
                fixed_super.is_some_and(|layout| layout.stage == FixedSuperStage::Exclusive);
            let mut listed_second = second_present;
            if let FixtureScenario::Independent {
                topology:
                    PortTopology::Extension {
                        hidden_peer_reads, ..
                    },
                ..
            } = &rtsp.scenario
                && !is_primary_route
                && second_present
                && state.hidden_peer_reads < *hidden_peer_reads
            {
                state.hidden_peer_reads += 1;
                listed_second = false;
            }
            let displays: Vec<_> = display_rows(listed_second)
                .into_iter()
                .map(|(display, active, primary)| {
                    let mut entry = display.entry(active, primary);
                    if active
                        && primary
                        && let Some((width, height)) = state.desktop_primary_size
                    {
                        entry["width"] = json!(width);
                        entry["height"] = json!(height);
                    }
                    if active && let Some(current) = state.display_scales.get(display.id) {
                        entry["current_scale_percent"] = json!(current);
                    }
                    entry
                })
                .collect();
            json!({
                "status_code": 200,
                "count": displays.len(),
                "displays": displays,
                "vdd": { "state": "ready", "capability_version": 2 }
            })
            .to_string()
        }
        ("/launch", _) => {
            require_positive_mode(request);
            if let Some(layout) = fixed_super {
                if is_primary_route {
                    assert_eq!(layout.stage, FixedSuperStage::Original);
                } else if layout.version == FixedLeaseVersion::Transitions {
                    assert_eq!(layout.required_peer_resumes(), Some(0));
                } else {
                    assert_eq!(layout.stage, FixedSuperStage::Exclusive);
                }
            }
            match &rtsp.scenario {
                FixtureScenario::ManagedSecondary => {
                    assert_eq!(request.arg("useVdd"), Some("1"));
                    assert_eq!(request.arg("customScreenMode"), Some("4"));
                    assert_eq!(request.arg("display_name"), None);
                    assert_eq!(request.arg("physicalScreenMode"), None);
                    state.live_second_display = Some(true);
                    state.extension_capture = Some(&PINNED_ZAKO);
                }
                FixtureScenario::SuperScreen { .. } => {
                    assert_eq!(state.running_app, None);
                    require_super_screen(request);
                    state.super_screen = Some(SuperScreenVideo {
                        unique_id: unique_id.to_owned(),
                        initial_mode: request.arg("mode").unwrap().to_owned(),
                        reconnects: 0,
                        current_reads: [0; 3],
                    });
                }
                FixtureScenario::Dual { .. } => {
                    assert_eq!(state.running_app, None);
                    assert!(
                        request
                            .arg("display_name")
                            .is_none_or(|id| id == PRIMARY.id)
                    );
                    assert!(request.arg("useVdd").is_none_or(|value| value == "0"));
                    assert!(
                        request
                            .arg("customScreenMode")
                            .is_none_or(|value| value == "0")
                    );
                    state.dual_primary = Some(DualVideo::new(unique_id, &PRIMARY));
                }
                FixtureScenario::Independent {
                    display,
                    wrong_capture,
                    ..
                } => {
                    assert_eq!(state.running_app, None);
                    if display.id == PRIMARY.id && request.arg("display_name").is_none() {
                        assert!(request.arg("useVdd").is_none());
                        assert!(request.arg("customScreenMode").is_none());
                    } else {
                        require_display(request, display.id);
                    }
                    let capture = if *wrong_capture { &PRIMARY } else { *display };
                    state.dual_primary = Some(DualVideo::new(unique_id, capture));
                }
                FixtureScenario::LiveDisplays | FixtureScenario::DesktopExtension { .. } => {
                    assert_eq!(
                        state.running_app, None,
                        "live inventory keeps the original launch"
                    );
                    assert!(
                        request
                            .arg("display_name")
                            .is_none_or(|id| id == PRIMARY.id)
                    );
                    assert!(request.arg("useVdd").is_none_or(|value| value == "0"));
                    assert!(
                        request
                            .arg("customScreenMode")
                            .is_none_or(|value| value == "0")
                    );
                }
                FixtureScenario::Desktop { .. } => {
                    state
                        .desktop_launch_modes
                        .push(request.arg("mode").unwrap().to_owned());
                }
            }
            record_input(request, launch_input, desktop_app_id);
            state.launches += 1;
            state.running_app = Some(desktop_app_id);
            format!(
                r#"<root status_code="200"><gamesession>1</gamesession><sessionUrl0>{}</sessionUrl0></root>"#,
                rtsp.initial
            )
        }
        ("/resume", _) => {
            assert_eq!(state.running_app, Some(desktop_app_id));
            let url = match &rtsp.scenario {
                FixtureScenario::ManagedSecondary => {
                    require_display(request, PRIMARY.id);
                    state.live_second_display = Some(false);
                    state.extension_capture = Some(&PRIMARY);
                    &rtsp.initial
                }
                FixtureScenario::SuperScreen {
                    resume_urls,
                    reconnect_before_physical,
                } => {
                    let stage = state.resumes;
                    let url = resume_urls
                        .get(stage)
                        .expect("at most two authenticated Super Screen resumes");
                    let video = state
                        .super_screen
                        .as_mut()
                        .expect("managed Super Screen launch before resume");
                    assert_eq!(unique_id, video.unique_id);
                    if *reconnect_before_physical && stage == 0 {
                        require_super_screen(request);
                        assert_eq!(request.arg("mode"), Some(video.initial_mode.as_str()));
                        video.reconnects += 1;
                    } else {
                        assert_eq!(request.arg("mode"), Some("0x0x0"));
                        require_display(request, PRIMARY.id);
                    }
                    url
                }
                FixtureScenario::Dual {
                    secondary_url,
                    same_source,
                } => {
                    require_positive_mode(request);
                    require_display(request, SECONDARY.id);
                    let primary = state
                        .dual_primary
                        .as_ref()
                        .expect("primary video launch before secondary resume");
                    assert_ne!(unique_id, primary.unique_id);
                    assert!(
                        state.dual_secondary.is_none(),
                        "one secondary video resume per fixture"
                    );
                    let capture = if *same_source { &PRIMARY } else { &SECONDARY };
                    state.dual_secondary = Some(DualVideo::new(unique_id, capture));
                    secondary_url
                }
                FixtureScenario::LiveDisplays | FixtureScenario::DesktopExtension { .. } => {
                    panic!("live inventory must not resume the stream")
                }
                FixtureScenario::Independent {
                    display,
                    resume_urls,
                    ..
                } => {
                    if let Some(layout) = fixed_super {
                        if layout.version == FixedLeaseVersion::Standalone {
                            assert!(is_primary_route);
                            assert_eq!(layout.stage, FixedSuperStage::Restored);
                            assert_eq!(state.fixed_super_named_after_restore, [true, true]);
                        } else if is_primary_route {
                            assert!(layout.follows_demote());
                            assert_eq!(state.fixed_transition_named_after_demote, [true, true]);
                        } else {
                            assert_eq!(layout.required_peer_resumes(), Some(state.resumes + 1));
                        }
                    }
                    if !resume_urls.is_empty() {
                        if display.id == PRIMARY.id && request.arg("display_name").is_none() {
                            assert!(request.arg("useVdd").is_none());
                            assert!(request.arg("customScreenMode").is_none());
                        } else {
                            require_display(request, display.id);
                        }
                        let original = state
                            .dual_primary
                            .as_ref()
                            .expect("original Desktop launch");
                        assert_eq!(unique_id, original.unique_id);
                        resume_urls
                            .get(state.resumes)
                            .expect("one media fixture per resume")
                    } else {
                        require_display(request, display.id);
                        &rtsp.initial
                    }
                }
                FixtureScenario::Desktop { resume } => {
                    let Some((urls, available)) = resume else {
                        return ("404 Not Found", String::new());
                    };
                    state
                        .desktop_resume_modes
                        .push(request.arg("mode").unwrap().to_owned());
                    if !available.load(Ordering::Acquire) {
                        state.unavailable_resumes += 1;
                        return ("503 Service Unavailable", String::new());
                    }
                    urls.get(state.resumes)
                        .expect("one media fixture per resume")
                }
            };
            record_input(request, launch_input, desktop_app_id);
            state.resumes += 1;
            format!(
                r#"<root status_code="200"><resume>1</resume><sessionUrl0>{url}</sessionUrl0></root>"#
            )
        }
        ("/cancel", _) => {
            state.cancels += 1;
            state.running_app = None;
            state.dual_primary = None;
            state.dual_secondary = None;
            r#"<root status_code="200"><cancel>1</cancel></root>"#.to_owned()
        }
        ("/display-scale", _) => {
            let request: Value = serde_json::from_slice(&request.body).expect("display scale JSON");
            let target = request["device_id"].as_str().expect("explicit display ID");
            let percent =
                u32::try_from(request["scale_percent"].as_u64().expect("scale percent")).unwrap();
            let Some((display, _, _)) = display_rows(second_present)
                .into_iter()
                .find(|(display, active, _)| *active && display.id == target)
            else {
                return ("404 Not Found", String::new());
            };
            assert!([100, 125, 150].contains(&percent));
            state
                .display_scale_requests
                .push((target.to_owned(), percent));
            let previous = state
                .display_scales
                .get(target)
                .copied()
                .unwrap_or(display.scale);
            let restart = state.scale_change_needs_restart;
            let current = if restart { previous } else { percent };
            state.display_scales.insert(target.to_owned(), current);
            json!({
                "status_code": 200,
                "success": true,
                "device_id": target,
                "display_name": format!(r"\\.\DISPLAY{}", display.number),
                "previous_scale_percent": previous,
                "current_scale_percent": current,
                "supported_scale_percents": [100, 125, 150],
                "restart_required": restart,
                "effective_immediately": !restart,
            })
            .to_string()
        }
        ("/display-scale-options", _) => {
            if is_primary_route && let Some(layout) = fixed_super {
                let index = match request.arg("device_id") {
                    Some(id) if id == PRIMARY.id => Some(0),
                    Some(id) if id == SECONDARY.id => Some(1),
                    _ => None,
                };
                if let Some(index) = index {
                    if layout.stage == FixedSuperStage::Restored {
                        state.fixed_super_named_after_restore[index] = true;
                    } else if layout.follows_demote() {
                        state.fixed_transition_named_after_demote[index] = true;
                    }
                }
            }
            let stage = state.resumes;
            let fixed_capture_unavailable = fixed_super.is_some_and(|layout| {
                if is_primary_route {
                    layout.stage == FixedSuperStage::Exclusive
                        || ((layout.stage == FixedSuperStage::Restored || layout.follows_demote())
                            && stage == 0)
                } else if layout.version == FixedLeaseVersion::Transitions {
                    layout.required_peer_resumes() != Some(stage)
                } else {
                    layout.stage != FixedSuperStage::Exclusive
                }
            });
            let current = if request.arg("target") != Some("current")
                || state.running_app.is_none()
                || fixed_capture_unavailable
            {
                None
            } else if matches!(
                &rtsp.scenario,
                FixtureScenario::Dual { .. } | FixtureScenario::Independent { .. }
            ) {
                state.dual_capture(unique_id)
            } else if let Some(video) = &mut state.super_screen {
                if unique_id == video.unique_id {
                    video.current_reads[stage] += 1;
                    Some(if virtual_only { &VIRTUAL } else { &PRIMARY })
                } else {
                    None
                }
            } else {
                state.extension_capture.or(Some(&PRIMARY))
            };
            if !is_primary_route
                && current.is_some_and(|capture| capture.id == SECONDARY.id)
                && let Some(layout) = rtsp.fixed_super_screen()
            {
                layout.lock().unwrap().peer_capture_read = true;
            }
            if !is_primary_route
                && fixed_super.is_some_and(|layout| layout.peer == FixedSuperPeer::WrongCapture)
                && let Some(wrong) = current
            {
                assert_eq!(wrong.id, PRIMARY.id);
                return display_scale_options(
                    request,
                    Some(wrong),
                    std::iter::once((wrong, true, true)),
                    &state.display_scales,
                );
            }
            return display_scale_options(
                request,
                current,
                display_rows(second_present).into_iter(),
                &state.display_scales,
            );
        }
        _ => return ("404 Not Found", String::new()),
    };
    ("200 OK", body)
}

fn fixed_display_lease_error(status: u16, message: &str) -> String {
    format!(
        r#"<root status_code="{status}" status_message="{message}"><deskferryDisplayLease>0</deskferryDisplayLease></root>"#
    )
}

fn require_positive_mode(request: &Request) {
    let mode: Vec<_> = request.arg("mode").unwrap().split('x').collect();
    assert_eq!(mode.len(), 3);
    assert!(
        mode.iter()
            .all(|part| part.parse::<u32>().is_ok_and(|value| value > 0))
    );
}

fn require_display(request: &Request, id: &str) {
    assert_eq!(request.arg("display_name"), Some(id));
    assert_eq!(request.arg("useVdd"), Some("0"));
    assert_eq!(request.arg("customScreenMode"), Some("0"));
}

fn require_super_screen(request: &Request) {
    assert_eq!(request.arg("useVdd"), Some("1"));
    assert_eq!(request.arg("customScreenMode"), Some("3"));
    assert_eq!(request.arg("display_name"), None);
}

fn record_input(
    request: &Request,
    launch_input: &Mutex<Option<InputKeyMaterial>>,
    desktop_app_id: u32,
) {
    assert_eq!(
        request.arg("appid").and_then(|id| id.parse().ok()),
        Some(desktop_app_id)
    );
    let key = request
        .bytes("rikey")
        .as_slice()
        .try_into()
        .expect("16-byte input key");
    let key_id = request
        .arg("rikeyid")
        .unwrap()
        .parse::<i32>()
        .expect("signed decimal input key ID");
    let mut iv = [0; 16];
    iv[..4].copy_from_slice(&key_id.to_be_bytes());
    *launch_input.lock().unwrap() = Some((key, iv));
}

fn fixture_displays(
    virtual_only: bool,
    second_present: bool,
    helper_super_only: bool,
    pinned: bool,
) -> impl Iterator<Item = (&'static FixtureDisplay, bool, bool)> {
    let primary_active = !virtual_only && !helper_super_only;
    [
        Some((&PRIMARY, primary_active, primary_active)),
        second_present.then_some((
            if pinned { &PINNED_ZAKO } else { &SECONDARY },
            !virtual_only,
            helper_super_only,
        )),
        virtual_only.then_some((&VIRTUAL, true, true)),
    ]
    .into_iter()
    .flatten()
}

fn display_scale_options(
    request: &Request,
    current: Option<&FixtureDisplay>,
    mut displays: impl Iterator<Item = (&'static FixtureDisplay, bool, bool)>,
    current_scales: &BTreeMap<String, u32>,
) -> (&'static str, String) {
    let target = if request.arg("target") == Some("current") {
        let Some(display) = current else {
            return ("409 Conflict", r#"{"status_code":409,"success":false,"target":"current","error_code":"no_active_stream"}"#.to_owned());
        };
        Some(display.id)
    } else {
        request.arg("device_id")
    };
    let Some((display, _, primary)) =
        displays.find(|(display, active, _)| *active && target == Some(display.id))
    else {
        return (
            "404 Not Found",
            r#"{"status_code":404,"success":false,"error_code":"display_not_found"}"#.to_owned(),
        );
    };
    let mut body = display.entry(true, primary);
    if let Some(percent) = current_scales.get(display.id) {
        body["current_scale_percent"] = json!(percent);
    }
    body["status_code"] = json!(200);
    body["success"] = json!(true);
    ("200 OK", body.to_string())
}

#[test]
fn super_screen_fixture_reports_stale_capture_then_restores_original_monitors() {
    use deskferry_sunshine::{
        DisplayTarget, DisplayTransition, DynamicRange, Error, LaunchOptions,
    };

    let initial = "rtsp://127.0.0.1:9/initial";
    let stale = "rtsp://127.0.0.1:9/still-virtual";
    let restored = "rtsp://127.0.0.1:9/restored";
    let fixture = Fixture::launch_super_screen(initial, stale, restored);
    let host = Host::probe(fixture.address()).unwrap();
    let identity = Identity::generate().unwrap();
    let pin = fixture.pair(&identity).unwrap();
    let paired = host.paired(&identity, &pin).unwrap();

    assert!(matches!(
        paired.current_display(),
        Err(Error::Host { status: 409, .. })
    ));
    let before = paired.observe_topology().unwrap();
    assert_eq!(before.active_displays().count(), 2);
    let target = DisplayTarget::SuperScreen;
    assert_eq!(before.restoration_target(&target).unwrap().id, PRIMARY.id);
    let mut options = LaunchOptions {
        app_id: DESKTOP_APP_ID,
        display: target.clone(),
        ..LaunchOptions::default()
    };
    assert_eq!(
        paired
            .start(&paired.info().unwrap(), &options)
            .unwrap()
            .rtsp_url,
        initial
    );
    let virtual_screen = paired.observe_topology().unwrap();
    assert_eq!(
        virtual_screen.super_screen_state(&before, &target).state,
        DisplayTransition::Confirmed
    );
    assert_eq!(virtual_screen.current.unwrap().id, VIRTUAL.id);

    options.display = DisplayTarget::Named(PRIMARY.id.to_owned());
    let resume = || {
        paired
            .resume_preserving_display_mode(&options, DynamicRange::Sdr)
            .unwrap()
            .rtsp_url
    };
    assert_eq!(resume(), stale);
    assert_eq!(fixture.super_screen_resume_count(), 1);
    assert_eq!(paired.current_display().unwrap().id, VIRTUAL.id);
    assert_eq!(resume(), restored);
    let after = paired.observe_topology().unwrap();
    let report = after.layout_restoration_state(&before, PRIMARY.id);
    assert_eq!(report.state, DisplayTransition::Confirmed);
    assert!(report.scale_verified);
    assert_eq!(paired.info().unwrap().current_app, Some(DESKTOP_APP_ID));
    fixture.assert_super_screen_restored();
}

#[test]
fn interrupted_desktop_can_resume_after_temporary_host_failure() {
    use deskferry_sunshine::LaunchOptions;

    let initial_url = "rtsp://127.0.0.1:9/original-desktop";
    let resumed_url = "rtsp://127.0.0.1:9/resumed-desktop";
    let available = Arc::new(AtomicBool::new(false));
    let fixture =
        Fixture::launch_recoverable_desktop(initial_url, &[resumed_url], available.clone());
    let identity = Identity::generate().unwrap();
    let pin = fixture.pair(&identity).unwrap();
    let host = Host::probe(fixture.address()).unwrap();
    let paired = host.paired(&identity, &pin).unwrap();
    let options = LaunchOptions {
        app_id: DESKTOP_APP_ID,
        ..LaunchOptions::default()
    };
    assert_eq!(
        paired
            .start(&paired.info().unwrap(), &options)
            .unwrap()
            .rtsp_url,
        initial_url
    );
    for _ in 0..3 {
        assert!(paired.resume(&options).is_err());
    }
    available.store(true, Ordering::Release);
    assert_eq!(paired.resume(&options).unwrap().rtsp_url, resumed_url);
    fixture.assert_desktop_resumes(1, 3);
}

#[test]
fn same_super_screen_resumes_before_named_physical_restore() {
    use deskferry_sunshine::{DisplayTarget, DisplayTransition, DynamicRange, LaunchOptions};

    let initial_url = "rtsp://127.0.0.1:9/initial-virtual";
    let reconnected_url = "rtsp://127.0.0.1:9/resumed-virtual";
    let physical_url = "rtsp://127.0.0.1:9/restored-physical";
    let fixture = Fixture::launch_super_screen_recovery(initial_url, reconnected_url, physical_url);
    let identity = Identity::generate().unwrap();
    let pin = fixture.pair(&identity).unwrap();
    let host = Host::probe(fixture.address()).unwrap();
    let paired = host.paired(&identity, &pin).unwrap();
    let before = paired.observe_topology().unwrap();
    let target = DisplayTarget::SuperScreen;
    let mut options = LaunchOptions {
        app_id: DESKTOP_APP_ID,
        display: target.clone(),
        ..LaunchOptions::default()
    };

    assert_eq!(
        paired
            .start(&paired.info().unwrap(), &options)
            .unwrap()
            .rtsp_url,
        initial_url
    );
    let initial = paired.observe_topology().unwrap();
    assert_eq!(
        initial.super_screen_state(&before, &target).state,
        DisplayTransition::Confirmed
    );
    assert_eq!(initial.current.unwrap().id, VIRTUAL.id);
    assert_eq!(fixture.super_screen_reconnect_count(), 0);

    assert_eq!(paired.resume(&options).unwrap().rtsp_url, reconnected_url);
    let reconnected = paired.observe_topology().unwrap();
    assert_eq!(
        reconnected.super_screen_state(&before, &target).state,
        DisplayTransition::Confirmed
    );
    assert_eq!(reconnected.current.unwrap().id, VIRTUAL.id);
    assert_eq!(fixture.super_screen_capture_reads(), [1, 1, 0]);

    options.display = DisplayTarget::Named(PRIMARY.id.to_owned());
    let physical = paired
        .resume_preserving_display_mode(&options, DynamicRange::Sdr)
        .unwrap();
    assert_eq!(physical.rtsp_url, physical_url);
    let after = paired.observe_topology().unwrap();
    assert_eq!(
        after.layout_restoration_state(&before, PRIMARY.id).state,
        DisplayTransition::Confirmed
    );
    assert_eq!(paired.info().unwrap().current_app, Some(DESKTOP_APP_ID));
    assert_eq!(fixture.super_screen_capture_reads(), [1, 1, 1]);
    fixture.assert_super_screen_recovered();
}

#[test]
fn live_display_inventory_adds_a_monitor_without_resuming() {
    use deskferry_sunshine::LaunchOptions;

    let url = "rtsp://127.0.0.1:9/live-displays";
    let fixture = Fixture::launch_with_live_displays(url);
    let identity = Identity::generate().unwrap();
    let pin = fixture.pair(&identity).unwrap();
    let host = Host::probe(fixture.address()).unwrap();
    let paired = host.paired(&identity, &pin).unwrap();
    let options = LaunchOptions {
        app_id: DESKTOP_APP_ID,
        ..LaunchOptions::default()
    };
    assert_eq!(
        paired
            .start(&paired.info().unwrap(), &options)
            .unwrap()
            .rtsp_url,
        url
    );

    let before = paired.observe_topology().unwrap();
    assert_eq!(
        before
            .active_displays()
            .map(|display| display.id.as_str())
            .collect::<Vec<_>>(),
        [PRIMARY.id]
    );
    assert_eq!(before.current.unwrap().id, PRIMARY.id);

    fixture.set_second_display_active();
    let after = paired.observe_topology().unwrap();
    assert_eq!(
        after
            .active_displays()
            .map(|display| display.id.as_str())
            .collect::<Vec<_>>(),
        [PRIMARY.id, SECONDARY.id]
    );
    assert_eq!(after.current.unwrap().id, PRIMARY.id);
    assert_eq!(paired.info().unwrap().current_app, Some(DESKTOP_APP_ID));
    fixture.assert_live_displays_updated();
}

#[test]
fn desktop_extension_fixture_preserves_the_original_capture_session() {
    use deskferry_sunshine::{DisplayHelperAcknowledged, LaunchOptions};

    let url = "rtsp://127.0.0.1:9/desktop-extension";
    let fixture = Fixture::launch_desktop_extension(url);
    let identity = Identity::generate().unwrap();
    let pin = fixture.pair(&identity).unwrap();
    let paired = Host::probe(fixture.address())
        .unwrap()
        .paired(&identity, &pin)
        .unwrap();
    assert!(paired.display_helper_available(DESKTOP_APP_ID).unwrap());
    assert_eq!(
        paired
            .start(
                &paired.info().unwrap(),
                &LaunchOptions {
                    app_id: DESKTOP_APP_ID,
                    ..LaunchOptions::default()
                },
            )
            .unwrap()
            .rtsp_url,
        url
    );

    let before = paired.observe_topology().unwrap();
    assert!(before.can_confirm_extension());
    assert_eq!(before.active_displays().count(), 1);
    assert_eq!(before.current.as_ref().unwrap().id, PRIMARY.id);

    assert_eq!(
        paired
            .request_display_helper(DESKTOP_APP_ID, DisplayHelperAction::Enable)
            .unwrap(),
        DisplayHelperAcknowledged
    );
    let extended = paired.observe_topology().unwrap();
    assert_eq!(
        extended.confirmed_extension(&before).unwrap().id,
        SECONDARY.id
    );
    assert_eq!(extended.current.unwrap().id, PRIMARY.id);

    fixture.set_extension_capture(SECONDARY.id);
    assert_eq!(paired.current_display().unwrap().id, SECONDARY.id);
    fixture.set_extension_capture(PRIMARY.id);
    assert_eq!(paired.current_display().unwrap().id, PRIMARY.id);
    fixture.set_extension_capture(SECONDARY.id);
    assert_eq!(
        paired
            .request_display_helper(DESKTOP_APP_ID, DisplayHelperAction::Restore)
            .unwrap(),
        DisplayHelperAcknowledged
    );
    let restored = paired.observe_topology().unwrap();
    assert!(restored.confirms_extension_removed(&before));
    assert_eq!(restored.current.unwrap().id, PRIMARY.id);
    fixture.assert_desktop_extension_roundtrip();
}

#[test]
fn desktop_super_screen_fixture_switches_and_restores_the_original_session() {
    use deskferry_sunshine::{DisplayHelperAcknowledged, LaunchOptions};

    let url = "rtsp://127.0.0.1:9/desktop-super-screen";
    let fixture = Fixture::launch_desktop_super_screen(url);
    let identity = Identity::generate().unwrap();
    let pin = fixture.pair(&identity).unwrap();
    let paired = Host::probe(fixture.address())
        .unwrap()
        .paired(&identity, &pin)
        .unwrap();
    assert!(
        paired
            .display_helper_super_screen_available(DESKTOP_APP_ID)
            .unwrap()
    );
    let request = |action| paired.request_display_helper(DESKTOP_APP_ID, action);
    assert!(request(DisplayHelperAction::SuperScreen).is_err());
    assert_eq!(
        paired
            .start(
                &paired.info().unwrap(),
                &LaunchOptions {
                    app_id: DESKTOP_APP_ID,
                    ..LaunchOptions::default()
                },
            )
            .unwrap()
            .rtsp_url,
        url
    );
    let before = paired.observe_topology().unwrap();
    assert_eq!(before.current.as_ref().unwrap().id, PRIMARY.id);

    assert_eq!(
        request(DisplayHelperAction::SuperScreen).unwrap(),
        DisplayHelperAcknowledged
    );
    let switched = paired.observe_topology().unwrap();
    assert_eq!(
        switched.confirmed_super_screen(&before).unwrap().id,
        SECONDARY.id
    );
    assert!(switched.confirmed_extension(&before).is_none());
    assert_eq!(paired.current_display().unwrap().primary, Some(true));

    assert_eq!(
        request(DisplayHelperAction::Restore).unwrap(),
        DisplayHelperAcknowledged
    );
    let restored = paired.observe_topology().unwrap();
    assert!(restored.confirms_extension_removed(&before));
    assert_eq!(restored.current.unwrap().id, PRIMARY.id);
    fixture.assert_desktop_super_screen_roundtrip();
}

#[test]
fn dual_fixture_reports_each_authenticated_capture_including_a_shared_source() {
    use deskferry_sunshine::{DisplayTarget, Error, LaunchOptions};

    for same_source in [false, true] {
        let primary_url = "rtsp://127.0.0.1:9/primary";
        let secondary_url = "rtsp://127.0.0.1:9/secondary";
        let fixture = Fixture::launch_dual(primary_url, secondary_url, same_source);
        let host = Host::probe(fixture.address()).unwrap();
        let primary_identity = Identity::generate().unwrap();
        let secondary_identity = Identity::generate().unwrap();
        let primary_pin = fixture.pair(&primary_identity).unwrap();
        let secondary_pin = fixture.pair(&secondary_identity).unwrap();
        let primary = host.paired(&primary_identity, &primary_pin).unwrap();
        let secondary = host.paired(&secondary_identity, &secondary_pin).unwrap();
        assert_eq!(fixture.dual_capture_reads(), (0, 0));

        let mut options = LaunchOptions {
            app_id: DESKTOP_APP_ID,
            display: DisplayTarget::Named(PRIMARY.id.to_owned()),
            ..LaunchOptions::default()
        };
        let info = primary.info().unwrap();
        assert_eq!(
            primary.start(&info, &options).unwrap().rtsp_url,
            primary_url
        );
        assert_eq!(secondary.info().unwrap().current_app, Some(DESKTOP_APP_ID));
        assert!(matches!(
            secondary.current_display(),
            Err(Error::Host { status: 409, .. })
        ));

        options.display = DisplayTarget::Named(SECONDARY.id.to_owned());
        assert_eq!(secondary.resume(&options).unwrap().rtsp_url, secondary_url);
        assert_eq!(fixture.dual_secondary_resume_count(), 1);
        assert_eq!(primary.current_display().unwrap().id, PRIMARY.id);
        let captured = secondary.current_display().unwrap();
        let expected = if same_source {
            PRIMARY.id
        } else {
            SECONDARY.id
        };
        assert_eq!(captured.id, expected);
        assert_eq!(captured.primary, Some(same_source));
        assert_eq!(fixture.dual_capture_reads(), (1, 1));
        fixture.assert_dual_capture_attempted();
    }
}

#[test]
fn display_managed_secondary_preserves_primary_and_switches_back_without_global_cancel() {
    use deskferry_sunshine::{DisplayTarget, LaunchOptions};
    let host = Fixture::start(RtspReplies {
        initial: escape_loopback_rtsp("rtsp://127.0.0.1:9/managed"),
        scenario: FixtureScenario::ManagedSecondary,
    });
    let identity = Identity::generate().unwrap();
    let pin = host.pair(&identity).unwrap();
    let client = Host::probe(host.address())
        .unwrap()
        .paired(&identity, &pin)
        .unwrap();
    let before = client.observe_display_layout().unwrap();
    before.check_virtual_secondary().unwrap();
    let mut options = LaunchOptions {
        app_id: DESKTOP_APP_ID,
        display: DisplayTarget::VirtualSecondary,
        ..Default::default()
    };
    client.start(&client.info().unwrap(), &options).unwrap();
    let after = client.observe_topology().unwrap();
    assert_eq!(
        after.verified_virtual_secondary(&before).unwrap().id,
        PINNED_ZAKO.id
    );
    options.display = DisplayTarget::Named(PRIMARY.id.to_owned());
    client.start(&client.info().unwrap(), &options).unwrap();
    let restored = client.observe_topology().unwrap();
    assert!(restored.verified_capture(PRIMARY.id).is_some());
    assert!(restored.confirms_restored_display_layout(&before));
    let state = host.transcript.lock().unwrap();
    assert_eq!((state.launches, state.resumes, state.cancels), (1, 1, 0));
}

#[test]
fn display_verified_independent_ports_reject_actual_mirror_even_if_pins_are_different() {
    use deskferry_sunshine::{DisplayTarget, LaunchOptions, verify_independent_outputs};
    let (first, second) = Fixture::launch_pinned_ports(
        "rtsp://127.0.0.1:9/main",
        "rtsp://127.0.0.1:9/extension",
        true,
    );
    let pair = |host: &Fixture| {
        let identity = Identity::generate().unwrap();
        let pin = host.pair(&identity).unwrap();
        Host::probe(host.address())
            .unwrap()
            .paired(&identity, &pin)
            .unwrap()
    };
    let a = pair(&first);
    let b = pair(&second);
    assert!(verify_independent_outputs(&a, &a).is_err());
    let (main, peer) = verify_independent_outputs(&a, &b).unwrap();
    assert_eq!(
        (main.id.as_str(), peer.id.as_str()),
        (PRIMARY.id, PINNED_ZAKO.id)
    );
    let launch = |client: &deskferry_sunshine::PairedHost, app_id, output: &str| {
        client
            .start(
                &client.info().unwrap(),
                &LaunchOptions {
                    app_id,
                    display: DisplayTarget::Named(output.to_owned()),
                    ..Default::default()
                },
            )
            .unwrap();
        client.observe_topology().unwrap()
    };
    let first_capture = launch(&a, DESKTOP_APP_ID, &main.id);
    assert!(first_capture.verified_capture(&main.id).is_some());
    let second_capture = launch(&b, 37, &peer.id);
    assert!(second_capture.verified_capture(&peer.id).is_none());
    assert!(second_capture.verified_capture(&main.id).is_some());
}

#[test]
fn fixed_output_metadata_requires_the_matching_server_and_client_certificates() {
    let (first, second) = Fixture::launch_pinned_ports(
        "rtsp://127.0.0.1:9/first",
        "rtsp://127.0.0.1:9/second",
        false,
    );
    let first_identity = Identity::generate().unwrap();
    let second_identity = Identity::generate().unwrap();
    let first_pin = first.pair(&first_identity).unwrap();
    let second_pin = second.pair(&second_identity).unwrap();
    let first_host = Host::probe(first.address()).unwrap();
    let second_host = Host::probe(second.address()).unwrap();
    assert!(first_host.info.capture_output_id.is_none());
    assert!(second_host.info.capture_output_id.is_none());
    assert_ne!(first_host.info.id, second_host.info.id);
    assert_eq!(
        first_host
            .paired(&first_identity, &first_pin)
            .unwrap()
            .info()
            .unwrap()
            .capture_output_id
            .as_deref(),
        Some(PRIMARY.id)
    );
    let client = second_host.paired(&second_identity, &second_pin).unwrap();
    assert_eq!(
        client.info().unwrap().capture_output_id.as_deref(),
        Some(PINNED_ZAKO.id)
    );
    let inventory = client.displays().unwrap();
    assert_eq!(
        inventory
            .active_stable_display(PINNED_ZAKO.id)
            .unwrap()
            .kind,
        deskferry_sunshine::DisplayKind::FoundationVirtual
    );
    assert!(
        second_host
            .paired(&second_identity, &first_pin)
            .unwrap()
            .info()
            .is_err()
    );
    assert!(
        second_host
            .paired(&first_identity, &second_pin)
            .unwrap()
            .info()
            .is_err()
    );
}

#[test]
fn independent_ports_keep_pins_desktop_apps_and_capture_targets_separate() {
    use deskferry_sunshine::{DisplayTarget, LaunchOptions};

    let first_url = "rtsp://127.0.0.1:9/first";
    let second_url = "rtsp://127.0.0.1:9/second";
    let (first, second) = Fixture::launch_independent_ports(first_url, second_url);
    let first_identity = Identity::generate().unwrap();
    let second_identity = Identity::generate().unwrap();
    let first_pin = first.pair(&first_identity).unwrap();
    let second_pin = second.pair(&second_identity).unwrap();
    let first_host = Host::probe(first.address()).unwrap();
    let second_host = Host::probe(second.address()).unwrap();
    assert_ne!(first_host.info.id, second_host.info.id);
    assert!(
        second_host
            .paired(&second_identity, &first_pin)
            .unwrap()
            .info()
            .is_err()
    );
    let first_client = first_host.paired(&first_identity, &first_pin).unwrap();
    let second_client = second_host.paired(&second_identity, &second_pin).unwrap();
    let options = |app_id, id: &str| LaunchOptions {
        app_id,
        display: DisplayTarget::Named(id.to_owned()),
        ..LaunchOptions::default()
    };
    let first_options = options(first_client.apps().unwrap()[0].id, PRIMARY.id);
    let second_options = options(second_client.apps().unwrap()[0].id, SECONDARY.id);
    assert_ne!(first_options.app_id, second_options.app_id);
    assert_eq!(
        first_client
            .start(&first_client.info().unwrap(), &first_options)
            .unwrap()
            .rtsp_url,
        first_url
    );
    let idle_second = second_client.info().unwrap();
    assert_eq!(idle_second.current_app, None);
    assert_eq!(
        second_client
            .start(&idle_second, &second_options)
            .unwrap()
            .rtsp_url,
        second_url
    );
    assert_eq!(first_client.current_display().unwrap().id, PRIMARY.id);
    assert_eq!(second_client.current_display().unwrap().id, SECONDARY.id);
    first.assert_independent_desktop_launched(17);
    second.assert_independent_desktop_launched(37);

    let active_second = second_client.info().unwrap();
    assert_eq!(active_second.current_app, Some(second_options.app_id));
    assert_eq!(
        second_client
            .start(&active_second, &second_options)
            .unwrap()
            .rtsp_url,
        second_url
    );
    let state = second.transcript.lock().unwrap();
    assert_eq!((state.launches, state.resumes, state.cancels), (1, 1, 0));
}

#[test]
fn pinned_tab_ports_offer_a_fresh_resume_and_a_verifiable_wrong_capture() {
    use deskferry_sunshine::{DisplayTarget, LaunchOptions};

    let primary_url = "rtsp://127.0.0.1:9/primary";
    let secondary_url = "rtsp://127.0.0.1:9/secondary";
    let restored_url = "rtsp://127.0.0.1:9/restored";
    let (primary, secondary) =
        Fixture::launch_pinned_tab_ports(primary_url, secondary_url, restored_url, true);
    let primary_identity = Identity::generate().unwrap();
    let secondary_identity = Identity::generate().unwrap();
    let primary_pin = primary.pair(&primary_identity).unwrap();
    let secondary_pin = secondary.pair(&secondary_identity).unwrap();
    let a = Host::probe(primary.address())
        .unwrap()
        .paired(&primary_identity, &primary_pin)
        .unwrap();
    let b = Host::probe(secondary.address())
        .unwrap()
        .paired(&secondary_identity, &secondary_pin)
        .unwrap();
    assert!(a.display_helper_available(DESKTOP_APP_ID).unwrap());
    assert!(!b.display_helper_available(37).unwrap());
    let launch = |app_id, display: &FixtureDisplay| LaunchOptions {
        app_id,
        display: DisplayTarget::Named(display.id.to_owned()),
        ..LaunchOptions::default()
    };
    let primary_options = launch(DESKTOP_APP_ID, &PRIMARY);
    let secondary_options = launch(37, &SECONDARY);
    assert_eq!(
        a.start(&a.info().unwrap(), &primary_options)
            .unwrap()
            .rtsp_url,
        primary_url
    );
    assert_eq!(a.current_display().unwrap().id, PRIMARY.id);
    let secondary_info = b.info().unwrap();
    assert_eq!(
        secondary_info.capture_output_id.as_deref(),
        Some(SECONDARY.id)
    );
    assert_eq!(
        b.start(&secondary_info, &secondary_options)
            .unwrap()
            .rtsp_url,
        secondary_url
    );
    assert_eq!(b.current_display().unwrap().id, PRIMARY.id);
    assert_eq!(
        a.start(&a.info().unwrap(), &primary_options)
            .unwrap()
            .rtsp_url,
        restored_url
    );
    assert_eq!(a.current_display().unwrap().id, PRIMARY.id);
    primary.assert_pinned_tab_returned_to_original_app();
    secondary.assert_independent_desktop_launched(37);
}

#[test]
fn fixed_pair_super_screen_uses_only_the_original_helper_and_layout_proof() {
    use deskferry_sunshine::{DisplayTarget, FixedDisplayLeaseId, FixedSuperAction, LaunchOptions};

    for peer in [
        FixedSuperPeer::Active,
        FixedSuperPeer::Dormant,
        FixedSuperPeer::WrongCapture,
    ] {
        let original_url = "rtsp://127.0.0.1:9/primary";
        let secondary_url = "rtsp://127.0.0.1:9/exclusive";
        let resumed_url = "rtsp://127.0.0.1:9/restored";
        let (primary, secondary) =
            Fixture::launch_fixed_pair_super_screen(original_url, secondary_url, resumed_url, peer);
        let a_identity = Identity::generate().unwrap();
        let b_identity = Identity::generate().unwrap();
        let a_pin = primary.pair(&a_identity).unwrap();
        let b_pin = secondary.pair(&b_identity).unwrap();
        let a = Host::probe(primary.address())
            .unwrap()
            .paired(&a_identity, &a_pin)
            .unwrap();
        let b = Host::probe(secondary.address())
            .unwrap()
            .paired(&b_identity, &b_pin)
            .unwrap();
        assert!(
            a.display_helper_fixed_super_screen_available(DESKTOP_APP_ID)
                .unwrap()
        );
        assert!(!b.display_helper_fixed_super_screen_available(37).unwrap());
        assert_eq!(
            b.info().unwrap().capture_output_id.as_deref(),
            Some(SECONDARY.id)
        );
        let primary_options = LaunchOptions {
            app_id: DESKTOP_APP_ID,
            ..LaunchOptions::default()
        };
        assert_eq!(
            a.start(&a.info().unwrap(), &primary_options)
                .unwrap()
                .rtsp_url,
            original_url
        );
        let before = a.observe_topology().unwrap();
        assert!(before.can_confirm_extension());
        assert_eq!(
            before.active_displays().count(),
            if peer == FixedSuperPeer::Dormant {
                1
            } else {
                2
            }
        );
        assert_eq!(before.current.as_ref().unwrap().id, PRIMARY.id);

        let lease = FixedDisplayLeaseId::generate();
        a.request_fixed_super_screen_lease(DESKTOP_APP_ID, FixedSuperAction::Enable, &lease)
            .unwrap();
        assert!(
            a.observe_display_layout()
                .unwrap()
                .confirms_exclusive_output(SECONDARY.id)
        );
        assert!(a.current_display().is_err());
        let secondary_options = LaunchOptions {
            app_id: 37,
            display: DisplayTarget::Named(SECONDARY.id.into()),
            ..LaunchOptions::default()
        };
        assert_eq!(
            b.start(&b.info().unwrap(), &secondary_options)
                .unwrap()
                .rtsp_url,
            secondary_url
        );
        let expected = if peer == FixedSuperPeer::WrongCapture {
            PRIMARY.id
        } else {
            SECONDARY.id
        };
        assert_eq!(b.current_display().unwrap().id, expected);
        a.request_fixed_super_screen_lease(DESKTOP_APP_ID, FixedSuperAction::Renew, &lease)
            .unwrap();
        assert_eq!(primary.fixed_pair_super_renewal_count(), 1);
        a.request_fixed_super_screen_lease(DESKTOP_APP_ID, FixedSuperAction::Restore, &lease)
            .unwrap();
        let restored = a.observe_display_layout().unwrap();
        assert!(restored.confirms_restored_display_layout(&before));
        assert_eq!(
            restored.active_displays().next().unwrap().system_name,
            r"\\.\DISPLAY4"
        );
        assert!(a.current_display().is_err());
        assert_eq!(a.resume(&primary_options).unwrap().rtsp_url, resumed_url);
        let captured = a.current_display().unwrap();
        assert_eq!(captured.id, PRIMARY.id);
        assert_eq!(captured.system_name, r"\\.\DISPLAY4");
        primary.assert_fixed_pair_super_restored(true, false);
        secondary.assert_fixed_pair_super_peer_preserved();
    }
}

#[test]
fn fixed_display_lease_rejects_late_enable_and_foreign_owner_or_token() {
    use FixedSuperAction::{Enable, Renew, Restore};
    use deskferry_sunshine::{Error, FixedDisplayLeaseId, FixedSuperAction, LaunchOptions};

    let (primary, _secondary) = Fixture::launch_fixed_pair_super_screen(
        "rtsp://127.0.0.1:9/primary",
        "rtsp://127.0.0.1:9/exclusive",
        "rtsp://127.0.0.1:9/restored",
        FixedSuperPeer::Active,
    );
    let owner_identity = Identity::generate().unwrap();
    let foreign_identity = Identity::generate().unwrap();
    let owner_pin = primary.pair(&owner_identity).unwrap();
    let foreign_pin = primary.pair(&foreign_identity).unwrap();
    assert_eq!(owner_pin, foreign_pin);
    let host = Host::probe(primary.address()).unwrap();
    assert!(!host.info.fixed_display_lease);
    let owner = host.paired(&owner_identity, &owner_pin).unwrap();
    let foreign = host.paired(&foreign_identity, &foreign_pin).unwrap();
    assert!(owner.info().unwrap().fixed_display_lease);
    let owner_request =
        |action, lease| owner.request_fixed_super_screen_lease(DESKTOP_APP_ID, action, lease);
    let foreign_request =
        |action, lease| foreign.request_fixed_super_screen_lease(DESKTOP_APP_ID, action, lease);
    let conflict = |result| {
        assert!(matches!(result, Err(Error::Host { status: 409, .. })));
    };

    let delayed = FixedDisplayLeaseId::generate();
    conflict(owner_request(Enable, &delayed));
    let options = LaunchOptions {
        app_id: DESKTOP_APP_ID,
        ..LaunchOptions::default()
    };
    owner.start(&owner.info().unwrap(), &options).unwrap();
    let before = owner.observe_topology().unwrap();
    assert_eq!(before.current.as_ref().unwrap().id, PRIMARY.id);
    let original_name = before.current.as_ref().unwrap().system_name.clone();

    owner_request(Restore, &delayed).unwrap();
    owner_request(Restore, &delayed).unwrap();
    conflict(foreign_request(Restore, &delayed));
    conflict(owner_request(Enable, &delayed));
    conflict(owner_request(Renew, &delayed));
    assert_eq!(owner.current_display().unwrap().system_name, original_name);

    let active = FixedDisplayLeaseId::generate();
    let different = FixedDisplayLeaseId::generate();
    owner_request(Enable, &active).unwrap();
    for action in [Enable, Renew, Restore] {
        conflict(foreign_request(action, &active));
        conflict(owner_request(action, &different));
    }
    conflict(owner.request_fixed_super_screen_lease(37, Renew, &active));
    owner_request(Restore, &delayed).unwrap();
    assert!(
        owner
            .observe_display_layout()
            .unwrap()
            .confirms_exclusive_output(SECONDARY.id)
    );
    owner_request(Renew, &active).unwrap();
    owner_request(Restore, &active).unwrap();
    owner_request(Restore, &active).unwrap();
    assert!(
        owner
            .observe_display_layout()
            .unwrap()
            .confirms_restored_display_layout(&before)
    );
    conflict(owner_request(Enable, &active));
    owner_request(Enable, &different).unwrap();
    owner_request(Restore, &different).unwrap();
    assert!(
        owner
            .observe_display_layout()
            .unwrap()
            .confirms_restored_display_layout(&before)
    );
}

#[test]
fn ordered_extension_lease_rejects_a_delayed_promote_after_demote() {
    use FixedSuperAction::{Demote, Extend, Promote, Renew, Restore};
    use deskferry_sunshine::{
        DisplayTarget, Error, FixedDisplayLeaseId, FixedSuperAction, LaunchOptions,
    };

    let primary_urls = [
        "rtsp://127.0.0.1:9/primary",
        "rtsp://127.0.0.1:9/after-demote",
    ];
    let secondary_urls = [
        "rtsp://127.0.0.1:9/extended",
        "rtsp://127.0.0.1:9/exclusive",
        "rtsp://127.0.0.1:9/extended-again",
    ];
    let (primary, secondary) =
        Fixture::launch_fixed_super_transition_pair(primary_urls, secondary_urls);
    let a_identity = Identity::generate().unwrap();
    let foreign_identity = Identity::generate().unwrap();
    let b_identity = Identity::generate().unwrap();
    let a_pin = primary.pair(&a_identity).unwrap();
    let foreign_pin = primary.pair(&foreign_identity).unwrap();
    let b_pin = secondary.pair(&b_identity).unwrap();
    let host = Host::probe(primary.address()).unwrap();
    let a = host.paired(&a_identity, &a_pin).unwrap();
    let foreign = host.paired(&foreign_identity, &foreign_pin).unwrap();
    let b = Host::probe(secondary.address())
        .unwrap()
        .paired(&b_identity, &b_pin)
        .unwrap();
    assert!(
        a.display_helper_fixed_transition_available(DESKTOP_APP_ID)
            .unwrap()
    );
    assert!(!b.display_helper_fixed_transition_available(37).unwrap());
    assert!(!host.info.fixed_display_transition);
    let a_options = LaunchOptions {
        app_id: DESKTOP_APP_ID,
        ..LaunchOptions::default()
    };
    let b_options = LaunchOptions {
        app_id: 37,
        display: DisplayTarget::Named(SECONDARY.id.into()),
        ..LaunchOptions::default()
    };
    assert_eq!(
        a.start(&a.info().unwrap(), &a_options).unwrap().rtsp_url,
        primary_urls[0]
    );
    let before = a.observe_topology().unwrap();
    assert_eq!(before.active_displays().count(), 1);
    let lease = FixedDisplayLeaseId::generate();
    let other_lease = FixedDisplayLeaseId::generate();
    let request = |action| a.request_fixed_super_screen_lease(DESKTOP_APP_ID, action, &lease);
    let conflict = |result| assert!(matches!(result, Err(Error::Host { status: 409, .. })));
    request(Extend).unwrap();
    let extended = a.observe_topology().unwrap();
    assert_eq!(
        extended.confirmed_extension(&before).unwrap().id,
        SECONDARY.id
    );
    assert_eq!(
        b.start(&b.info().unwrap(), &b_options).unwrap().rtsp_url,
        secondary_urls[0]
    );
    assert_eq!(b.current_display().unwrap().id, SECONDARY.id);

    conflict(request(Promote(2)));
    conflict(request(Demote(1)));
    conflict(a.request_fixed_super_screen_lease(DESKTOP_APP_ID, Promote(1), &other_lease));
    conflict(foreign.request_fixed_super_screen_lease(DESKTOP_APP_ID, Promote(1), &lease));
    request(Promote(1)).unwrap();
    request(Promote(1)).unwrap();
    assert!(
        a.observe_display_layout()
            .unwrap()
            .confirms_exclusive_output(SECONDARY.id)
    );
    assert!(a.current_display().is_err());
    assert_eq!(b.resume(&b_options).unwrap().rtsp_url, secondary_urls[1]);
    assert_eq!(b.current_display().unwrap().id, SECONDARY.id);

    request(Demote(2)).unwrap();
    conflict(request(Promote(1)));
    conflict(request(Promote(2)));
    conflict(foreign.request_fixed_super_screen_lease(DESKTOP_APP_ID, Restore, &lease));
    conflict(
        a.request_display_helper(DESKTOP_APP_ID, DisplayHelperAction::Restore)
            .map(|_| ()),
    );
    request(Demote(2)).unwrap();
    let again = a.observe_display_layout().unwrap();
    assert!(again.confirms_restored_display_layout(&extended));
    assert_eq!(again.active_displays().count(), 2);
    assert_eq!(a.resume(&a_options).unwrap().rtsp_url, primary_urls[1]);
    assert_eq!(a.current_display().unwrap().id, PRIMARY.id);
    assert_eq!(b.resume(&b_options).unwrap().rtsp_url, secondary_urls[2]);
    assert_eq!(b.current_display().unwrap().id, SECONDARY.id);

    request(Renew).unwrap();
    request(Restore).unwrap();
    conflict(request(Promote(3)));
    assert!(
        a.observe_display_layout()
            .unwrap()
            .confirms_restored_display_layout(&before)
    );
    assert_eq!(a.info().unwrap().current_app, Some(DESKTOP_APP_ID));
    assert_eq!(b.info().unwrap().current_app, Some(37));
}

#[test]
fn display_helper_requests_only_the_enrolled_actions_on_the_active_desktop() {
    use deskferry_sunshine::{DisplayHelperAcknowledged, Error, LaunchOptions};

    let fixture = Fixture::launch("rtsp://127.0.0.1:9/display-helper");
    let identity = Identity::generate().unwrap();
    let pin = fixture.pair(&identity).unwrap();
    let paired = Host::probe(fixture.address())
        .unwrap()
        .paired(&identity, &pin)
        .unwrap();
    let request = |action| paired.request_display_helper(DESKTOP_APP_ID, action);

    assert!(!paired.display_helper_available(DESKTOP_APP_ID).unwrap());
    assert!(matches!(
        request(DisplayHelperAction::Enable),
        Err(Error::DisplayHelper(_))
    ));
    fixture.transcript.lock().unwrap().display_helper = Some(DisplayHelperFixture {
        advertised_apps: DISPLAY_HELPER_APP_LIST,
        reply: DISPLAY_HELPER_ACK,
        requests: Vec::new(),
    });
    assert!(paired.display_helper_available(DESKTOP_APP_ID).unwrap());
    assert!(!paired.display_helper_available(23).unwrap());
    assert!(matches!(
        request(DisplayHelperAction::Enable),
        Err(Error::DisplayHelper(_))
    ));
    fixture.transcript.lock().unwrap().running_app = Some(23);
    assert!(matches!(
        request(DisplayHelperAction::Enable),
        Err(Error::DisplayHelper(_))
    ));
    assert!(
        fixture
            .transcript
            .lock()
            .unwrap()
            .display_helper
            .as_ref()
            .unwrap()
            .requests
            .is_empty()
    );
    fixture.transcript.lock().unwrap().running_app = None;

    paired
        .start(
            &paired.info().unwrap(),
            &LaunchOptions {
                app_id: DESKTOP_APP_ID,
                ..LaunchOptions::default()
            },
        )
        .unwrap();
    assert_eq!(
        request(DisplayHelperAction::Enable).unwrap(),
        DisplayHelperAcknowledged
    );
    assert!(
        !paired
            .display_helper_super_screen_available(DESKTOP_APP_ID)
            .unwrap()
    );
    assert!(matches!(
        request(DisplayHelperAction::SuperScreen),
        Err(Error::DisplayHelper(_))
    ));
    assert_eq!(
        request(DisplayHelperAction::Restore).unwrap(),
        DisplayHelperAcknowledged
    );
    {
        let mut state = fixture.transcript.lock().unwrap();
        let helper = state.display_helper.as_mut().unwrap();
        assert_eq!(
            helper.requests,
            ["deskferry-display-enable", "deskferry-display-restore"]
        );
        helper.reply = r#"<root status_code="200"><supercmd>0</supercmd></root>"#;
    }
    assert!(matches!(
        request(DisplayHelperAction::Restore),
        Err(Error::Response("supercmd"))
    ));
}

fn digest(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    hash.finalize().into()
}

fn aes_blocks(mut input: Vec<u8>, key: [u8; 16], encrypt: bool) -> Vec<u8> {
    assert!(!input.is_empty() && input.len().is_multiple_of(16));
    let cipher = Aes128::new(&Array::from(key));
    for block in input.as_chunks_mut::<16>().0 {
        let mut operation = Array::from(*block);
        if encrypt {
            cipher.encrypt_block(&mut operation);
        } else {
            cipher.decrypt_block(&mut operation);
        }
        *block = operation.into();
    }
    input
}
