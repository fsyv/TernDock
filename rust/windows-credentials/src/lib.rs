#![cfg(windows)]

pub mod hello;

use std::{io, ptr, ptr::NonNull, sync::Mutex};

use windows_sys::Win32::{
    Foundation::ERROR_NOT_FOUND,
    Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_SESSION, CRED_TYPE, CRED_TYPE_DOMAIN_PASSWORD,
        CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
    },
};
use zeroize::Zeroizing;

static ACCESS: Mutex<()> = Mutex::new(());

struct Record(NonNull<CREDENTIALW>);

impl Record {
    fn read(target: &[u16], kind: CRED_TYPE) -> io::Result<Option<Self>> {
        let mut record = ptr::null_mut();
        // The callers construct a NUL-terminated target and CredReadW owns the returned allocation.
        if unsafe { CredReadW(target.as_ptr(), kind, 0, &mut record) } != 0 {
            return NonNull::new(record)
                .map(Self)
                .map(Some)
                .ok_or_else(|| io::Error::other("Credential Manager returned no record"));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
            return Ok(None);
        }
        Err(error)
    }

    fn has_comment(&self, expected: &[u16]) -> bool {
        // CredReadW keeps the NUL-terminated comment valid in the same allocation as the record.
        let comment = unsafe { self.0.as_ref().Comment };
        !comment.is_null()
            && expected.iter().enumerate().all(|(index, want)| {
                // Comparing in order stops at a mismatch or at the first NUL, even for short comments.
                unsafe { *comment.add(index) == *want }
            })
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        // This allocation came from CredReadW and has exactly one owner.
        unsafe { CredFree(self.0.as_ptr().cast()) };
    }
}

fn wide(text: &str) -> io::Result<Vec<u16>> {
    if text.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unexpected NUL in credential",
        ));
    }
    Ok(text.encode_utf16().chain([0]).collect())
}

pub enum RdpCredential {
    Saved,
    Temporary(SessionCredential),
}

/// Owns a temporary RDP domain credential. The marker identifies the record
/// created by this process, including when another client replaces it.
pub struct SessionCredential {
    target: Vec<u16>,
    marker: Vec<u16>,
}

impl SessionCredential {
    pub fn acquire(
        termsrv_target: &str,
        username: &str,
        password: &str,
        launch_id: &str,
    ) -> io::Result<RdpCredential> {
        if !termsrv_target.starts_with("TERMSRV/") || password.is_empty() || launch_id.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid RDP credential",
            ));
        }
        let credential = Self {
            target: wide(termsrv_target)?,
            marker: wide(&format!("TernDock RDP {launch_id}"))?,
        };
        // Release the lock before a failed or unused lease is dropped.
        let wrote = {
            let _lock = ACCESS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if Record::read(&credential.target, CRED_TYPE_DOMAIN_PASSWORD)?.is_some() {
                false
            } else {
                credential.write(username, password)?;
                true
            }
        };
        if wrote {
            Ok(RdpCredential::Temporary(credential))
        } else {
            Ok(RdpCredential::Saved)
        }
    }

    pub fn ensure_current(&self, username: &str, password: &str) -> io::Result<bool> {
        let _lock = ACCESS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(record) = Record::read(&self.target, CRED_TYPE_DOMAIN_PASSWORD)? {
            return Ok(record.has_comment(&self.marker));
        }
        self.write(username, password)?;
        Ok(true)
    }

    fn write(&self, username: &str, password: &str) -> io::Result<()> {
        let mut username = wide(username)?;
        let mut target = self.target.clone();
        let mut marker = self.marker.clone();
        let mut secret = Zeroizing::new(
            password
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        let size = u32::try_from(secret.len())
            .ok()
            .filter(|size| *size <= CRED_MAX_CREDENTIAL_BLOB_SIZE)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "RDP credential is too large")
            })?;
        let record = CREDENTIALW {
            Type: CRED_TYPE_DOMAIN_PASSWORD,
            TargetName: target.as_mut_ptr(),
            UserName: if username.len() > 1 {
                username.as_mut_ptr()
            } else {
                ptr::null_mut()
            },
            Comment: marker.as_mut_ptr(),
            CredentialBlob: secret.as_mut_ptr(),
            CredentialBlobSize: size,
            Persist: CRED_PERSIST_SESSION,
            ..Default::default()
        };
        // All string and blob buffers remain live until CredWriteW has copied them.
        if unsafe { CredWriteW(&record, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn remove(&self) -> io::Result<()> {
        let _lock = ACCESS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if Record::read(&self.target, CRED_TYPE_DOMAIN_PASSWORD)?
            .is_some_and(|record| record.has_comment(&self.marker))
        {
            // The target remains a live NUL-terminated buffer for the duration of the call.
            if unsafe { CredDeleteW(self.target.as_ptr(), CRED_TYPE_DOMAIN_PASSWORD, 0) } == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_NOT_FOUND as i32) {
                    return Err(error);
                }
            }
        }
        Ok(())
    }
}

impl Drop for SessionCredential {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}
