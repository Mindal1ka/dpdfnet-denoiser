//! Thin registry helpers. Writes to MMDevices go through `REG_OPTION_BACKUP_RESTORE`
//! (SeRestorePrivilege), so endpoint key ACLs are never modified.

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, HANDLE, LUID, WIN32_ERROR};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_core::{HSTRING, PCWSTR};

pub type Res<T> = Result<T, String>;

pub struct Key(pub HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn err(op: &str, path: &str, e: WIN32_ERROR) -> String {
    format!("{op} {path}: {}", windows_core::Error::from(e.to_hresult()).message())
}

pub fn open_read(root: HKEY, path: &str) -> Res<Option<Key>> {
    let mut h = HKEY::default();
    let r = unsafe { RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_READ, &mut h) };
    if r == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if r.is_err() {
        return Err(err("open", path, r));
    }
    Ok(Some(Key(h)))
}

/// Opens or creates a key for writing. `privileged` uses backup/restore semantics.
pub fn open_write(root: HKEY, path: &str, privileged: bool) -> Res<(Key, bool)> {
    let mut h = HKEY::default();
    let mut disp = REG_CREATE_KEY_DISPOSITION::default();
    let opts = if privileged { REG_OPTION_BACKUP_RESTORE } else { REG_OPTION_NON_VOLATILE };
    let r = unsafe {
        RegCreateKeyExW(root, &HSTRING::from(path), None, PCWSTR::null(), opts, KEY_ALL_ACCESS, None, &mut h, Some(&mut disp))
    };
    if r.is_err() {
        return Err(err("create/open for write", path, r));
    }
    Ok((Key(h), disp == REG_CREATED_NEW_KEY))
}

#[derive(Clone, Debug)]
pub struct Value {
    pub name: String,
    pub ty: REG_VALUE_TYPE,
    pub data: Vec<u8>,
}

pub fn get(k: &Key, name: &str) -> Res<Option<Value>> {
    let n = HSTRING::from(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut cb = 0u32;
    let r = unsafe { RegQueryValueExW(k.0, &n, None, Some(&mut ty), None, Some(&mut cb)) };
    if r == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if r.is_err() {
        return Err(err("query", name, r));
    }
    let mut data = vec![0u8; cb as usize];
    let r = unsafe { RegQueryValueExW(k.0, &n, None, Some(&mut ty), Some(data.as_mut_ptr()), Some(&mut cb)) };
    if r.is_err() {
        return Err(err("query", name, r));
    }
    data.truncate(cb as usize);
    Ok(Some(Value { name: name.into(), ty, data }))
}

pub fn set(k: &Key, name: &str, ty: REG_VALUE_TYPE, data: &[u8]) -> Res<()> {
    let r = unsafe { RegSetValueExW(k.0, &HSTRING::from(name), None, ty, Some(data)) };
    if r.is_err() { Err(err("set", name, r)) } else { Ok(()) }
}

pub fn delete(k: &Key, name: &str) -> Res<()> {
    let r = unsafe { RegDeleteValueW(k.0, &HSTRING::from(name)) };
    if r.is_err() && r != ERROR_FILE_NOT_FOUND { Err(err("delete", name, r)) } else { Ok(()) }
}

pub fn delete_tree(root: HKEY, path: &str) -> Res<()> {
    let r = unsafe { RegDeleteTreeW(root, &HSTRING::from(path)) };
    if r.is_err() && r != ERROR_FILE_NOT_FOUND { Err(err("delete tree", path, r)) } else { Ok(()) }
}

pub fn values(k: &Key) -> Res<Vec<Value>> {
    let mut out = Vec::new();
    for i in 0.. {
        let mut name = vec![0u16; 16384];
        let mut cch = name.len() as u32;
        let r = unsafe { RegEnumValueW(k.0, i, Some(windows_core::PWSTR(name.as_mut_ptr())), &mut cch, None, None, None, None) };
        if r == ERROR_NO_MORE_ITEMS {
            break;
        }
        if r.is_err() {
            return Err(err("enum values", "", r));
        }
        let name = String::from_utf16_lossy(&name[..cch as usize]);
        if let Some(v) = get(k, &name)? {
            out.push(v);
        }
    }
    Ok(out)
}

pub fn subkeys(k: &Key) -> Res<Vec<String>> {
    let mut out = Vec::new();
    for i in 0.. {
        let mut name = vec![0u16; 256];
        let mut cch = name.len() as u32;
        let r = unsafe { RegEnumKeyExW(k.0, i, Some(windows_core::PWSTR(name.as_mut_ptr())), &mut cch, None, None, None, None) };
        if r == ERROR_NO_MORE_ITEMS {
            break;
        }
        if r.is_err() {
            return Err(err("enum keys", "", r));
        }
        out.push(String::from_utf16_lossy(&name[..cch as usize]));
    }
    Ok(out)
}

// ---- encoding ---------------------------------------------------------------------------------

pub fn sz(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

pub fn multi_sz(items: &[String]) -> Vec<u8> {
    let mut w: Vec<u16> = Vec::new();
    for s in items {
        w.extend(s.encode_utf16());
        w.push(0);
    }
    w.push(0);
    w.into_iter().flat_map(u16::to_le_bytes).collect()
}

pub fn dword(v: u32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

fn utf16(data: &[u8]) -> Vec<u16> {
    data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}

pub fn decode(v: &Value) -> String {
    match v.ty {
        REG_SZ | REG_EXPAND_SZ => String::from_utf16_lossy(&utf16(&v.data)).trim_end_matches('\0').to_string(),
        REG_MULTI_SZ => decode_multi(&v.data).join(" | "),
        REG_DWORD if v.data.len() >= 4 => format!("0x{:08x}", u32::from_le_bytes(v.data[..4].try_into().unwrap())),
        _ => format!("<type {} {} bytes>", v.ty.0, v.data.len()),
    }
}

pub fn decode_multi(data: &[u8]) -> Vec<String> {
    String::from_utf16_lossy(&utf16(data))
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn as_string(v: &Value) -> Option<String> {
    matches!(v.ty, REG_SZ | REG_EXPAND_SZ).then(|| decode(v))
}

// ---- privileges -------------------------------------------------------------------------------

pub fn enable_privileges(names: &[&str]) -> Res<()> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).map_err(|e| e.to_string())?;
        for n in names {
            let mut luid = LUID::default();
            LookupPrivilegeValueW(PCWSTR::null(), &HSTRING::from(*n), &mut luid).map_err(|e| format!("{n}: {e}"))?;
            let tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
            };
            AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None).map_err(|e| format!("{n}: {e}"))?;
            // AdjustTokenPrivileges "succeeds" with ERROR_NOT_ALL_ASSIGNED when the privilege is missing.
            let last = windows::Win32::Foundation::GetLastError();
            if last.0 != 0 {
                return Err(format!("privilege {n} not held (run from an elevated terminal)"));
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(token);
    }
    Ok(())
}
