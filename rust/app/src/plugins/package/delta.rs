//! Offline, signed native-package updates. The local import operation is the
//! sole consumer. Delta bytes never enter the archive store or any runtime.
//! TDDIFF01 | base SHA256 | target SHA256 | target size | operation count |
//! operations | Ed25519 signature over all preceding bytes. Integers are LE
//! u32. Each operation copies (base offset, length), except offset MAX which
//! consumes length literal bytes from the patch. No seeking in the output.
use super::{ARCHIVE_BYTES, SHA256, Value, VerifiedPackage, digest, from_bytes, hex, le32, native};
use node_semver::Version;
use ring::signature::{ED25519, UnparsedPublicKey};

const MAGIC: &[u8; 8] = b"TDDIFF01";
const HEADER: usize = 80;
const SIGNATURE: usize = 64;
const MAX_OPERATIONS: usize = 65_536;
const INVALID: &str = "扩展增量包格式无效，请重新获取完整安装包。";

pub(in crate::plugins) fn is_delta(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

pub(in crate::plugins) struct Delta<'a> {
    base: &'a [u8],
    target: &'a [u8],
    length: usize,
    count: usize,
    commands: &'a [u8],
}

impl<'a> Delta<'a> {
    pub(in crate::plugins) fn parse(bytes: &'a [u8]) -> Result<Self, String> {
        if bytes.len() < HEADER + 8 + SIGNATURE || bytes.len() as u64 > ARCHIVE_BYTES
            || !is_delta(bytes)
        {
            return Err(INVALID.into());
        }
        let (body, signature) = bytes.split_at(bytes.len() - SIGNATURE);
        // Verify the envelope before even looking up the base archive.
        UnparsedPublicKey::new(&ED25519, native::PUBLISHER)
            .verify(body, signature)
            .map_err(|_| "扩展增量包签名无效，已停止安装。")?;
        let length = le32(body, 72) as usize;
        let count = le32(body, 76) as usize;
        if length <= bytes.len() || length as u64 > ARCHIVE_BYTES
            || !(1..=MAX_OPERATIONS).contains(&count) || count * 8 > body.len() - HEADER
            || body[8..40] == body[40..72]
        {
            return Err(INVALID.into());
        }
        Ok(Self {
            base: &body[8..40],
            target: &body[40..72],
            length,
            count,
            commands: &body[HEADER..],
        })
    }

    pub(in crate::plugins) fn base_hash(&self) -> String {
        hex(self.base)
    }

    fn expand(&self, archive: &[u8]) -> Result<Vec<u8>, String> {
        if digest(&SHA256, archive).as_ref() != self.base {
            return Err("此增量包与当前安装版本不匹配，请导入完整安装包。".into());
        }
        let mut input = self.commands;
        let mut out = Vec::new();
        out.try_reserve_exact(self.length).map_err(|_| INVALID)?;
        for _ in 0..self.count {
            let (operation, rest) = input.split_at_checked(8).ok_or(INVALID)?;
            input = rest;
            let offset = le32(operation, 0);
            let len = le32(operation, 4) as usize;
            if len == 0 || len > self.length - out.len() {
                return Err(INVALID.into());
            }
            let block = if offset == u32::MAX {
                let (literal, rest) = input.split_at_checked(len).ok_or(INVALID)?;
                input = rest;
                literal
            } else {
                archive.get(offset as usize..).and_then(|s| s.get(..len)).ok_or(INVALID)?
            };
            out.extend_from_slice(block);
        }
        if !input.is_empty() || out.len() != self.length || !out.starts_with(b"PK\x03\x04")
            || digest(&SHA256, &out).as_ref() != self.target
        {
            return Err("还原后的扩展安装包校验失败，原版本未更改。".into());
        }
        Ok(out)
    }

    pub(in crate::plugins) fn reconstruct(&self, base: &VerifiedPackage) -> Result<VerifiedPackage, String> {
        // An authenticated delta is never sufficient. Check every ZIP header,
        // asset, manifest declaration and native publisher signature again.
        let next = from_bytes(self.expand(base.archive_bytes())?.into())?;
        if !upgrade(&base.inspection.manifest, &next.inspection.manifest) {
            return Err("增量包必须升级同一扩展，且版本、平台与功能类型必须匹配。".into());
        }
        Ok(next)
    }
}

fn upgrade(before: &Value, after: &Value) -> bool {
    let version = |m: &Value| m["version"].as_str().and_then(|v| Version::parse(v).ok());
    let old = &before["main"]["native"];
    let new = &after["main"]["native"];
    old.is_object() && new.is_object() && before["id"] == after["id"]
        && old["kind"] == new["kind"] && old["platform"] == new["platform"]
        && old["api"].as_u64().zip(new["api"].as_u64()).is_some_and(|(old, new)| new >= old)
        && version(before).zip(version(after)).is_some_and(|(old, new)| new > old)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cannot_switch_platform_kind_or_id_or_repackage_the_same_version() {
        let before = json!({"id":"td.remote","version":"1.2.3",
            "main":{"native":{"kind":"desktop","platform":"windows-x86_64","api":2}}});
        let mut after = before.clone();
        for version in ["1.2.2", "1.2.3", "1.2.3+build"] {
            after["version"] = json!(version);
            assert!(!upgrade(&before, &after));
        }
        after["version"] = json!("1.2.4");
        assert!(upgrade(&before, &after));
        for field in ["kind", "platform", "api"] {
            let mut other = after.clone();
            other["main"]["native"][field] = json!("other");
            assert!(!upgrade(&before, &other));
        }
        after["id"] = json!("another.id");
        assert!(!upgrade(&before, &after));
        after["main"] = json!({"browser":"main.js"});
        assert!(!upgrade(&before, &after));
    }

    #[test]
    fn signed_boundary_and_copy_or_literal_limits() {
        let mut forged = Vec::from(*MAGIC);
        forged.resize(HEADER + SIGNATURE + 8, 0);
        assert!(Delta::parse(&forged).is_err());
        let original = b"PK\x03\x04abc";
        let expected = b"PK\x03\x04xybc";
        let base = digest(&SHA256, original);
        let target = digest(&SHA256, expected);
        let ops = [
            0,0,0,0, 4,0,0,0, 255,255,255,255, 2,0,0,0, b'x',b'y',
            5,0,0,0, 2,0,0,0,
        ];
        let mut delta = Delta {
            base: base.as_ref(), target: target.as_ref(),
            count: 3, length: expected.len(), commands: &ops,
        };
        assert_eq!(delta.expand(original).unwrap(), expected);
        assert!(delta.expand(b"wrong").is_err());
        for end in 0..ops.len() {
            delta.commands = &ops[..end];
            assert!(delta.expand(original).is_err());
        }
        delta.commands = &ops;
        delta.count = 2;
        assert!(delta.expand(original).is_err());
        delta.count = 3;
        for (index, value) in [(0, 99), (4, 0), (12, 80), (16, b'z'), (18, 6)] {
            let mut bad = ops;
            bad[index] = value;
            let corrupt = Delta { commands: &bad, ..delta };
            assert!(corrupt.expand(original).is_err());
        }
    }

    #[test]
    #[ignore = "requires TD_DELTA_BASE, TD_DELTA_FULL and TD_DELTA_UPDATE signed release files"]
    fn signed_incremental_import_matches_full_archive_and_preserves_rollback() {
        use crate::plugins::store::{InstallOptions, PackageStore};
        let file = |name: &str| std::path::PathBuf::from(std::env::var_os(name).unwrap());
        let old = file("TD_DELTA_BASE");
        let full = file("TD_DELTA_FULL");
        let patch = file("TD_DELTA_UPDATE");
        let root = tempfile::tempdir().unwrap();
        let store = PackageStore::open(
            root.path().join("store"),
            crate::desktop_context().package_info().version.to_string(),
            vec!["desktop.native".to_owned()],
        ).unwrap();
        assert!(store.preview_local(&patch).is_err());
        let base = store.install(&old, InstallOptions::default()).unwrap();
        assert!(store.preview_local(&patch).is_err());
        store.set_enabled(&base.id, true).unwrap();
        let corrupt = root.path().join("corrupt.ncpkg");
        let mut changed = std::fs::read(&patch).unwrap();
        changed[HEADER] ^= 1;
        std::fs::write(&corrupt, changed).unwrap();
        assert!(store.install(&corrupt, InstallOptions::default()).is_err());
        assert!(store.get(&base.id).unwrap().unwrap().enabled);
        let expected = std::fs::read(full).unwrap();
        let verified = store.preview_local(&patch).unwrap();
        assert_eq!(verified.archive_bytes(), expected.as_slice());
        let next = store.install(&patch, InstallOptions {
            enable: Some(true), ..Default::default()
        }).unwrap();
        assert!(!next.enabled);
        assert_eq!(store.open_active(&base.id).unwrap().archive_bytes(), expected.as_slice());
        assert!(store.preview_local(&patch).is_err());
        let _ = store.failed_native_enable(&next, "probe failed".into());
        let restored = store.get(&base.id).unwrap().unwrap();
        assert!(!restored.enabled);
        assert_eq!(restored.archive_sha256, base.archive_sha256);
    }
}
