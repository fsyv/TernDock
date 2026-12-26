//! Windows-only path for explicitly staging a compatible display driver.
//! The caller picks an INF locally. Never run a package DLL, co-installer,
//! script or bundled EXE. Windows rechecks the package on driver store import.
use std::{
    fs::{File, OpenOptions},
    mem::size_of_val,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf, Prefix},
};
use windows::Win32::{
    Devices::DeviceAndDriverInstallation::*,
    Foundation::{CloseHandle, ERROR_CANCELLED, ERROR_NO_MORE_ITEMS, GENERIC_READ, WAIT_OBJECT_0},
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetDriveTypeW},
    System::{
        SystemInformation::GetSystemDirectoryW, Threading::{GetExitCodeProcess, WaitForSingleObject},
        WindowsProgramming::DRIVE_FIXED,
    },
    UI::{Shell::{SEE_MASK_NOCLOSEPROCESS, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_SHOWNORMAL},
};
use windows_core::{GUID, HRESULT, HSTRING, PCWSTR, w};

pub const SIGNER: &str = "Microsoft Windows Hardware Compatibility Publisher";
const ID: &str = "RustDeskIddDriver";
type Result<T> = std::result::Result<T, &'static str>;

pub struct DisplayPackage {
    path: String,
    _files: Vec<File>,
}

fn path_text(path: &Path) -> Result<&str> {
    let path_text = path.to_str().ok_or("path")?;
    if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        || !path.is_absolute() || !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("inf"))
        || path_text.encode_utf16().count() >= 260
        || path_text[2..].contains([':', '"', '*', '?', '%', '/'])
        || path_text[3..].split('\\').any(|s| s.is_empty() || s.ends_with([' ', '.']))
        || path_text.chars().any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
    {
        return Err("path");
    }
    Ok(path_text)
}

fn pin(path: &Path) -> Result<Vec<File>> {
    let mut files = Vec::new();
    for item in path.ancestors().collect::<Vec<_>>().into_iter().rev().skip(1) {
        let directory = item != path;
        let share = if directory { FILE_SHARE_READ | FILE_SHARE_WRITE } else { FILE_SHARE_READ };
        let file = OpenOptions::new().access_mode(if directory { FILE_READ_ATTRIBUTES.0 } else { GENERIC_READ.0 })
            .share_mode(share.0)
            .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
            .open(item).map_err(|_| "path")?;
        let meta = file.metadata().map_err(|_| "path")?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            || meta.is_dir() != directory || (!directory && !meta.is_file()) {
            return Err("path");
        }
        files.push(file);
    }
    Ok(files)
}

struct DeviceList(HDEVINFO);
impl Drop for DeviceList {
    fn drop(&mut self) {
        // SAFETY: The list is exclusively owned by this guard.
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn name(text: &[u16]) -> String {
    String::from_utf16_lossy(&text[..text.iter().position(|c| *c == 0).unwrap_or(text.len())])
}

// Resolve the actual model for this Windows architecture. Matching a string
// in raw INF text could accept a comment, unrelated model or foreign platform.
fn model(path: &str) -> windows_core::Result<bool> {
    let mut class = GUID::default();
    // SAFETY: All SetupAPI buffers are local, zero-filled, and sized by their
    // actual declarations. DI_ENUMSINGLEINF limits the search to the pinned INF.
    unsafe {
        SetupDiGetINFClassW(&HSTRING::from(path), &mut class, &mut [0; 256], None)?;
        if class != GUID_DEVCLASS_DISPLAY { return Ok(false); }
        let list = DeviceList(SetupDiCreateDeviceInfoList(Some(&class), None)?);
        let mut params = SP_DEVINSTALL_PARAMS_W {
            cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32, ..Default::default()
        };
        SetupDiGetDeviceInstallParamsW(list.0, None, &mut params)?;
        // SetupAPI uses packed fields on x86. Avoid taking an unaligned
        // reference via BitOrAssign, including in Windows helper builds.
        let flags = params.Flags;
        params.Flags = flags | DI_ENUMSINGLEINF | DI_QUIETINSTALL;
        let mut file = [0; 260];
        for (to, from) in file.iter_mut().zip(path.encode_utf16()) { *to = from; }
        params.DriverPath = file;
        SetupDiSetDeviceInstallParamsW(list.0, None, &params)?;
        SetupDiBuildDriverInfoList(list.0, None, SPDIT_CLASSDRIVER)?;
        let mut driver = SP_DRVINFO_DATA_V2_W {
            cbSize: size_of::<SP_DRVINFO_DATA_V2_W>() as u32, ..Default::default()
        };
        SetupDiEnumDriverInfoW(list.0, None, SPDIT_CLASSDRIVER, 0, &mut driver)?;
        // The variable-length HardwareID field begins within this aligned buffer.
        let mut buffer = [0u64; 1024];
        let bytes = size_of_val(&buffer);
        let detail = buffer.as_mut_ptr().cast::<SP_DRVINFO_DETAIL_DATA_W>();
        (*detail).cbSize = size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32;
        SetupDiGetDriverInfoDetailW(list.0, None, &driver, Some(detail), bytes as u32, None)?;
        let start = std::mem::offset_of!(SP_DRVINFO_DETAIL_DATA_W, HardwareID);
        let hardware = std::slice::from_raw_parts(
            buffer.as_ptr().cast::<u8>().add(start).cast::<u16>(), (bytes - start) / 2);
        // SetupAPI reports an offset > 1 even for a lone hardware ID.
        // Length counts only the following compatible IDs, if any. Do not
        // accept a package that names our device merely as a compatible ID.
        if (*detail).CompatIDsOffset <= 1 || !name(hardware).eq_ignore_ascii_case(ID)
            || (*detail).CompatIDsLength != 0 {
            return Ok(false);
        }
        Ok(SetupDiEnumDriverInfoW(list.0, None, SPDIT_CLASSDRIVER, 1, &mut driver)
            .is_err_and(|e| e.code() == HRESULT::from_win32(ERROR_NO_MORE_ITEMS.0)))
    }
}

fn verify(path: &str) -> Result<()> {
    let mut info = SP_INF_SIGNER_INFO_V2_W {
        cbSize: size_of::<SP_INF_SIGNER_INFO_V2_W>() as u32, ..Default::default()
    };
    // SAFETY: Windows checks INF membership in the signed catalog. Reject
    // generic Authenticode, test signatures and unknown signer scores.
    let verified = unsafe { SetupVerifyInfFileW(&HSTRING::from(path), None, &mut info) };
    // As above, borrow aligned local copies rather than packed members.
    let catalog = info.CatalogFile;
    let signer = info.DigitalSigner;
    if !verified.as_bool() || info.SignerScore != SIGNERSCORE_WHQL
        || catalog[0] == 0 || name(&signer) != SIGNER {
        return Err("signature");
    }
    if !model(path).unwrap_or(false) { return Err("model"); }
    Ok(())
}

impl DisplayPackage {
    pub fn inspect(path: &Path) -> Result<Self> {
        let text = path_text(path)?;
        // SAFETY: path_text guarantees a drive letter and rooted path.
        if unsafe { GetDriveTypeW(&HSTRING::from(&text[..3])) } != DRIVE_FIXED { return Err("path"); }
        let files = pin(path)?;
        // Reject aliases (notably SUBST drives) that could have a different
        // meaning after UAC. Keep parent directories pinned against rename.
        let real = path.canonicalize().map_err(|_| "path")?;
        if !real.to_str().and_then(|s| s.strip_prefix(r"\\?\")).is_some_and(|s| s.eq_ignore_ascii_case(text)) {
            return Err("path");
        }
        verify(text)?;
        Ok(Self { path: text.to_owned(), _files: files })
    }

    /// Only stage. Do not force an update, activate a monitor or reboot.
    /// Keep handles until PnPUtil exits. Only Windows decides whether to
    /// accept the package and its catalogued companion files.
    pub fn stage(self) -> Result<&'static str> {
        let mut system = [0u16; 260];
        // SAFETY: GetSystemDirectoryW supplies an absolute system path.
        let length = unsafe { GetSystemDirectoryW(Some(&mut system)) } as usize;
        if length == 0 || length >= system.len() { return Err("system"); }
        let directory = HSTRING::from_wide(&system[..length]);
        let exe = PathBuf::from(name(&system)).join("pnputil.exe");
        let exe = HSTRING::from(exe.to_str().ok_or("system")?);
        let parameters = HSTRING::from(format!("/add-driver \"{}\"", self.path));
        let mut request = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpDirectory: PCWSTR(directory.as_ptr()),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(parameters.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        verify(&self.path)?;
        // SAFETY: Neither process nor arguments come from the renderer. All
        // string buffers outlive this synchronous operation. No shell script.
        unsafe {
            if let Err(error) = ShellExecuteExW(&mut request) {
                return if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                    Ok("cancelled")
                } else { Err("system") };
            }
            let process = request.hProcess;
            if process.is_invalid() { return Err("system"); }
            let mut code = 1;
            let exited = WaitForSingleObject(process, u32::MAX) == WAIT_OBJECT_0
                && GetExitCodeProcess(process, &mut code).is_ok();
            let _ = CloseHandle(process);
            match (exited, code) {
                (true, 0) => Ok("staged"),
                (true, 3010) => Ok("restart"),
                _ => Err("system"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_network_devices_patterns_misleading_names_and_switches() {
        for file in [r"\\server\share\driver.inf", r"\\?\C:\driver.inf", r"driver.inf",
            r"C:\*.inf", r"C:\x\..\driver.inf", r"C:\x.exe:driver.inf", "C:\\a\" /install x.inf",
            r"C:\%TEMP%\test.inf", r"C:\device.exe", "C:\\\u{202e}setup.inf"] {
            assert!(path_text(Path::new(file)).is_err(), "{file}");
        }
        let file = r"C:\My drivers\测试\driver.inf";
        assert_eq!(path_text(Path::new(file)), Ok(file));
    }
}
