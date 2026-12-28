//! Windows access control lists that restrict IPC files to the current user.

use anyhow::{Result, bail};
use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorDacl, GetTokenInformation, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{CreateDirectoryW, FILE_ATTRIBUTE_REPARSE_POINT};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

struct Local(*mut core::ffi::c_void);
impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this pointer was allocated by Windows for LocalFree.
            unsafe { LocalFree(self.0) };
        }
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

unsafe fn sid_string(sid: PSID) -> Result<String> {
    if sid.is_null() {
        bail!("missing security identifier");
    }
    let mut out = null_mut();
    // SAFETY: caller guarantees sid is valid.
    if unsafe { ConvertSidToStringSidW(sid, &mut out) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let _guard = Local(out.cast());
    let mut len = 0;
    // SAFETY: ConvertSidToStringSidW returns a NUL-terminated string.
    unsafe {
        while *out.add(len) != 0 {
            len += 1;
        }
        Ok(String::from_utf16_lossy(std::slice::from_raw_parts(
            out, len,
        )))
    }
}

pub fn current_sid() -> Result<String> {
    // SAFETY: handles and buffers are valid for the duration of each call.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let mut len = 0u32;
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len);
        let err = io::Error::last_os_error();
        CloseHandle(token);
        if ok == 0 {
            return Err(err.into());
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        sid_string(user.User.Sid)
    }
}

fn descriptor(sddl: &str) -> Result<Local> {
    let w: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
    let mut sd = null_mut();
    // SAFETY: w is NUL-terminated and sd is a valid output pointer.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(Local(sd))
}

pub fn check_not_link(path: &Path) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        bail!(
            "unsafe IPC path {}: refusing to use a symlink or reparse point",
            path.display()
        );
    }
    Ok(meta)
}

fn owner_allowed(owner: &str, me: &str) -> bool {
    // Elevated processes may create objects owned by the Administrators group.
    owner == me || owner == "S-1-5-32-544"
}

struct AclInfo {
    owner: String,
    private: bool,
}

fn inspect(path: &Path) -> Result<AclInfo> {
    let me = current_sid()?;
    let w = wide(path);
    // SAFETY: all output pointers are valid; the descriptor lives until _guard drops.
    unsafe {
        let mut owner: PSID = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let mut sd = null_mut();
        let rc = GetNamedSecurityInfoW(
            w.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        );
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32).into());
        }
        let _guard = Local(sd);
        let owner = sid_string(owner)?;
        let mut private = !dacl.is_null();
        if !dacl.is_null() {
            for i in 0..(*dacl).AceCount as u32 {
                let mut ace = null_mut();
                if GetAce(dacl, i, &mut ace) == 0 {
                    return Err(io::Error::last_os_error().into());
                }
                let header = &*(ace as *const ACE_HEADER);
                match header.AceType {
                    0 => {
                        let allowed = ace as *mut ACCESS_ALLOWED_ACE;
                        let sid = std::ptr::addr_of_mut!((*allowed).SidStart) as PSID;
                        let s = sid_string(sid)?;
                        if s != me && s != "S-1-5-18" {
                            private = false;
                        }
                    }
                    1 => {} // deny entries cannot grant access
                    _ => private = false,
                }
            }
        }
        Ok(AclInfo { owner, private })
    }
}

fn restrict(path: &Path, directory: bool) -> Result<()> {
    let me = current_sid()?;
    let info = inspect(path)?;
    if !owner_allowed(&info.owner, &me) {
        bail!("unsafe IPC path {}: owned by another user", path.display());
    }
    let inherit = if directory { "OICI" } else { "" };
    let sd = descriptor(&format!("D:P(A;{inherit};FA;;;{me})"))?;
    let mut w = wide(path);
    // SAFETY: sd is a valid security descriptor and its DACL remains alive during the call.
    unsafe {
        let mut present = 0;
        let mut defaulted = 0;
        let mut dacl = null_mut();
        if GetSecurityDescriptorDacl(sd.0, &mut present, &mut dacl, &mut defaulted) == 0
            || present == 0
            || dacl.is_null()
        {
            bail!("cannot build private access control list");
        }
        let rc = SetNamedSecurityInfoW(
            w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            dacl,
            null(),
        );
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32).into());
        }
    }
    verify(path, directory)
}

pub fn verify(path: &Path, directory: bool) -> Result<()> {
    let meta = check_not_link(path)?;
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        bail!("unsafe IPC path {}: unexpected file type", path.display());
    }
    let me = current_sid()?;
    let info = inspect(path)?;
    if !owner_allowed(&info.owner, &me) {
        bail!("unsafe IPC path {}: owned by another user", path.display());
    }
    if !info.private {
        bail!(
            "unsafe IPC path {}: accessible to other users",
            path.display()
        );
    }
    Ok(())
}

pub fn secure_dir(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            let me = current_sid()?;
            let sd = descriptor(&format!("O:{me}D:P(A;OICI;FA;;;{me})"))?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: 0,
            };
            let w = wide(dir);
            // SAFETY: path and security attributes are valid for this call.
            if unsafe { CreateDirectoryW(w.as_ptr(), &sa) } == 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(e.into());
                }
            }
        }
        Err(e) => return Err(e.into()),
    }
    let meta = check_not_link(dir)?;
    if !meta.is_dir() {
        bail!("unsafe IPC directory {}: not a directory", dir.display());
    }
    restrict(dir, true)
}

pub fn secure_file(path: &Path) -> Result<()> {
    check_not_link(path)?;
    restrict(path, false)
}
