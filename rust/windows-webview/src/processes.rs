use windows::Win32::{
    Foundation::{CloseHandle, ERROR_NO_MORE_FILES, FILETIME, HANDLE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

pub struct ProcessJob(isize);

/// Restore just the visible top-level window of an existing child process.
/// No title matching (remote addresses and titles need not be unique).
pub fn focus_child_window(pid: u32) {
    use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
    unsafe extern "system" fn visit(window: HWND, pid: isize) -> i32 {
        unsafe {
            let mut owner = 0;
            GetWindowThreadProcessId(window, &mut owner);
            if owner != pid as u32 || IsWindowVisible(window) == 0 {
                return 1;
            }
            if IsIconic(window) != 0 {
                ShowWindowAsync(window, SW_RESTORE);
            }
            SetForegroundWindow(window);
            0
        }
    }
    unsafe { EnumWindows(Some(visit), pid as isize); }
}

impl ProcessJob {
    pub fn attach(process: isize) -> windows::core::Result<Self> {
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        // SAFETY: This creates an unnamed, non-inheritable job. The supplied
        // process handle remains owned by the caller during assignment.
        unsafe {
            let handle = CreateJobObjectW(None, windows_core::PCWSTR::null())?;
            let job = Self(handle.0 as isize);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&limits) as u32,
            )?;
            AssignProcessToJobObject(handle, HANDLE(process as _))?;
            Ok(job)
        }
    }
}

impl Drop for ProcessJob {
    fn drop(&mut self) {
        // SAFETY: Only successfully created, exclusively owned handles are stored.
        let _ = unsafe { CloseHandle(HANDLE(self.0 as _)) };
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: This type only owns successfully opened, non-inherited handles.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[derive(Clone, Copy)]
pub struct Process {
    pub pid: u32,
    created: u64,
}

impl Process {
    pub fn open(pid: u32) -> Option<Self> {
        if pid == 0 {
            return None;
        }
        // SAFETY: Only the creation time of this identified process is queried.
        let process = OwnedHandle(unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?
        });
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: The live handle and all four output values remain valid for the call.
        unsafe {
            GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user).ok()?
        };
        Some(Self {
            pid,
            created: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
        })
    }

    pub fn is_current(self) -> bool {
        Self::open(self.pid).is_some_and(|current| current.created == self.created)
    }

    pub fn children(self) -> Vec<(u32, String)> {
        if !self.is_current() {
            return Vec::new();
        }
        let children = snapshot()
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| entry.th32ParentProcessID == self.pid)
            .filter_map(|entry| {
                let child = Self::open(entry.th32ProcessID)?;
                (child.created >= self.created).then(|| (child.pid, process_name(&entry)))
            })
            .collect();
        if self.is_current() {
            children
        } else {
            Vec::new()
        }
    }

    pub fn idle_shell(self, executable: &str, has_launcher: bool) -> Option<u32> {
        if !self.is_current() {
            return None;
        }
        let processes = snapshot().ok()?;
        let root = processes
            .iter()
            .find(|entry| entry.th32ProcessID == self.pid)?;
        if !matches_name(root, executable) {
            return None;
        }
        let children = |pid: u32| {
            processes
                .iter()
                .filter(move |entry| entry.th32ParentProcessID == pid)
        };
        let mut direct = children(self.pid);
        let shell = if has_launcher {
            let child = direct.next()?;
            if !matches_name(child, executable) || children(child.th32ProcessID).next().is_some() {
                return None;
            }
            child.th32ProcessID
        } else {
            self.pid
        };
        (direct.next().is_none() && self.is_current()).then_some(shell)
    }
}

fn matches_name(entry: &PROCESSENTRY32W, expected: &str) -> bool {
    process_name(entry).eq_ignore_ascii_case(expected)
}

fn process_name(entry: &PROCESSENTRY32W) -> String {
    let end = entry
        .szExeFile
        .iter()
        .position(|value| *value == 0)
        .unwrap_or(entry.szExeFile.len());
    String::from_utf16_lossy(&entry.szExeFile[..end])
}

fn snapshot() -> windows::core::Result<Vec<PROCESSENTRY32W>> {
    // SAFETY: This requests a non-inherited process-list snapshot, without opening processes.
    let snapshot = OwnedHandle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)? });
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: The initialized entry has the required byte size and the handle remains owned here.
    unsafe { Process32FirstW(snapshot.0, &mut entry)? };
    let mut processes = vec![entry];
    loop {
        // SAFETY: The same live snapshot and initialized output record are used for enumeration.
        match unsafe { Process32NextW(snapshot.0, &mut entry) } {
            Ok(()) => processes.push(entry),
            Err(error) if error.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(processes),
            Err(error) => return Err(error),
        }
    }
}
