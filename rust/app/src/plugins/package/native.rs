use super::{BTreeMap, Entry, Value, hex};
use ring::signature::{ED25519, UnparsedPublicKey};

// Independent of the application updater key. No trust-on-first-use or dev bypass.
const PUBLISHER: [u8; 32] = [
    0x48, 0x17, 0x80, 0xeb, 0x96, 0xe0, 0x71, 0x88, 0x78, 0xc6, 0x10, 0x96, 0x44, 0x6a, 0x6d, 0xfc,
    0xee, 0x9c, 0x05, 0x0a, 0x0f, 0x92, 0x1f, 0x3e, 0x51, 0xe7, 0x8d, 0x5f, 0xad, 0x01, 0x7c, 0x35,
];

pub(super) fn verify(
    manifest: &Value,
    entries: &BTreeMap<String, Entry>,
    signature: &[u8],
) -> Result<(), String> {
    let installer = manifest["main"]["native"]["hostInstaller"] == true;
    if !entries.contains_key("client.exe") || entries.contains_key("host-setup.exe") != installer {
        return Err("Native package contents do not match the manifest".into());
    }
    let mut signed = String::from("TernDock native extension v1\n");
    for (path, entry) in entries {
        match path.as_str() {
            "signature.ed25519" => continue,
            "netcatty.plugin.json"
            | "client.exe"
            | "NOTICE.txt"
            | "host-setup.exe"
            | "turbojpeg.dll" => (),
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

    #[test]
    fn package_requires_trust_and_explicit_installer_declaration() {
        let entry = || Entry {
            size: 0,
            mode: 0,
            digest: digest(&SHA256, b""),
        };
        let mut files = BTreeMap::from([
            ("netcatty.plugin.json".into(), entry()),
            ("client.exe".into(), entry()),
        ]);
        let manifest = json!({"main":{"native":{"hostInstaller":false}}});
        let check =
            |files: &BTreeMap<String, Entry>| verify(&manifest, files, &[0; 64]).unwrap_err();
        assert!(check(&files).contains("signature"));
        files.insert("extra.dll".into(), entry());
        assert!(check(&files).contains("Unexpected"));
        files.remove("extra.dll");
        files.insert("host-setup.exe".into(), entry());
        assert!(check(&files).contains("contents"));
    }
}
