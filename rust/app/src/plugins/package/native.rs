use super::{BTreeMap, Entry, Value, hex};
use ring::signature::{ED25519, UnparsedPublicKey};

// Independent of the application updater key. No trust-on-first-use or dev bypass.
pub(super) const PUBLISHER: [u8; 32] = [
    0x48, 0x17, 0x80, 0xeb, 0x96, 0xe0, 0x71, 0x88, 0x78, 0xc6, 0x10, 0x96, 0x44, 0x6a, 0x6d, 0xfc,
    0xee, 0x9c, 0x05, 0x0a, 0x0f, 0x92, 0x1f, 0x3e, 0x51, 0xe7, 0x8d, 0x5f, 0xad, 0x01, 0x7c, 0x35,
];

pub(super) fn verify(
    manifest: &Value,
    entries: &BTreeMap<String, Entry>,
    signature: &[u8],
) -> Result<(), String> {
    let mac = manifest["main"]["native"]["platform"]
        .as_str()
        .is_some_and(|p| p.starts_with("macos-"));
    let needs_broker = !mac && manifest["main"]["native"]["kind"] == "host";
    if manifest["main"]["native"]["api"] != 2
        || entries.contains_key("client.exe") == mac
        || entries.contains_key("client") != mac
        || entries.contains_key("broker.exe") != needs_broker
        || entries.contains_key("broker.ed25519") != needs_broker
    {
        return Err("Native package contents do not match the manifest".into());
    }
    let mut signed = String::from("TernDock native extension v1\n");
    for (path, entry) in entries {
        match path.as_str() {
            "signature.ed25519" => continue,
            "netcatty.plugin.json"
            | "client.exe"
            | "client"
            | "broker.exe"
            | "broker.ed25519"
            | "NOTICE.txt" => (),
            _ => return Err(format!("Unexpected native extension asset: {path}")),
        }
        signed.push_str(&format!("{path}:{}\n", hex(entry.digest.as_ref())));
    }
    UnparsedPublicKey::new(&ED25519, PUBLISHER)
        .verify(signed.as_bytes(), signature)
        .map_err(|_| "Native extension signature verification failed".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::digest::{SHA256, digest};
    use serde_json::json;

    #[cfg(windows)]
    #[test]
    #[ignore = "requires release TAURI_CONFIG and local signed adapters in TD_NATIVE_PACKAGES"]
    fn signed_adapters_round_trip_through_store() {
        use crate::plugins::store::{InstallOptions, PackageStore};
        let root = tempfile::tempdir().unwrap();
        let dir = std::path::PathBuf::from(std::env::var_os("TD_NATIVE_PACKAGES").unwrap());
        // Match Plugins::load. A synthetic compatible version let unversioned
        // QA builds pass this check and then reject both packages in Settings.
        let version = crate::desktop_context().package_info().version.to_string();
        assert_ne!(version, "0.0.0", "use the candidate build's TAURI_CONFIG");
        let store = PackageStore::open(
            root.path().join("plugins"),
            version,
            vec!["desktop.native".into()],
        )
        .unwrap();
        let mut roles = std::collections::BTreeSet::new();
        // Exercise an actual upgrade if a previously accepted signed package
        // is available. Nothing here launches a plugin or a Windows service.
        let previous = std::env::var_os("TD_PREVIOUS_NATIVE_PACKAGE").map(|file| {
            let plugin = store
                .install(std::path::Path::new(&file), InstallOptions::default())
                .unwrap();
            assert!(store.set_enabled(&plugin.id, true).unwrap().enabled);
            plugin
        });
        let mut upgraded = false;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if !path.extension().is_some_and(|e| e == "ncpkg") {
                continue;
            }
            let plugin = store
                .install(
                    &path,
                    InstallOptions {
                        enable: Some(false),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(!plugin.enabled);
            let same = store.install(&path, InstallOptions::default()).unwrap();
            assert!(!same.enabled, "re-import must never grant execution");
            assert!(store.set_enabled(&plugin.id, true).unwrap().enabled);
            let same = store
                .install(
                    &path,
                    InstallOptions {
                        enable: Some(false),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(same.enabled, "identical import must preserve existing consent");
            assert_eq!(same.archive_sha256, plugin.archive_sha256);
            let pack = store.open_active(&plugin.id).unwrap();
            let role = &plugin.manifest["main"]["native"];
            assert_eq!(role["api"], 2);
            roles.insert(role["kind"].as_str().unwrap().to_string());
            assert_eq!(pack.inspection.archive_sha256, plugin.archive_sha256);
            assert!(
                pack.read_file("client.exe", 50 * 1024 * 1024)
                    .unwrap()
                    .starts_with(b"MZ")
            );
            if role["kind"] == "host" {
                assert_eq!(pack.read_file("broker.ed25519", 64).unwrap().len(), 64);
                assert!(
                    pack.read_file("broker.exe", 50 * 1024 * 1024)
                        .unwrap()
                        .starts_with(b"MZ")
                );
            }
            if let Some(old) = previous.as_ref().filter(|p| p.id == plugin.id) {
                assert_ne!(old.active_version, plugin.active_version);
                assert_ne!(old.archive_sha256, plugin.archive_sha256);
                let restored = store
                    .restore_active_version(&plugin.id, &plugin.active_version, &old.active_version)
                    .unwrap();
                assert!(!restored.enabled);
                assert_eq!(restored.archive_sha256, old.archive_sha256);
                let updated = store
                    .restore_active_version(&plugin.id, &old.active_version, &plugin.active_version)
                    .unwrap();
                assert!(!updated.enabled);
                assert_eq!(updated.archive_sha256, plugin.archive_sha256);
                upgraded = true;
            }
        }
        assert_eq!(previous.is_some(), upgraded);
        assert!(roles.contains("desktop") && roles.contains("host"));
    }

    #[test]
    fn package_requires_api_two_and_rejects_unexpected_executables() {
        let entry = || Entry {
            size: 0,
            mode: 0,
            digest: digest(&SHA256, b""),
        };
        let mut files = BTreeMap::from([
            ("netcatty.plugin.json".into(), entry()),
            ("client.exe".into(), entry()),
        ]);
        let manifest = json!({"main":{"native":{
            "api":2, "platform":"windows-x86_64", "kind":"desktop"
        }}});
        let mut unsupported = manifest.clone();
        unsupported["main"]["native"]["api"] = json!(1);
        assert!(verify(&unsupported, &files, &[0; 64]).unwrap_err().contains("contents"));
        let check =
            |files: &BTreeMap<String, Entry>| verify(&manifest, files, &[0; 64]).unwrap_err();
        assert!(check(&files).contains("signature"));
        for asset in ["extra.dll", "host-setup.exe", "turbojpeg.dll"] {
            files.insert(asset.into(), entry());
            assert!(check(&files).contains("Unexpected"));
            files.remove(asset);
        }

        // A well-shaped but unsigned package must still fail publisher verification.
        let host = |platform: &str| json!({"main":{"native":{
            "api":2,"platform":platform,"kind":"host"
        }}});
        let windows = host("windows-x86_64");
        let mac = host("macos-aarch64");
        let error = |manifest: &Value, entries: &BTreeMap<String, Entry>| {
            verify(manifest, entries, &[0; 64]).unwrap_err()
        };
        assert!(error(&windows, &files).contains("contents"));
        files.insert("broker.exe".into(), entry());
        files.insert("broker.ed25519".into(), entry());
        assert!(error(&windows, &files).contains("signature"));
        files.remove("client.exe");
        files.insert("client".into(), entry());
        assert!(error(&mac, &files).contains("contents"));
        files.remove("broker.exe");
        assert!(error(&mac, &files).contains("contents"));
        files.remove("broker.ed25519");
        assert!(error(&mac, &files).contains("signature"));
    }
}
