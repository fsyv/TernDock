use std::io;
use std::path::PathBuf;

use winreg::RegKey;
use winreg::enums::{
    HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_CREATED_NEW_KEY,
};

use super::{Preference, arguments::SHELL_URL_ARG};

const OWNER: &str = "NetcattyRustOwner";

const ENTRIES: &[Entry] = &[
    Entry::Protocol {
        scheme: "ssh",
        description: "URL:SSH Protocol",
    },
    Entry::Protocol {
        scheme: "telnet",
        description: "URL:Telnet Protocol",
    },
    Entry::Protocol {
        scheme: "jms",
        description: "URL:JumpServer Protocol",
    },
    Entry::Directory {
        path: r"Directory\shell\NetcattyRust",
        placeholder: "%1",
    },
    Entry::Directory {
        path: r"Directory\Background\shell\NetcattyRust",
        placeholder: "%V",
    },
];

#[derive(Clone, Copy)]
enum Entry {
    Protocol {
        scheme: &'static str,
        description: &'static str,
    },
    Directory {
        path: &'static str,
        placeholder: &'static str,
    },
}

impl Entry {
    fn path(self) -> &'static str {
        match self {
            Self::Protocol { scheme, .. } => scheme,
            Self::Directory { path, .. } => path,
        }
    }

    fn command_path(self) -> &'static str {
        match self {
            Self::Protocol { .. } => r"shell\open\command",
            Self::Directory { .. } => "command",
        }
    }
}

pub(super) struct Registration {
    identifier: String,
    classes: String,
    executable: PathBuf,
}

impl Registration {
    pub(super) fn new(identifier: String, executable: PathBuf) -> Self {
        let classes = if cfg!(any(test, debug_assertions))
            || identifier.starts_with("app.netcatty.rust.acceptance.")
        {
            format!(r"Software\{identifier}\ShellClasses")
        } else {
            String::from(r"Software\Classes")
        };
        Self {
            identifier,
            classes,
            executable,
        }
    }

    fn command(&self, entry: Entry) -> String {
        let executable = self.executable.display();
        match entry {
            Entry::Protocol { scheme, .. } => {
                format!(r#""{executable}" {SHELL_URL_ARG}{scheme} "%1""#)
            }
            Entry::Directory { placeholder, .. } => {
                format!(r#""{executable}" -- --open-terminal-path="{placeholder}.""#)
            }
        }
    }

    fn read(&self, entry: Entry) -> io::Result<Option<RegKey>> {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        match user.open_subkey_with_flags(
            format!(r"{}\{}", self.classes, entry.path()),
            KEY_READ | KEY_WRITE,
        ) {
            Ok(key) => Ok(Some(key)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn owned(&self, key: &RegKey) -> bool {
        key.get_value::<String, _>(OWNER)
            .is_ok_and(|owner| owner == self.identifier)
    }

    fn current(&self, key: &RegKey, entry: Entry) -> bool {
        key.open_subkey(entry.command_path())
            .and_then(|command| command.get_value::<String, _>(""))
            .is_ok_and(|command| command.eq_ignore_ascii_case(&self.command(entry)))
    }

    fn already_registered(&self, entry: Entry) -> io::Result<bool> {
        if let Some(key) = self.read(entry)? {
            return Ok(!self.owned(&key));
        }
        if self.classes != r"Software\Classes" {
            return Ok(false);
        }
        if let Entry::Protocol { scheme, .. } = entry
            && RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(format!(
                    r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\{scheme}\UserChoice"
                ))
                .and_then(|key| key.get_value::<String, _>("ProgId"))
                .is_ok_and(|choice| !choice.is_empty())
        {
            return Ok(true);
        }
        let classes = RegKey::predef(HKEY_CLASSES_ROOT);
        match classes.open_subkey(format!(r"{}\{}", entry.path(), entry.command_path())) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn entries(preference: Preference) -> &'static [Entry] {
        match preference {
            Preference::Ssh => &ENTRIES[..2],
            Preference::Jms => &ENTRIES[2..3],
            Preference::Explorer => &ENTRIES[3..],
        }
    }

    pub(super) fn enabled(&self, preference: Preference) -> bool {
        Self::entries(preference).iter().copied().all(|entry| {
            self.read(entry)
                .ok()
                .flatten()
                .is_some_and(|key| self.owned(&key) && self.current(&key, entry))
        })
    }

    pub(super) fn apply(&self, preference: Preference, enabled: bool) -> io::Result<()> {
        let entries = Self::entries(preference);
        // Check the whole group before editing either the SSH/Telnet pair or
        // the two Explorer verbs. Another app's registration is left intact.
        if enabled {
            for entry in entries.iter().copied() {
                if self.already_registered(entry)? {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "Association is owned by another application",
                    ));
                }
            }
        }
        let mut changed = Vec::new();
        for entry in entries.iter().copied() {
            let current = self.read(entry)?.is_some_and(|key| self.owned(&key));
            if let Err(error) = self.apply_entry(entry, enabled) {
                for (entry, was_enabled) in changed.into_iter().rev() {
                    let _ = self.apply_entry(entry, was_enabled);
                }
                return Err(error);
            }
            if current != enabled {
                changed.push((entry, current));
            }
        }
        Ok(())
    }

    fn apply_entry(&self, entry: Entry, enabled: bool) -> io::Result<()> {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let path = format!(r"{}\{}", self.classes, entry.path());
        if !enabled {
            if self
                .read(entry)?
                .is_some_and(|key| self.owned(&key) && self.current(&key, entry))
            {
                user.delete_subkey_all(path)?;
            }
            return Ok(());
        }
        if self.already_registered(entry)? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Association is owned by another application",
            ));
        }
        let (key, disposition) = user.create_subkey(&path)?;
        if disposition != REG_CREATED_NEW_KEY && !self.owned(&key) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Association is owned by another application",
            ));
        }
        let result = (|| {
            key.set_value(OWNER, &self.identifier)?;
            match entry {
                Entry::Protocol { description, .. } => {
                    key.set_value("", &description)?;
                    key.set_value("URL Protocol", &"")?;
                }
                Entry::Directory { .. } => {
                    let original_installed = RegKey::predef(HKEY_CLASSES_ROOT)
                        .open_subkey(r"Directory\shell\Netcatty\command")
                        .is_ok();
                    let label = if original_installed {
                        "Open in Netcatty Rust"
                    } else {
                        "Open in Netcatty"
                    };
                    key.set_value("MUIVerb", &label)?;
                    key.set_value("Icon", &format!("{},0", self.executable.display()))?;
                }
            }
            let (command, _) = key.create_subkey(entry.command_path())?;
            command.set_value("", &self.command(entry))
        })();
        if result.is_err() && disposition == REG_CREATED_NEW_KEY {
            drop(key);
            let _ = user.delete_subkey_all(&path);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_registry_preserves_other_handlers_and_only_removes_owned_commands() {
        let identifier = format!("app.netcatty.rust.acceptance.{}", uuid::Uuid::new_v4());
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let key = format!(r"Software\{identifier}");
        let registration =
            Registration::new(identifier, PathBuf::from(r"C:\目录 test\Netcatty.exe"));
        let scoped = format!("{}\\ssh", registration.classes);
        let (other, _) = user.create_subkey(&scoped).unwrap();
        other.set_value("", &"other handler").unwrap();
        assert_eq!(
            registration
                .apply(Preference::Ssh, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(other.get_value::<String, _>("").unwrap(), "other handler");
        assert!(registration.read(ENTRIES[1]).unwrap().is_none());
        registration.apply(Preference::Ssh, false).unwrap();
        drop(other);
        user.delete_subkey_all(scoped).unwrap();
        registration.apply(Preference::Ssh, true).unwrap();
        registration.apply(Preference::Jms, true).unwrap();
        let legacy = format!(r"{}\Directory\shell\Netcatty\command", registration.classes);
        let (original, _) = user.create_subkey(legacy).unwrap();
        original.set_value("", &"original terminal").unwrap();
        registration.apply(Preference::Explorer, true).unwrap();
        assert_eq!(
            original.get_value::<String, _>("").unwrap(),
            "original terminal"
        );
        assert!(registration.enabled(Preference::Ssh));
        assert!(registration.enabled(Preference::Jms));
        assert!(registration.enabled(Preference::Explorer));
        registration.apply(Preference::Ssh, false).unwrap();
        assert!(!registration.enabled(Preference::Ssh));
        assert!(registration.enabled(Preference::Jms));
        assert!(registration.enabled(Preference::Explorer));
        drop(original);
        user.delete_subkey_all(key).unwrap();
    }
}
