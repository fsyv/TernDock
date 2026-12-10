use std::collections::HashSet;

use icu_normalizer::ComposingNormalizer;

pub(super) fn safe_path(path: &str) -> Result<(), String> {
    let nfc = ComposingNormalizer::new_nfc();
    if path.is_empty() || !nfc.is_normalized(path) {
        return Err(format!(
            "Package path must be non-empty NFC text: {}",
            serde_json::Value::String(path.into())
        ));
    }
    if path.chars().count() > 128 {
        return Err(format!(
            "Package path exceeds 128 Unicode characters: {path}"
        ));
    }
    if path.len() > 512 {
        return Err(format!("Package path exceeds 512 UTF-8 bytes: {path}"));
    }
    let raw_segments = validate_segments(path, path)?;
    let nfkc = ComposingNormalizer::new_nfkc();
    let normalized_segments = validate_segments(&nfkc.normalize(path), path)?;
    if raw_segments != normalized_segments {
        return Err(format!(
            "Package path changes directory structure after Unicode compatibility normalization: {path}"
        ));
    }
    Ok(())
}

fn validate_segments(path: &str, original: &str) -> Result<usize, String> {
    if path.starts_with('/')
        || path.contains('\\')
        || matches!(path.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
    {
        return Err(format!(
            "Package path must be relative POSIX syntax: {original}"
        ));
    }
    let segments: Vec<_> = path.split('/').collect();
    if segments
        .iter()
        .any(|segment| matches!(*segment, "" | "." | ".."))
    {
        return Err(format!(
            "Package path contains an unsafe segment: {original}"
        ));
    }
    for segment in &segments {
        let stem = segment
            .split_once('.')
            .map_or(*segment, |(stem, _)| stem)
            .to_ascii_lowercase();
        let reserved = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
            || matches!(
                stem.as_bytes(),
                [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
            );
        if segment.ends_with(['.', ' '])
            || reserved
            || segment.bytes().any(|c| c <= 31 || b"<>:\"|?*".contains(&c))
        {
            return Err(format!(
                "Package path is not portable across supported platforms: {original}"
            ));
        }
    }
    Ok(segments.len())
}

#[derive(Default)]
pub(super) struct PathRegistry {
    files: HashSet<String>,
    directories: HashSet<String>,
}

impl PathRegistry {
    pub(super) fn add(&mut self, path: &str) -> Result<(), String> {
        safe_path(path)?;
        let normalizer = ComposingNormalizer::new_nfkc();
        let folded = normalizer.normalize(path).to_uppercase().to_lowercase();
        let portable = normalizer.normalize(&folded).into_owned();
        if self.files.contains(&portable) {
            return Err(format!("Duplicate or case-colliding package path: {path}"));
        }
        if self.directories.contains(&portable)
            || portable
                .match_indices('/')
                .any(|(end, _)| self.files.contains(&portable[..end]))
        {
            return Err(format!("File/directory package path collision: {path}"));
        }
        for (end, _) in portable.match_indices('/') {
            self.directories.insert(portable[..end].to_owned());
        }
        self.files.insert(portable);
        Ok(())
    }
}
