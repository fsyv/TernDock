use super::super::staging::hex_digest;
use crate::ssh::exec::{quote_path, validate_path};

pub(super) fn join(parent: &str, name: &str) -> String {
    format!("{}/{name}", parent.trim_end_matches('/'))
}

pub(super) fn validate(parent: &str, name: &str) -> Result<(), String> {
    validate_path(parent)?;
    validate_path(name)?;
    if !parent.starts_with('/') || matches!(name, "." | "..") || name.contains(['/', '\\']) {
        return Err("Invalid compressed upload destination".into());
    }
    Ok(())
}

pub(super) fn archive_path(parent: &str, name: &str, id: &str) -> String {
    let base: String = name
        .chars()
        .take(140)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    join(
        parent,
        &format!(".{base}.netcatty-{}.tar.gz", suffix(id.as_bytes())),
    )
}

fn suffix(bytes: &[u8]) -> String {
    hex_digest(&digest(&SHA256, bytes).as_ref()[..8])
}

pub(super) fn extract_command(parent: &str, name: &str, archive: &str) -> String {
    let suffix = suffix(format!("{parent}\0{name}").as_bytes());
    let prefix = format!(".netcatty-compress-{suffix}");
    let stage = join(parent, &format!("{prefix}.stage"));
    let backup = join(parent, &format!("{prefix}.backup"));
    let staged_final = join(&stage, name);
    let final_path = join(parent, name);
    // Keep the original stage and backup names so interruptions can be
    // recovered by either desktop implementation.
    format!(
        r#"set -e
archive={}
stage={}
backup={}
final={}
staged_final={}
rollback_compressed_upload() {{
  status=$1
  trap - EXIT
  trap '' HUP INT TERM
  rm -f -- "$archive" || true
  if [ ! -e "$final" ] && [ ! -L "$final" ] && {{ [ -e "$backup" ] || [ -L "$backup" ]; }}; then
    mv -- "$backup" "$final" 2>/dev/null || true
  fi
  make_tree_writable "$stage" || true
  rm -rf -- "$stage" || true
  exit "$status"
}}
make_tree_writable() {{
  candidate=$1
  if [ -d "$candidate" ] && [ ! -L "$candidate" ]; then chmod -R u+w -- "$candidate" 2>/dev/null || true; fi
}}
trap 'rollback_compressed_upload $?' EXIT
trap 'rollback_compressed_upload 129' HUP
trap 'rollback_compressed_upload 130' INT
trap 'rollback_compressed_upload 143' TERM
if [ ! -e "$final" ] && [ ! -L "$final" ] && {{ [ -e "$backup" ] || [ -L "$backup" ]; }}; then mv -- "$backup" "$final"; fi
if [ -L "$final" ]; then echo 'Refusing to replace a symlink target' >&2; exit 1; fi
if [ -e "$backup" ] || [ -L "$backup" ]; then make_tree_writable "$backup"; rm -rf -- "$backup"; fi
make_tree_writable "$stage"
rm -rf -- "$stage"
mkdir -p -- "$stage"
if [ -e "$final" ]; then
  if ! cp -a -- "$final" "$staged_final" 2>/dev/null; then
    rm -rf -- "$staged_final"
    cp -Rp -- "$final" "$staged_final"
  fi
fi
tar -xzf "$archive" -C "$stage" --exclude='._*' --exclude='.DS_Store'
if [ ! -d "$staged_final" ]; then echo 'Compressed archive did not contain the expected folder' >&2; exit 1; fi
if [ -e "$final" ]; then mv -- "$final" "$backup"; fi
mv -- "$staged_final" "$final"
make_tree_writable "$backup"
make_tree_writable "$stage"
rm -rf -- "$backup" "$stage"
rm -f -- "$archive"
trap - EXIT HUP INT TERM"#,
        quote_path(archive, false),
        quote_path(&stage, false),
        quote_path(&backup, false),
        quote_path(&final_path, false),
        quote_path(&staged_final, false),
    )
}
use ring::digest::{SHA256, digest};
