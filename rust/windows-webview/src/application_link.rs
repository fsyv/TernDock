//! The only launch argument is an opaque lookup key. The executable
//! always comes from this process, never from the renderer or remote host.
use std::{io, path::Path};
use windows::{core::{HSTRING, Interface}, Win32::{
    System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, CoCreateInstance,
        CLSCTX_INPROC_SERVER, IPersistFile},
    UI::Shell::{IShellLinkW, ShellLink}
}};

pub fn save(path: &Path, key: &str) -> io::Result<()> {
    if key.len()!=32 || !key.bytes().all(|b|b.is_ascii_hexdigit()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let exe = std::env::current_exe()?;
    let file = std::fs::OpenOptions::new().create_new(true).write(true).open(path)?;
    drop(file);
    let result = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().map_err(io::Error::other).and_then(|_| {
            let saved = (|| -> windows::core::Result<()> {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                link.SetPath(&HSTRING::from(exe.as_os_str()))?;
                link.SetArguments(&HSTRING::from(format!("--td-application={key}")))?;
                let persist: IPersistFile = link.cast()?;
                persist.Save(&HSTRING::from(path.as_os_str()), true)
            })();
            CoUninitialize();
            saved.map_err(io::Error::other)
        })
    };
    if result.is_err() { let _=std::fs::remove_file(path); }
    result
}
