use std::{
    collections::hash_map::DefaultHasher,
    fmt,
    hash::{Hash, Hasher},
    io::{self, Cursor},
    num::NonZeroIsize,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    time::Duration,
};

use image::{
    DynamicImage, ImageDecoder, ImageEncoder, Limits,
    codecs::{
        bmp::BmpDecoder,
        png::{PngDecoder, PngEncoder},
    },
};
use windows_sys::Win32::{
    Foundation::{
        GlobalFree, HANDLE, HWND, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
            IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
        },
        Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize,
            GlobalUnlock, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE,
            UnmapViewOfFile,
        },
        SystemInformation::GetTickCount64,
        Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
    },
    UI::WindowsAndMessaging::GetForegroundWindow,
};

pub const MAX_CLIPBOARD_BYTES: usize = 50 * 1024 * 1024;
const MAX_BITMAP_PIXELS: u64 = 36_000_000; // Includes 8K UHD.
const MAX_BITMAP_DIMENSION: u32 = 8192;
const ECHO_WINDOW_MS: u64 = 3_000;
// Foundation's clipboard agent does not acknowledge the clipboard write.
pub const HOST_PASTE_DELAY: Duration = Duration::from_millis(180);
const LOCK_WAIT_MS: u32 = 20;
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const MAX_TYPED_TEXT_UNITS: usize = 65_536;

pub(crate) fn read_text_to_type(hwnd: HWND) -> Result<Option<String>, ClipboardError> {
    let lock = ClipboardLock::open(hwnd)?;
    let bytes = lock.read_format(CF_UNICODETEXT, (MAX_TYPED_TEXT_UNITS + 1) * 2)?;
    drop(lock);
    bytes
        .map(|bytes| decode_windows_text(&bytes))
        .transpose()
        .map(|text| text.filter(|text| !text.is_empty()))
}
const CF_DIBV5: u32 = 17;
const PNG_FORMAT_NAME: &[u16] = &[b'P' as u16, b'N' as u16, b'G' as u16, 0];
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Debug)]
pub enum ClipboardError {
    Busy,
    TooLarge,
    InvalidText,
    InvalidImage,
    Windows(std::io::Error),
}

impl fmt::Display for ClipboardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => formatter.write_str("Windows clipboard is busy"),
            Self::TooLarge => formatter.write_str("Clipboard data exceeds the size limit"),
            Self::InvalidText => formatter.write_str("Clipboard text is malformed"),
            Self::InvalidImage => formatter.write_str("Clipboard image is malformed"),
            Self::Windows(error) => write!(formatter, "Windows clipboard: {error}"),
        }
    }
}

impl std::error::Error for ClipboardError {}

#[derive(Debug, PartialEq, Eq)]
pub enum ClipboardPayload {
    Text(String),
    Png(Vec<u8>),
}

impl ClipboardPayload {
    pub fn from_text_bytes(bytes: &[u8]) -> Result<Self, ClipboardError> {
        validate_wire_size(bytes.len())?;
        let text = std::str::from_utf8(bytes).map_err(|_| ClipboardError::InvalidText)?;
        if text.as_bytes().contains(&0) {
            return Err(ClipboardError::InvalidText);
        }
        Ok(Self::Text(text.replace("\r\n", "\n")))
    }

    pub fn from_png_bytes(bytes: &[u8]) -> Result<Self, ClipboardError> {
        let length = png_length(bytes)?;
        Ok(Self::Png(bytes[..length].to_vec()))
    }

    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Text(text) => text.as_bytes(),
            Self::Png(bytes) => bytes,
        }
    }

    pub fn is_png(&self) -> bool {
        matches!(self, Self::Png(_))
    }

    fn content_key(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        self.is_png().hash(&mut hash);
        self.bytes().hash(&mut hash);
        hash.finish()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CopyToken {
    sequence: u32,
    content: u64,
    purpose: LocalCopyPurpose,
}

impl CopyToken {
    pub fn sequence(self) -> u32 {
        self.sequence
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalCopyPurpose {
    Synchronize,
    Paste,
}

#[derive(Debug)]
pub struct LocalCopy {
    pub token: CopyToken,
    pub payload: ClipboardPayload,
}

/// Each view owns its focus state and shares clipboard metadata with its playback process group.
pub struct ClipboardSync {
    owner: Option<u64>,
    shared: SharedClipboard,
}

impl ClipboardSync {
    pub fn for_playback(root_pid: u32) -> io::Result<Self> {
        // Each host's worker has a separate namespace for clipboard state.
        let mut shared =
            SharedClipboard::open(&format!("Local\\TernDock.Clipboard.v3.{root_pid}"))?;
        match shared.with_state(|state| state.initialize(sequence())) {
            Err(ClipboardError::Windows(error)) => return Err(error),
            // The next clipboard operation initializes the baseline if the peer is busy.
            Err(ClipboardError::Busy) | Ok(()) => {}
            Err(error) => return Err(io::Error::other(error)),
        }
        Ok(Self {
            owner: None,
            shared,
        })
    }

    pub fn set_focus(&mut self, owner: u64, focused: bool) {
        if focused {
            self.owner = Some(owner);
        } else if self.owner == Some(owner) {
            self.owner = None;
        }
    }

    pub fn foreground_sequence(&self, owner: u64, hwnd: NonZeroIsize) -> Option<u32> {
        (self.owner == Some(owner) && is_foreground(hwnd)).then(sequence)
    }

    pub fn recent_send_delay(
        &mut self,
        owner: u64,
        hwnd: NonZeroIsize,
    ) -> Result<Option<(u32, Duration)>, ClipboardError> {
        let Some(current) = self.foreground_sequence(owner, hwnd) else {
            return Ok(None);
        };
        self.shared.with_state(|state| {
            state
                .paste_delay(current, ticks())
                .map(|delay| (current, delay))
        })
    }

    pub fn poll_local(
        &mut self,
        owner: u64,
        hwnd: NonZeroIsize,
        purpose: LocalCopyPurpose,
    ) -> Result<Option<LocalCopy>, ClipboardError> {
        if self.owner != Some(owner) || !is_foreground(hwnd) {
            return Ok(None);
        }
        let should_read = self.shared.with_state(|state| {
            let current = sequence();
            state.initialize(current);
            state.should_read(current, purpose)
        })?;
        if !should_read {
            return Ok(None);
        }

        let open = ClipboardLock::open(ptr::null_mut())?;
        if !is_foreground(hwnd) {
            return Ok(None);
        }
        let raw = open.read();
        // Delayed-rendered Windows formats can update the sequence during GetClipboardData.
        let current = sequence();
        drop(open);

        let payload = match raw.and_then(RawClipboard::into_payload) {
            Ok(Some(payload)) => payload,
            Ok(None) => {
                self.skip_local(
                    owner,
                    hwnd,
                    CopyToken {
                        sequence: current,
                        content: 0,
                        purpose,
                    },
                )?;
                return Ok(None);
            }
            Err(error) => {
                if !matches!(error, ClipboardError::Busy | ClipboardError::Windows(_)) {
                    self.skip_local(
                        owner,
                        hwnd,
                        CopyToken {
                            sequence: current,
                            content: 0,
                            purpose,
                        },
                    )?;
                }
                return Err(error);
            }
        };
        let token = CopyToken {
            sequence: current,
            content: payload.content_key(),
            purpose,
        };
        if !is_foreground(hwnd)
            || !self
                .shared
                .with_state(|state| state.may_send(token, sequence()))?
        {
            return Ok(None);
        }
        Ok(Some(LocalCopy { token, payload }))
    }

    /// The callback queues an already prepared command. Blob upload stays outside this method.
    pub fn send_local(
        &mut self,
        owner: u64,
        hwnd: NonZeroIsize,
        token: CopyToken,
        send: impl FnOnce() -> bool,
    ) -> Result<bool, ClipboardError> {
        self.finish_local(owner, hwnd, token, Some(send))
    }

    pub fn skip_local(
        &mut self,
        owner: u64,
        hwnd: NonZeroIsize,
        token: CopyToken,
    ) -> Result<bool, ClipboardError> {
        self.finish_local(owner, hwnd, token, None::<fn() -> bool>)
    }

    fn finish_local(
        &mut self,
        owner: u64,
        hwnd: NonZeroIsize,
        token: CopyToken,
        send: Option<impl FnOnce() -> bool>,
    ) -> Result<bool, ClipboardError> {
        if self.owner != Some(owner) || !is_foreground(hwnd) {
            return Ok(false);
        }
        self.shared.with_state(|state| {
            if !state.should_read(token.sequence, token.purpose) {
                return Ok(false);
            }
            // Keep another app from replacing the clipboard between the sequence check and send.
            let _open = ClipboardLock::open(ptr::null_mut())?;
            let current = sequence();
            state.initialize(current);
            if !is_foreground(hwnd) || !state.may_send(token, current) {
                return Ok(false);
            }
            if let Some(send) = send {
                if !send() {
                    return Ok(false);
                }
                state.record_sent(token, ticks());
            } else {
                state.observe(current);
            }
            Ok(true)
        })?
    }

    /// Requires the live HWND of the foreground view. Returns false for a non-owner or an echo.
    pub fn apply_remote(
        &mut self,
        owner: u64,
        hwnd: NonZeroIsize,
        payload: &ClipboardPayload,
        expected_sequence: Option<u32>,
    ) -> Result<bool, ClipboardError> {
        if self.owner != Some(owner) || !is_foreground(hwnd) {
            return Ok(false);
        }
        let key = payload.content_key();
        let initial_sequence = sequence();
        if expected_sequence.is_some_and(|expected| expected != initial_sequence) {
            return Ok(false);
        }
        if self
            .shared
            .with_state(|state| state.is_echo(initial_sequence, key, ticks()))?
        {
            return Ok(false);
        }

        // Validate and allocate all formats before changing Windows clipboard state.
        let (primary, bitmap) = match payload {
            ClipboardPayload::Text(text) => {
                validate_wire_size(text.len())?;
                if text.as_bytes().contains(&0) {
                    return Err(ClipboardError::InvalidText);
                }
                let windows_text = text.replace("\r\n", "\n").replace('\n', "\r\n");
                let encoded: Vec<u8> = windows_text
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect();
                ((CF_UNICODETEXT, TransferBlock::new(&encoded)?), None)
            }
            ClipboardPayload::Png(png) => {
                let exact = &png[..png_length(png)?];
                let bitmap = dibv5(&decode_png(exact)?)?;
                let format = png_format()?;
                (
                    (format, TransferBlock::new(exact)?),
                    Some(TransferBlock::new(&bitmap)?),
                )
            }
        };

        self.shared.with_state(|state| {
            if !is_foreground(hwnd) || state.is_echo(initial_sequence, key, ticks()) {
                return Ok(false);
            }
            let open = ClipboardLock::open(hwnd.get() as HWND)?;
            // A focus change or local copy may have happened during image preparation.
            if !is_foreground(hwnd) || sequence() != initial_sequence {
                return Ok(false);
            }
            let result = open.replace(primary, bitmap);
            let updated = sequence();
            if result.is_ok() || initial_sequence != updated {
                state.record_received(updated, key);
            }
            result.map(|()| true)
        })?
    }
}

#[derive(Default)]
#[repr(C)]
struct ClipboardMetadata {
    // Zero means uninitialized. Adding one in u64 preserves the full u32 sequence range.
    observed_sequence: u64,
    baseline_sequence: u64,
    received_sequence: u64,
    received_content: u64,
    sent_sequence: u64,
    sent_tick: u64,
    sent_content: u64,
}

impl ClipboardMetadata {
    fn initialize(&mut self, sequence: u32) {
        if self.observed_sequence == 0 {
            self.observe(sequence);
            self.baseline_sequence = self.observed_sequence;
        }
    }

    fn observe(&mut self, sequence: u32) {
        self.observed_sequence = u64::from(sequence) + 1;
        self.baseline_sequence = 0;
    }

    fn observed(&self, sequence: u32) -> bool {
        self.observed_sequence == u64::from(sequence) + 1
    }

    fn should_read(&self, sequence: u32, purpose: LocalCopyPurpose) -> bool {
        !self.observed(sequence)
            || (purpose == LocalCopyPurpose::Paste
                && self.baseline_sequence == u64::from(sequence) + 1)
    }

    fn may_send(&self, token: CopyToken, current: u32) -> bool {
        token.sequence == current && self.should_read(current, token.purpose)
    }

    fn record_sent(&mut self, token: CopyToken, now: u64) {
        self.observe(token.sequence);
        self.sent_sequence = self.observed_sequence;
        self.sent_content = token.content;
        self.sent_tick = now.saturating_add(1);
    }

    fn paste_delay(&self, sequence: u32, now: u64) -> Option<Duration> {
        if self.sent_sequence != u64::from(sequence) + 1
            || !self.observed(sequence)
            || self.sent_tick == 0
        {
            return None;
        }
        let elapsed = Duration::from_millis(now.saturating_sub(self.sent_tick - 1));
        (elapsed < HOST_PASTE_DELAY).then(|| HOST_PASTE_DELAY - elapsed)
    }

    fn record_received(&mut self, sequence: u32, content: u64) {
        self.observe(sequence);
        self.received_sequence = u64::from(sequence) + 1;
        self.received_content = content;
    }

    fn is_echo(&self, sequence: u32, content: u64, now: u64) -> bool {
        (self.received_sequence == u64::from(sequence) + 1 && self.received_content == content)
            || (self.sent_tick != 0
                && self.sent_content == content
                && now.saturating_sub(self.sent_tick - 1) < ECHO_WINDOW_MS)
    }
}

struct SharedClipboard {
    mutex: OwnedHandle,
    _mapping: OwnedHandle,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

impl SharedClipboard {
    fn open(name: &str) -> io::Result<Self> {
        let mutex_name = object_name(name, ".lock");
        let mapping_name = object_name(name, ".data");
        let size = size_of::<ClipboardMetadata>();
        // SECURITY_ATTRIBUTES is null so handles are non-inheritable. The page-file mapping
        // starts with zeroed metadata and disappears when the last view closes.
        unsafe {
            let mutex = owned_handle(CreateMutexW(ptr::null(), 0, mutex_name.as_ptr()))?;
            let mapping = owned_handle(CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE,
                0,
                size as u32,
                mapping_name.as_ptr(),
            ))?;
            let view = MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_WRITE, 0, 0, size);
            if view.Value.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                mutex,
                _mapping: mapping,
                view,
            })
        }
    }

    fn with_state<T>(
        &mut self,
        access: impl FnOnce(&mut ClipboardMetadata) -> T,
    ) -> Result<T, ClipboardError> {
        let raw = self.mutex.as_raw_handle();
        // The Windows mutex serializes every access to the shared mapping, including across processes.
        let abandoned = match unsafe { WaitForSingleObject(raw, LOCK_WAIT_MS) } {
            WAIT_OBJECT_0 => false,
            WAIT_ABANDONED => true,
            WAIT_TIMEOUT => return Err(ClipboardError::Busy),
            _ => return Err(windows_error()),
        };
        let _guard = SharedMutexGuard(raw);
        // The mapped page is aligned and holds ClipboardMetadata with valid integer bit patterns.
        let data = unsafe { &mut *self.view.Value.cast::<ClipboardMetadata>() };
        if abandoned {
            *data = ClipboardMetadata::default();
        }
        Ok(access(data))
    }
}

impl Drop for SharedClipboard {
    fn drop(&mut self) {
        // Unmap before the retained handles leave scope.
        unsafe { UnmapViewOfFile(self.view) };
    }
}

struct SharedMutexGuard(HANDLE);

impl Drop for SharedMutexGuard {
    fn drop(&mut self) {
        // This guard is created after acquiring the mutex and never leaves the waiting thread.
        unsafe { ReleaseMutex(self.0) };
    }
}

fn object_name(name: &str, suffix: &str) -> Vec<u16> {
    name.encode_utf16()
        .chain(suffix.encode_utf16())
        .chain([0])
        .collect()
}

fn owned_handle(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        // The caller passes a newly acquired kernel handle which is closed by OwnedHandle.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

fn is_foreground(hwnd: NonZeroIsize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};
    unsafe { GetForegroundWindow() == GetAncestor(hwnd.get() as HWND, GA_ROOT) }
}

fn ticks() -> u64 {
    // The system uptime clock uses the same monotonic time base in every process.
    unsafe { GetTickCount64() }
}

fn sequence() -> u32 {
    // SAFETY: This is a read-only query for the current window station.
    unsafe { GetClipboardSequenceNumber() }
}

fn png_format() -> Result<u32, ClipboardError> {
    // SAFETY: This is a live, null-terminated UTF-16 constant for a registered clipboard format.
    let format = unsafe { RegisterClipboardFormatW(PNG_FORMAT_NAME.as_ptr()) };
    if format == 0 {
        return Err(windows_error());
    }
    Ok(format)
}

fn windows_error() -> ClipboardError {
    ClipboardError::Windows(std::io::Error::last_os_error())
}

struct ClipboardLock;

impl ClipboardLock {
    fn open(hwnd: HWND) -> Result<Self, ClipboardError> {
        // SAFETY: HWND is null for read-only access or is the owning window on this thread.
        if unsafe { OpenClipboard(hwnd) } == 0 {
            return Err(ClipboardError::Busy);
        }
        Ok(Self)
    }

    fn read(&self) -> Result<RawClipboard, ClipboardError> {
        let png = png_format()?;
        for (format, size) in [
            (png, MAX_CLIPBOARD_BYTES),
            (CF_DIBV5, MAX_BITMAP_PIXELS as usize * 4 + 1024 * 1024),
            (CF_DIB, MAX_BITMAP_PIXELS as usize * 4 + 1024 * 1024),
            (CF_UNICODETEXT, MAX_CLIPBOARD_BYTES * 2 + 2),
        ] {
            if let Some(bytes) = self.read_format(format, size)? {
                return Ok(match format {
                    CF_UNICODETEXT => RawClipboard::Utf16(bytes),
                    CF_DIBV5 | CF_DIB => RawClipboard::Dib(bytes),
                    _ => RawClipboard::Png(bytes),
                });
            }
        }
        Ok(RawClipboard::Empty)
    }

    fn read_format(&self, format: u32, limit: usize) -> Result<Option<Vec<u8>>, ClipboardError> {
        // These formats use global memory owned by Windows. Copy it while both locks are held.
        unsafe {
            if IsClipboardFormatAvailable(format) == 0 {
                return Ok(None);
            }
            let handle = GetClipboardData(format);
            if handle.is_null() {
                return Err(windows_error());
            }
            let length = GlobalSize(handle);
            if length == 0 {
                return Ok(None);
            }
            if length > limit {
                return Err(ClipboardError::TooLarge);
            }
            let block = GlobalLockGuard::new(handle)?;
            Ok(Some(
                std::slice::from_raw_parts(block.data.cast_const(), length).to_vec(),
            ))
        }
    }

    fn replace(
        &self,
        (format, primary): (u32, TransferBlock),
        bitmap: Option<TransferBlock>,
    ) -> Result<(), ClipboardError> {
        // SAFETY: We hold the clipboard lock associated with a live owning window.
        if unsafe { EmptyClipboard() } == 0 {
            return Err(windows_error());
        }
        primary.transfer(format)?;
        if let Some(bitmap) = bitmap {
            bitmap.transfer(CF_DIBV5)?;
        }
        Ok(())
    }
}

impl Drop for ClipboardLock {
    fn drop(&mut self) {
        // SAFETY: ClipboardLock is created only when this thread successfully opens it.
        unsafe { CloseClipboard() };
    }
}

struct GlobalLockGuard {
    handle: HANDLE,
    data: *mut u8,
}

impl GlobalLockGuard {
    fn new(handle: HANDLE) -> Result<Self, ClipboardError> {
        // SAFETY: Callers supply a valid global memory handle of the checked size.
        let data = unsafe { GlobalLock(handle) }.cast::<u8>();
        if data.is_null() {
            return Err(windows_error());
        }
        Ok(Self { handle, data })
    }
}

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        // SAFETY: Paired with the successful GlobalLock in new.
        unsafe { GlobalUnlock(self.handle) };
    }
}

struct TransferBlock(HANDLE);

impl TransferBlock {
    fn new(bytes: &[u8]) -> Result<Self, ClipboardError> {
        // SAFETY: Windows requires a movable global block to transfer clipboard ownership.
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
        if handle.is_null() {
            return Err(windows_error());
        }
        let block = Self(handle);
        let locked = GlobalLockGuard::new(handle)?;
        // SAFETY: The allocated and locked block has bytes.len() bytes and does not overlap bytes.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), locked.data, bytes.len()) };
        drop(locked);
        Ok(block)
    }

    fn transfer(mut self, format: u32) -> Result<(), ClipboardError> {
        // SAFETY: The caller holds the clipboard lock and the movable block is unlocked.
        if unsafe { SetClipboardData(format, self.0) }.is_null() {
            return Err(windows_error());
        }
        self.0 = ptr::null_mut();
        Ok(())
    }
}

impl Drop for TransferBlock {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: A successful SetClipboardData nulls the handle. Any remaining handle
            // still belongs to this allocation.
            unsafe { GlobalFree(self.0) };
        }
    }
}

enum RawClipboard {
    Empty,
    Utf16(Vec<u8>),
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

impl RawClipboard {
    fn into_payload(self) -> Result<Option<ClipboardPayload>, ClipboardError> {
        let payload = match self {
            Self::Empty => return Ok(None),
            Self::Utf16(bytes) => {
                let text = decode_windows_text(&bytes)?;
                if text.is_empty() {
                    return Ok(None);
                }
                ClipboardPayload::Text(text)
            }
            Self::Png(mut bytes) => {
                bytes.truncate(png_length(&bytes)?);
                ClipboardPayload::Png(bytes)
            }
            Self::Dib(bytes) => {
                let image = decode_dib(bytes)?.into_rgba8();
                let mut png = Vec::new();
                PngEncoder::new(&mut png)
                    .write_image(
                        image.as_raw(),
                        image.width(),
                        image.height(),
                        image::ExtendedColorType::Rgba8,
                    )
                    .map_err(|_| ClipboardError::InvalidImage)?;
                validate_wire_size(png.len())?;
                ClipboardPayload::Png(png)
            }
        };
        Ok(Some(payload))
    }
}

fn validate_wire_size(length: usize) -> Result<(), ClipboardError> {
    if length > MAX_CLIPBOARD_BYTES {
        return Err(ClipboardError::TooLarge);
    }
    Ok(())
}

fn decode_windows_text(bytes: &[u8]) -> Result<String, ClipboardError> {
    let pairs = bytes.as_chunks::<2>().0;
    let end = pairs
        .iter()
        .position(|pair| *pair == [0, 0])
        .ok_or(ClipboardError::InvalidText)?;
    let text: Vec<u16> = pairs[..end]
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    let text = String::from_utf16(&text)
        .map_err(|_| ClipboardError::InvalidText)?
        .replace("\r\n", "\n");
    validate_wire_size(text.len())?;
    Ok(text)
}

fn png_length(png: &[u8]) -> Result<usize, ClipboardError> {
    validate_wire_size(png.len())?;
    if !png.starts_with(PNG_SIGNATURE) || png.get(8..16) != Some(b"\0\0\0\rIHDR") {
        return Err(ClipboardError::InvalidImage);
    }

    fn read_be_word(bytes: &[u8], offset: usize) -> Result<u32, ClipboardError> {
        bytes
            .get(offset..offset + 4)
            .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
            .map(u32::from_be_bytes)
            .ok_or(ClipboardError::InvalidImage)
    }

    validate_dimensions(read_be_word(png, 16)?, read_be_word(png, 20)?)?;
    // GlobalSize can include allocator padding. Stop at the PNG end chunk rather than
    // sending padding bytes to another device or treating them as part of the echo key.
    let mut offset = PNG_SIGNATURE.len();
    while offset + 12 <= png.len() {
        let length = read_be_word(png, offset)? as usize;
        let end = offset
            .checked_add(length)
            .and_then(|end| end.checked_add(12))
            .filter(|end| *end <= png.len())
            .ok_or(ClipboardError::InvalidImage)?;
        if length == 0 && png.get(offset + 4..offset + 8) == Some(b"IEND") {
            return Ok(end);
        }
        offset = end;
    }
    Err(ClipboardError::InvalidImage)
}

fn validate_dimensions(width: u32, height: u32) -> Result<(), ClipboardError> {
    if width == 0 || height == 0 {
        return Err(ClipboardError::InvalidImage);
    }
    if width > MAX_BITMAP_DIMENSION
        || height > MAX_BITMAP_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_BITMAP_PIXELS
    {
        return Err(ClipboardError::TooLarge);
    }
    Ok(())
}

fn decoder_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_BITMAP_DIMENSION);
    limits.max_image_height = Some(MAX_BITMAP_DIMENSION);
    limits.max_alloc = Some(MAX_BITMAP_PIXELS * 8 + 8 * 1024 * 1024);
    limits
}

fn decode_png(png: &[u8]) -> Result<image::RgbaImage, ClipboardError> {
    let decoder = PngDecoder::with_limits(Cursor::new(png), decoder_limits())
        .map_err(|_| ClipboardError::InvalidImage)?;
    let (width, height) = decoder.dimensions();
    validate_dimensions(width, height)?;
    DynamicImage::from_decoder(decoder)
        .map(DynamicImage::into_rgba8)
        .map_err(|_| ClipboardError::InvalidImage)
}

fn decode_dib(mut bytes: Vec<u8>) -> Result<DynamicImage, ClipboardError> {
    fn read_le_word(bytes: &[u8], offset: usize) -> Result<u32, ClipboardError> {
        bytes
            .get(offset..offset + 4)
            .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
            .map(u32::from_le_bytes)
            .ok_or(ClipboardError::InvalidImage)
    }

    // Validate dimensions before giving the DIB header to the image decoder.
    let header_size = read_le_word(&bytes, 0)?;
    let (width, height) = if header_size == 12 {
        let packed_dimensions = read_le_word(&bytes, 4)?;
        (packed_dimensions & 0xffff, packed_dimensions >> 16)
    } else {
        let width = read_le_word(&bytes, 4)? as i32;
        let height = read_le_word(&bytes, 8)? as i32;
        (
            u32::try_from(width).map_err(|_| ClipboardError::InvalidImage)?,
            height.unsigned_abs(),
        )
    };
    validate_dimensions(width, height)?;

    let mut decoder = if matches!(header_size, 108 | 124) && read_le_word(&bytes, 16)? == 3 {
        // V4/V5 carry BI_BITFIELDS masks inside their header. Supply the explicit pixel
        // offset through a BMP file header because the headerless decoder skips extra bytes.
        const FILE_HEADER: usize = 14;
        let old_size = bytes.len();
        let palette_size = usize::try_from(read_le_word(&bytes, 32)?)
            .ok()
            .and_then(|entries| entries.checked_mul(4))
            .ok_or(ClipboardError::InvalidImage)?;
        let image_start = (header_size as usize)
            .checked_add(palette_size)
            .filter(|&offset| offset < old_size)
            .ok_or(ClipboardError::InvalidImage)?;
        bytes.resize(old_size + FILE_HEADER, 0);
        bytes.copy_within(..old_size, FILE_HEADER);
        bytes[..FILE_HEADER].fill(0);
        bytes[..2].copy_from_slice(b"BM");
        bytes[2..6].copy_from_slice(&((old_size + FILE_HEADER) as u32).to_le_bytes());
        bytes[10..14].copy_from_slice(&((image_start + FILE_HEADER) as u32).to_le_bytes());
        BmpDecoder::new(Cursor::new(bytes))
    } else {
        BmpDecoder::new_without_file_header(Cursor::new(bytes))
    }
    .map_err(|_| ClipboardError::InvalidImage)?;
    decoder
        .set_limits(decoder_limits())
        .map_err(|_| ClipboardError::InvalidImage)?;
    DynamicImage::from_decoder(decoder).map_err(|_| ClipboardError::InvalidImage)
}

fn dibv5(image: &image::RgbaImage) -> Result<Vec<u8>, ClipboardError> {
    let (width, height) = image.dimensions();
    validate_dimensions(width, height)?;
    const HEADER_SIZE: usize = 124;
    let mut bytes = vec![0; HEADER_SIZE];
    let planes_and_bits_per_pixel = (32 << 16) | 1;
    for (offset, field) in [
        (0, HEADER_SIZE as u32),
        (4, width),
        (8, height),
        (12, planes_and_bits_per_pixel),
        (16, 3), // BI_BITFIELDS.
        (20, width * height * 4),
        (40, 0x00ff0000),
        (44, 0x0000ff00),
        (48, 0x000000ff),
        (52, 0xff000000),
        (56, 0x73524742), // LCS_sRGB.
        (108, 4),         // LCS_GM_IMAGES.
    ] {
        bytes[offset..offset + 4].copy_from_slice(&field.to_le_bytes());
    }

    bytes.reserve(image.as_raw().len());
    // Positive DIB height uses bottom-up rows, including for Word's clipboard reader.
    for row in image.as_raw().chunks_exact(width as usize * 4).rev() {
        for [red, green, blue, alpha] in row.as_chunks::<4>().0 {
            bytes.extend_from_slice(&[*blue, *green, *red, *alpha]);
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels() -> image::RgbaImage {
        image::RgbaImage::from_fn(2, 2, |x, y| {
            image::Rgba([40 * x as u8, 80 * y as u8, 200, 100 * (x + y) as u8])
        })
    }

    fn png(image: &image::RgbaImage) -> Vec<u8> {
        let mut output = Vec::new();
        PngEncoder::new(&mut output)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        output
    }

    #[test]
    fn text_conversion_preserves_cjk_emoji_and_normalizes_windows_line_endings() {
        let source = "测试 🌕\r\n下一行\0";
        let mut input: Vec<u8> = source.encode_utf16().flat_map(u16::to_le_bytes).collect();
        input.extend([9, 9, 9]); // GlobalSize may contain padding after the terminator.
        assert_eq!(decode_windows_text(&input).unwrap(), "测试 🌕\n下一行");
        assert_eq!(
            ClipboardPayload::from_text_bytes("测\r\n试".as_bytes()).unwrap(),
            ClipboardPayload::Text("测\n试".to_string())
        );
        assert!(matches!(
            ClipboardPayload::from_text_bytes(b"a\0b"),
            Err(ClipboardError::InvalidText)
        ));
    }

    #[test]
    fn png_allocation_padding_is_not_part_of_the_transferred_image() {
        let image = pixels();
        let original = png(&image);
        let mut padded = original.clone();
        padded.extend([0xab; 9]);
        let payload = ClipboardPayload::from_png_bytes(&padded).unwrap();
        assert_eq!(payload, ClipboardPayload::Png(original));
        assert_eq!(decode_png(payload.bytes()).unwrap(), image);
    }

    #[test]
    fn rejects_bogus_png_dimensions_before_decoding() {
        let mut bytes = png(&pixels());
        bytes[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(
            ClipboardPayload::from_png_bytes(&bytes),
            Err(ClipboardError::TooLarge)
        ));
        bytes.truncate(16);
        assert!(matches!(
            ClipboardPayload::from_png_bytes(&bytes),
            Err(ClipboardError::InvalidImage)
        ));
    }

    #[test]
    fn round_trip_through_windows_bitmap_preserves_orientation_and_alpha() {
        let image = pixels();
        let bytes = dibv5(&image).unwrap();
        assert_eq!(decode_dib(bytes.clone()).unwrap().into_rgba8(), image);
        let item = RawClipboard::Dib(bytes).into_payload().unwrap().unwrap();
        assert_eq!(decode_png(item.bytes()).unwrap(), image);
    }

    #[test]
    fn background_window_cannot_read_or_overwrite_and_old_blur_does_not_remove_new_owner() {
        let shared = SharedClipboard::open(&test_scope("focus")).unwrap();
        let mut clipboard = ClipboardSync {
            owner: None,
            shared,
        };
        let hwnd_placeholder = NonZeroIsize::new(1).unwrap();
        clipboard.set_focus(1, true);
        clipboard.set_focus(2, true);
        clipboard.set_focus(1, false);
        assert_eq!(clipboard.owner, Some(2));
        for purpose in [LocalCopyPurpose::Synchronize, LocalCopyPurpose::Paste] {
            assert!(
                clipboard
                    .poll_local(1, hwnd_placeholder, purpose)
                    .unwrap()
                    .is_none()
            );
        }
        let payload = ClipboardPayload::Text("text".to_owned());
        assert!(
            !clipboard
                .apply_remote(1, hwnd_placeholder, &payload, None)
                .unwrap()
        );
        let token = CopyToken {
            sequence: 10,
            content: payload.content_key(),
            purpose: LocalCopyPurpose::Paste,
        };
        assert!(
            !clipboard
                .send_local(1, hwnd_placeholder, token, || panic!("background send"))
                .unwrap()
        );
        clipboard.set_focus(2, false);
        assert_eq!(clipboard.owner, None);
    }

    fn test_scope(label: &str) -> String {
        format!(
            "Local\\TernDock.Clipboard.Test.{}.{}",
            std::process::id(),
            label
        )
    }

    #[test]
    fn metadata_dedupes_sequences_and_suppresses_recent_echoes() {
        let mut state = ClipboardMetadata::default();
        let token = CopyToken {
            sequence: u32::MAX,
            content: 11,
            purpose: LocalCopyPurpose::Synchronize,
        };
        state.initialize(7);
        assert!(state.may_send(token, u32::MAX));
        assert!(!state.may_send(token, 0));
        state.record_sent(token, 1_000);
        assert!(!state.may_send(token, u32::MAX));
        assert!(state.is_echo(0, token.content, 3_999));
        assert!(!state.is_echo(0, token.content, 4_000));

        state.record_received(0, 12);
        state.initialize(9);
        assert!(state.observed(0));
        assert!(state.is_echo(0, 12, 10_000));
        assert!(!state.is_echo(1, 12, 10_000));
        assert!(state.may_send(
            CopyToken {
                sequence: 1,
                content: 12,
                purpose: LocalCopyPurpose::Synchronize,
            },
            1
        ));
    }

    #[test]
    fn explicit_paste_can_send_the_initial_local_copy_once() {
        let mut state = ClipboardMetadata::default();
        let token = CopyToken {
            sequence: u32::MAX,
            content: 41,
            purpose: LocalCopyPurpose::Paste,
        };
        state.initialize(token.sequence);
        state.initialize(0); // A second view does not replace the original baseline.
        assert!(!state.should_read(token.sequence, LocalCopyPurpose::Synchronize));
        assert!(state.should_read(token.sequence, LocalCopyPurpose::Paste));
        assert!(!state.may_send(token, 0));
        assert!(state.may_send(token, token.sequence));
        state.record_sent(token, 1000);
        assert!(!state.may_send(token, token.sequence));

        state.record_received(0, 42);
        assert!(!state.should_read(0, LocalCopyPurpose::Paste));
        assert!(state.should_read(1, LocalCopyPurpose::Synchronize));
    }

    #[test]
    fn paste_waits_only_for_the_clipboard_sequence_the_peer_just_sent() {
        let name = test_scope("paste-delay");
        let mut sender = SharedClipboard::open(&name).unwrap();
        let mut other_view = SharedClipboard::open(&name).unwrap();
        let token = CopyToken {
            sequence: u32::MAX,
            content: 81,
            purpose: LocalCopyPurpose::Synchronize,
        };
        sender
            .with_state(|state| state.record_sent(token, 1000))
            .unwrap();
        other_view
            .with_state(|state| {
                assert!(!state.should_read(token.sequence, LocalCopyPurpose::Paste));
                assert_eq!(
                    state.paste_delay(token.sequence, 1000),
                    Some(HOST_PASTE_DELAY)
                );
                assert_eq!(
                    state.paste_delay(token.sequence, 1179),
                    Some(Duration::from_millis(1))
                );
                assert_eq!(state.paste_delay(token.sequence, 1180), None);
                assert_eq!(state.paste_delay(0, 1010), None);
                state.record_received(1, 82);
                assert_eq!(state.paste_delay(1, 1020), None);
                assert_eq!(state.paste_delay(token.sequence, 1020), None);
            })
            .unwrap();
    }

    #[test]
    fn metadata_lock_returns_busy_while_a_peer_holds_it() {
        use std::{sync::mpsc, time::Duration};

        let name = test_scope("contention");
        let mut view = SharedClipboard::open(&name).unwrap();
        let (held, ready) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let peer = std::thread::spawn(move || {
            let mut peer = SharedClipboard::open(&name).unwrap();
            peer.with_state(|state| {
                held.send(()).unwrap();
                proceed.recv_timeout(Duration::from_secs(2)).unwrap();
                state.observe(11);
            })
            .unwrap();
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let while_held = view.with_state(|_| ());
        release.send(()).unwrap();
        peer.join().unwrap();
        assert!(matches!(while_held, Err(ClipboardError::Busy)));
        view.with_state(|state| assert!(state.observed(11)))
            .unwrap();
    }

    #[test]
    fn playback_processes_share_only_their_metadata() {
        use std::{os::windows::process::CommandExt, process::Command, time::Duration};
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        const CHILD_SCOPE: &str = "DESKFERRY_CLIPBOARD_TEST_CHILD_SCOPE";
        if let Ok(name) = std::env::var(CHILD_SCOPE) {
            let mut clipboard = SharedClipboard::open(&name).unwrap();
            clipboard
                .with_state(|state| {
                    assert!(state.observed(41));
                    state.record_received(42, 17);
                })
                .unwrap();
            return;
        }

        let name = test_scope("lifetime");
        let mut root = SharedClipboard::open(&name).unwrap();
        let mut independent = SharedClipboard::open(&test_scope("independent")).unwrap();
        root.with_state(|state| state.observe(41)).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "clipboard::tests::playback_processes_share_only_their_metadata",
            ])
            .env(CHILD_SCOPE, &name)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("isolated clipboard metadata child did not exit");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success());
        root.with_state(|state| assert!(state.is_echo(42, 17, 0)))
            .unwrap();
        independent
            .with_state(|state| assert!(!state.observed(42)))
            .unwrap();
    }
}
