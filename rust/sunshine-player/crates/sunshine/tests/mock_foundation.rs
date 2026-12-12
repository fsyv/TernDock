// SPDX-License-Identifier: GPL-3.0-or-later

#[path = "support/foundation.rs"]
mod foundation;

use deskferry_sunshine::{DisplayTarget, Error, Host, Identity, LaunchOptions};
use x509_parser::pem::parse_x509_pem;

use foundation::{Fixture, HOST_ID};

#[test]
fn foundation_pin_bootstrap_reloads_identity_and_queries_authenticated_features() {
    let rtsp_url = "rtsp://127.0.0.1:9/deskferry?one=1&two=2";
    let fixture = Fixture::launch(rtsp_url);
    let host = Host::probe(fixture.address()).unwrap();
    assert_eq!(host.info.id, HOST_ID);
    assert!(!host.info.paired);
    assert_eq!(host.info.app_version, "7.1.430.-1");
    assert_eq!(host.info.codec_modes, 1);

    let identity = Identity::generate().unwrap();
    let result = host.pair(&identity, "0123");
    assert!(
        matches!(result, Err(Error::WrongPin)),
        "incorrect PIN must fail"
    );
    assert!(fixture.transcript.lock().unwrap().pinned_clients.is_empty());

    let pin = fixture.pair(&identity).unwrap();
    let key_pem = identity.private_key_pem().unwrap();
    let restored = Identity::from_pem(identity.certificate_pem(), key_pem.as_bytes()).unwrap();
    assert_eq!(identity.unique_id(), restored.unique_id());
    assert!(fixture.pair(&restored).unwrap() == pin);

    let foreign = Identity::generate().unwrap();
    let (_, other_certificate) = parse_x509_pem(foreign.certificate_pem()).unwrap();
    let wrong_server = host.paired(&restored, &other_certificate.contents).unwrap();
    assert!(matches!(wrong_server.apps(), Err(Error::Network { .. })));
    let wrong_client = host.paired(&foreign, &pin).unwrap();
    assert!(matches!(
        wrong_client.displays(),
        Err(Error::Network { .. })
    ));

    let verified = host.paired(&restored, &pin).unwrap();
    let info = verified.info().unwrap();
    assert!(info.paired);
    let apps = verified.apps().unwrap();
    assert_eq!(
        apps.iter()
            .map(|app| (app.id, app.name.as_str(), app.hdr))
            .collect::<Vec<_>>(),
        [(17, "Desktop", false), (23, "HDR fixture", true)]
    );
    let displays = verified.displays().unwrap();
    assert_eq!(displays.displays.len(), 2);
    assert_eq!(displays.displays[1].id, "secondary-id");
    assert_eq!(displays.displays[1].height, Some(1920));
    assert!(displays.vdd.is_some_and(|driver| driver.is_ready()));

    {
        let transcript = fixture.transcript.lock().unwrap();
        assert_eq!(transcript.unpairs, 1);
        assert_eq!(transcript.client_challenges.len(), 3);
        assert!(
            transcript.client_challenges[1] != transcript.client_challenges[2],
            "client challenges must be fresh"
        );
        assert_eq!(transcript.tls_pair_challenges, 2);
        assert_eq!(transcript.authenticated_info, 3);
        assert_eq!(transcript.application_lists, 1);
        assert_eq!(transcript.display_lists, 1);
        assert!(transcript.tls_rejections >= 2);
    }

    let launch = verified
        .start(
            &info,
            &LaunchOptions {
                app_id: 17,
                width: 1280,
                height: 720,
                fps: 30,
                display: DisplayTarget::Default,
                play_audio_on_host: true,
            },
        )
        .unwrap();
    assert_eq!(launch.rtsp_url, rtsp_url);
    assert_eq!(verified.info().unwrap().current_app, Some(17));
    assert_eq!(verified.current_display().unwrap().id, "primary-id");
    fixture.assert_launched();
}
