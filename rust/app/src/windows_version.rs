// Tauri passes SemVer to its signature verifier. Only convert the numeric
// build component at the display boundary. Legacy versions have revision 0.
fn parts(version: &str) -> Option<[u16; 4]> {
    let (base, revision) = match version.split_once('+') {
        Some((_, "0")) => return None,
        Some(parts) => parts,
        None => (version, "0"),
    };
    let mut numbers = base.split('.');
    let component = |value: &str| {
        let number = value.parse::<u16>().ok()?;
        (value == number.to_string()).then_some(number)
    };
    let result = [
        component(numbers.next()?)?,
        component(numbers.next()?)?,
        component(numbers.next()?)?,
        component(revision)?,
    ];
    numbers.next().is_none().then_some(result)
}

#[cfg(any(windows, test))]
pub(crate) fn newer(installed: &str, candidate: &str) -> bool {
    matches!((parts(installed), parts(candidate)), (Some(from), Some(to)) if to > from)
}

pub(crate) fn display(version: &str) -> String {
    if parts(version).is_some() {
        version.replace('+', ".")
    } else {
        version.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_version_displays_the_local_revision() {
        assert_eq!(display("1.2.3+11"), "1.2.3.11");
        assert_eq!(display("1.2.3"), "1.2.3");
        assert_eq!(display("1.2.3+debug"), "1.2.3+debug");
    }

    #[test]
    fn windows_version_orders_revisions_numerically_and_resets_on_upstream_releases() {
        assert!(newer("1.2.3", "1.2.3+1"));
        assert!(newer("1.2.3+9", "1.2.3+10"));
        assert!(newer("1.2.3+65535", "1.2.4+1"));
        assert!(newer("1.2.3+1", "1.3.0"));
        assert!(!newer("1.2.3+1", "1.2.3"));
        assert!(!newer("1.2.4+1", "1.2.3+65535"));
        assert!(!newer("1.2.3+10", "1.2.3+10"));
        assert!(!newer("1.2.3+10", "1.2.3+9"));
    }

    #[test]
    fn windows_version_rejects_non_release_manifests() {
        for version in [
            "1.2.4-alpha",
            "1.2.4+abc",
            "1.2.4+0",
            "1.2.4+01",
            "1.2.4+65536",
            "65536.1.1",
            "1.2.4+1.2",
            "1.2.4.1",
        ] {
            assert!(!newer("1.2.3+1", version));
        }
    }
}
