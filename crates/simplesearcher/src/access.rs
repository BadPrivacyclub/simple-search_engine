//! Visibility of paths for a given user. A file is visible when the user may list the
//! directory that holds it, the same rule Explorer follows. Results are cached per
//! directory, since permissions are almost always inherited from the folder.

use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::sync::Mutex;

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows::Win32::Security::{
    AccessCheck, DuplicateToken, SecurityImpersonation, DACL_SECURITY_INFORMATION, GENERIC_MAPPING,
    GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PRIVILEGE_SET, PSECURITY_DESCRIPTOR,
    TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ALL_ACCESS, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_LIST_DIRECTORY,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
};

use crate::update::split_path;

/// Checks directory permissions against one user's token.
pub struct AccessChecker {
    token: HANDLE,
    cache: Mutex<HashMap<String, bool>>,
}

// The token is a kernel handle, valid on any thread. The cache is behind a mutex.
unsafe impl Send for AccessChecker {}
unsafe impl Sync for AccessChecker {}

impl AccessChecker {
    /// Checker for the user that runs this process.
    pub fn current_user() -> Result<Self, String> {
        let mut token = HANDLE(std::ptr::null_mut());
        unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_DUPLICATE | TOKEN_QUERY,
                &mut token,
            )
        }
        .map_err(|e| e.to_string())?;
        Self::from_token(token)
    }

    /// Checker for the user the current thread impersonates, for example a service
    /// thread after `ImpersonateNamedPipeClient`. Fails when the thread does not
    /// impersonate anyone.
    pub fn current_thread() -> Result<Self, String> {
        let mut token = HANDLE(std::ptr::null_mut());
        unsafe {
            OpenThreadToken(
                GetCurrentThread(),
                TOKEN_DUPLICATE | TOKEN_QUERY,
                true,
                &mut token,
            )
        }
        .map_err(|e| e.to_string())?;
        Self::from_token(token)
    }

    /// Takes ownership of `token` and keeps an impersonation copy, which AccessCheck needs.
    fn from_token(token: HANDLE) -> Result<Self, String> {
        let mut copy = HANDLE(std::ptr::null_mut());
        let result = unsafe { DuplicateToken(token, SecurityImpersonation, &mut copy) };
        unsafe {
            let _ = CloseHandle(token);
        }
        result.map_err(|e| e.to_string())?;
        Ok(Self {
            token: copy,
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// Whether the user may list the contents of `dir`. A missing directory or an
    /// unreadable security descriptor counts as no access.
    pub fn can_list(&self, dir: &str) -> bool {
        let key = dir.to_lowercase();
        if let Some(&allowed) = self.cache.lock().unwrap().get(&key) {
            return allowed;
        }
        let allowed = self.check(dir);
        self.cache.lock().unwrap().insert(key, allowed);
        allowed
    }

    /// Whether the user may see `path`, that is, list the directory holding it.
    pub fn can_see(&self, path: &str) -> bool {
        match split_path(path) {
            Some((dir, _)) => self.can_list(&dir),
            None => self.can_list(path),
        }
    }

    fn check(&self, dir: &str) -> bool {
        let wide: Vec<u16> = std::ffi::OsStr::new(dir)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let mut descriptor = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
        let status = unsafe {
            GetNamedSecurityInfoW(
                PCWSTR(wide.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                None,
                None,
                None,
                None,
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return false;
        }
        let mapping = GENERIC_MAPPING {
            GenericRead: FILE_GENERIC_READ.0,
            GenericWrite: FILE_GENERIC_WRITE.0,
            GenericExecute: FILE_GENERIC_EXECUTE.0,
            GenericAll: FILE_ALL_ACCESS.0,
        };
        let mut privileges = PRIVILEGE_SET::default();
        let mut privileges_len = std::mem::size_of::<PRIVILEGE_SET>() as u32;
        let mut granted = 0u32;
        let mut allowed = BOOL(0);
        let checked = unsafe {
            AccessCheck(
                descriptor,
                self.token,
                FILE_LIST_DIRECTORY.0,
                &mapping,
                Some(&mut privileges as *mut PRIVILEGE_SET),
                &mut privileges_len,
                &mut granted,
                &mut allowed,
            )
        };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
        checked.is_ok() && allowed.as_bool()
    }
}

impl Drop for AccessChecker {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.token);
        }
    }
}
