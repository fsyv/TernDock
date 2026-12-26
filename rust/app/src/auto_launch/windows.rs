use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;

use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

pub struct LoginItem<'a> {
    root: RegKey,
    run: &'a str,
    approved: &'a str,
    name: &'a str,
    command: OsString,
}

impl<'a> LoginItem<'a> {
    pub fn for_app(name: &'a str) -> io::Result<Self> {
        Ok(Self {
            root: RegKey::predef(HKEY_CURRENT_USER),
            run: RUN,
            approved: APPROVED,
            name,
            command: hidden_command(&std::env::current_exe()?),
        })
    }

    pub fn for_host(name: &'a str) -> io::Result<Self> {
        Ok(Self {
            command: launch_command(&std::env::current_exe()?, super::HOST_ARG),
            ..Self::for_app(name)?
        })
    }

    // A Host preference must never override a disabled Windows startup entry.
    pub fn set_host_enabled(&self, enabled: bool) -> io::Result<()> {
        if enabled {
            let (run, _) = self.root.create_subkey_with_flags(self.run, KEY_SET_VALUE)?;
            run.set_value(self.name, &self.command)?;
            if !self.enabled()? {
                return Err(io::Error::other("请在 Windows「启动应用」中允许 TD Host 启动。"));
            }
        } else if self.is_registered()? {
            self.delete_value(self.run)?;
        }
        Ok(())
    }

    pub fn enabled(&self) -> io::Result<bool> {
        if !self.is_registered()? {
            return Ok(false);
        }
        let approval = allow_missing(
            self.root
                .open_subkey_with_flags(self.approved, KEY_QUERY_VALUE)
                .and_then(|key| key.get_raw_value(self.name)),
        )?;
        let Some(approval) = approval else {
            return Ok(true);
        };
        if approval.vtype != REG_BINARY {
            return Ok(true);
        }
        Ok(matches!(approval.bytes.first(), Some(0 | 2)))
    }

    pub fn set_enabled(&self, enabled: bool) -> io::Result<()> {
        if enabled {
            let (run, _) = self
                .root
                .create_subkey_with_flags(self.run, KEY_SET_VALUE)?;
            run.set_value(self.name, &self.command)?;
            return self.delete_value(self.approved);
        }
        if self.is_registered()? {
            self.delete_value(self.run)?;
            self.delete_value(self.approved)?;
        }
        Ok(())
    }

    fn is_registered(&self) -> io::Result<bool> {
        let command = allow_missing(
            self.root
                .open_subkey_with_flags(self.run, KEY_QUERY_VALUE)
                .and_then(|key| key.get_value::<OsString, _>(self.name)),
        )?;
        Ok(command.is_some_and(|text| text.eq_ignore_ascii_case(&self.command)))
    }

    fn delete_value(&self, path: &str) -> io::Result<()> {
        allow_missing(
            self.root
                .open_subkey_with_flags(path, KEY_SET_VALUE)
                .and_then(|key| key.delete_value(self.name)),
        )?;
        Ok(())
    }
}

fn hidden_command(executable: &Path) -> OsString {
    launch_command(executable, super::HIDDEN_ARG)
}

fn launch_command(executable: &Path, arg: &str) -> OsString {
    let mut command = OsString::from("\"");
    command.push(executable);
    command.push("\" ");
    command.push(OsStr::new(arg));
    command
}

fn allow_missing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winreg::RegValue;

    struct TestKey(String);

    impl Drop for TestKey {
        fn drop(&mut self) {
            let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
        }
    }

    #[test]
    fn host_login_keeps_the_desktop_and_windows_choice() -> io::Result<()> {
        let fixture = TestKey(format!("Software\\TernDockTest-{}", uuid::Uuid::new_v4()));
        let (root, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(&fixture.0)?;
        let host = LoginItem {
            root, run: "Run", approved: "Approved", name: "TD Host",
            command: launch_command(Path::new(r"C:\应用目录\TernDock.exe"), super::super::HOST_ARG),
        };
        assert_eq!(host.command, r#""C:\应用目录\TernDock.exe" --td-host"#);
        let (run, _) = host.root.create_subkey(host.run)?;
        run.set_value("TernDock", &"unchanged")?;
        host.set_host_enabled(true)?;
        assert!(host.enabled()?);
        let (approval, _) = host.root.create_subkey(host.approved)?;
        approval.set_raw_value(host.name, &RegValue { bytes: vec![3,0,0,0].into(), vtype: REG_BINARY })?;
        assert!(host.set_host_enabled(true).is_err());
        assert!(!host.enabled()?);
        host.set_host_enabled(false)?;
        assert!(!host.is_registered()?);
        assert_eq!(approval.get_raw_value(host.name)?.bytes[0], 3);
        assert_eq!(run.get_value::<String,_>("TernDock")?, "unchanged");
        Ok(())
    }

    #[test]
    fn login_item_tracks_its_scoped_run_entry_and_startup_approval() -> io::Result<()> {
        let fixture = TestKey(format!(
            "Software\\NetcattyRustTest-{}",
            uuid::Uuid::new_v4()
        ));
        let (root, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(&fixture.0)?;
        let login = LoginItem {
            root,
            run: "Run",
            approved: "StartupApproved",
            name: "Netcatty",
            command: hidden_command(Path::new(r"C:\应用目录\Netcatty App\netcatty-desktop.exe")),
        };
        assert_eq!(
            login.command,
            r#""C:\应用目录\Netcatty App\netcatty-desktop.exe" --hidden"#
        );
        assert!(!login.enabled()?);
        login.set_enabled(true)?;
        let run = login
            .root
            .open_subkey_with_flags(login.run, KEY_QUERY_VALUE | KEY_SET_VALUE)?;
        assert_eq!(run.get_value::<OsString, _>(login.name)?, login.command);
        assert!(login.enabled()?);

        let (approved, _) = login.root.create_subkey(login.approved)?;
        approved.set_raw_value(
            login.name,
            &RegValue {
                bytes: (&[3, 0, 0, 0, 8, 7, 6, 5, 4, 3, 2, 1][..]).into(),
                vtype: REG_BINARY,
            },
        )?;
        assert!(!login.enabled()?);
        login.set_enabled(true)?;
        assert!(login.enabled()?);
        assert!(allow_missing(approved.get_raw_value(login.name))?.is_none());

        run.set_value("Unrelated", &login.command)?;
        let different = OsString::from(r#""C:\Other\netcatty-desktop.exe" --hidden"#);
        run.set_value(login.name, &different)?;
        assert!(!login.enabled()?);
        login.set_enabled(false)?;
        assert_eq!(run.get_value::<OsString, _>(login.name)?, different);
        login.set_enabled(true)?;
        login.set_enabled(false)?;
        assert!(!login.enabled()?);
        assert_eq!(run.get_value::<OsString, _>("Unrelated")?, login.command);
        Ok(())
    }
}
