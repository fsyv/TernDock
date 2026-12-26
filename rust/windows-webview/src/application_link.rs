//! A desktop shortcut only contains the current executable and an opaque key.
//! Never resolve or launch a link while checking for an existing binding.
use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
    sync::Mutex,
};
use windows::{
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            DELETE, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE, FileDispositionInfo,
            SetFileInformationByHandle,
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize, IPersistStream, STREAM_SEEK_END, STREAM_SEEK_SET,
        },
        UI::Shell::{IShellLinkW, SHCreateMemStream, SLGP_RAWPATH, ShellLink},
    },
    core::{HSTRING, Interface},
};

const MAX_LINK_BYTES: u64 = 1024 * 1024;
static CREATE: Mutex<()> = Mutex::new(());

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: created only after successful initialization on this worker.
        unsafe { CoUninitialize() };
    }
}

fn link_matches(data: &[u8], exe: &Path, arguments: &str) -> windows::core::Result<bool> {
    // SAFETY: the buffers outlive the calls and the stream copies the input.
    // Reading the raw path avoids shell target resolution and shortcut repair.
    unsafe {
        let Some(stream) = SHCreateMemStream(Some(data)) else { return Ok(false) };
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let persist: IPersistStream = link.cast()?;
        persist.Load(&stream)?;
        // Allow one extra character so a longer argument cannot match by truncation.
        let mut args = vec![0u16; arguments.len() + 2];
        link.GetArguments(&mut args)?;
        if !args.iter().copied().take_while(|&c| c != 0).eq(arguments.encode_utf16()) {
            return Ok(false);
        }
        let mut target = vec![0u16; 32768];
        link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
        let len = target.iter().position(|&c| c == 0).unwrap_or(target.len());
        let path = OsString::from_wide(&target[..len]);
        Ok(path.as_os_str().eq_ignore_ascii_case(exe.as_os_str()))
    }
}

fn existing_link(desktop: &Path, exe: &Path, arguments: &str) -> io::Result<bool> {
    let utf16: Vec<u8> = arguments.encode_utf16().flat_map(u16::to_le_bytes).collect();
    for entry in fs::read_dir(desktop)? {
        let entry = entry?;
        let path = entry.path();
        if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")) {
            continue;
        }
        // Never download a cloud placeholder or follow a filesystem link.
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.len() > MAX_LINK_BYTES
            || meta.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_OFFLINE.0) != 0
        {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&path) else { continue };
        let mut bytes = Vec::new();
        if file.take(MAX_LINK_BYTES + 1).read_to_end(&mut bytes).is_err()
            || bytes.len() as u64 > MAX_LINK_BYTES
        {
            continue;
        }
        // Only hand matching candidates to COM. A user can rename a shortcut
        // or change the host label without breaking duplicate detection.
        if (bytes.windows(utf16.len()).any(|part| part == utf16.as_slice())
            || bytes.windows(arguments.len()).any(|part| part == arguments.as_bytes()))
            && link_matches(&bytes, exe, arguments).unwrap_or(false)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn link_bytes(exe: &Path, arguments: &str) -> io::Result<Vec<u8>> {
    // SAFETY: all COM objects are confined to this initialized worker. The
    // output buffer is sized from the stream and bounded before reading.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe.as_os_str()))?;
        link.SetArguments(&HSTRING::from(arguments))?;
        let persist: IPersistStream = link.cast()?;
        let stream = SHCreateMemStream(None).ok_or(io::ErrorKind::OutOfMemory)?;
        persist.Save(&stream, true)?;
        let mut size = 0;
        stream.Seek(0, STREAM_SEEK_END, Some(&mut size))?;
        if size == 0 || size > MAX_LINK_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut data = vec![0u8; size as usize];
        let mut read = 0;
        stream.Read(data.as_mut_ptr().cast(), size as u32, Some(&mut read)).ok()?;
        if u64::from(read) != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(data)
    }
}

/// Returns true for a new link, false when an existing desktop link matches.
pub fn ensure(desktop: &Path, name: &str, key: &str) -> io::Result<bool> {
    if key.len() != 32 || !key.bytes().all(|b| b.is_ascii_hexdigit())
        || Path::new(name).file_name() != Some(OsStr::new(name)) || name.contains(':')
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let exe = std::env::current_exe()?;
    let arguments = format!("--td-application={key}");
    // Serialize simultaneous requests from the main and detached windows.
    let _guard = CREATE.lock().map_err(|_| io::Error::other("Shortcut creation unavailable"))?;
    // SAFETY: balance both S_OK and S_FALSE. A failed initialization exits here.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let _apartment = Apartment;
    if existing_link(desktop, &exe, &arguments)? {
        return Ok(false);
    }
    let bytes = link_bytes(&exe, &arguments)?;
    for copy in 1..=99 {
        let suffix = if copy == 1 { String::new() } else { format!(" ({copy})") };
        let path = desktop.join(format!("{name}{suffix}.lnk"));
        // Save through a single exclusive handle. IPersistFile::Save by path
        // could replace another file after a separate name reservation.
        let mut file = match OpenOptions::new().create_new(true).write(true)
            .access_mode(FILE_GENERIC_WRITE.0 | DELETE.0).share_mode(0).open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if let Err(error) = file.write_all(&bytes) {
            let info = FILE_DISPOSITION_INFO { DeleteFile: true };
            // SAFETY: only mark our own still-open handle for cleanup.
            unsafe {
                let _ = SetFileInformationByHandle(
                    HANDLE(file.as_raw_handle()), FileDispositionInfo,
                    std::ptr::from_ref(&info).cast(), std::mem::size_of_val(&info) as u32,
                );
            }
            return Err(error);
        }
        return Ok(true);
    }
    Err(io::ErrorKind::AlreadyExists.into())
}
