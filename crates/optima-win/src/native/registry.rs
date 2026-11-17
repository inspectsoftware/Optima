//! Microsoft.Win32.Registry, the part Optima uses: read a value as .NET's `GetValue` gives it,
//! list subkeys, and write or delete a value under HKCU. 64-bit view, as a 64-bit .NET process sees.

use optima_core::error::Result;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD, REG_EXPAND_SZ,
    REG_MULTI_SZ, REG_OPTION_NON_VOLATILE, REG_QWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW,
    RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{PCWSTR, PWSTR};

use super::{expand_environment, pcwstr, wide, win32};

pub use windows::Win32::System::Registry::HKEY as Hive;
pub const CURRENT_USER: HKEY = HKEY_CURRENT_USER;
pub const LOCAL_MACHINE: HKEY = HKEY_LOCAL_MACHINE;
pub const CLASSES_ROOT: HKEY = HKEY_CLASSES_ROOT;

/// A registry value as `RegistryKey.GetValue` hands it back (REG_EXPAND_SZ already expanded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegValue {
    Dword(u32),
    Qword(u64),
    Text(String),
    MultiText(Vec<String>),
    Binary(Vec<u8>),
}

impl RegValue {
    /// `GetValue(...)?.ToString()`: a DWORD as the signed int .NET boxes it in.
    pub fn to_dotnet_string(&self) -> String {
        match self {
            Self::Dword(v) => (*v as i32).to_string(),
            Self::Qword(v) => (*v as i64).to_string(),
            Self::Text(s) => s.clone(),
            Self::MultiText(_) => "System.String[]".into(),
            Self::Binary(_) => "System.Byte[]".into(),
        }
    }

    pub fn as_dword(&self) -> Option<i32> {
        match self {
            Self::Dword(v) => Some(*v as i32),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s),
            _ => None,
        }
    }
}

/// An open key, closed on drop.
pub struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

impl Key {
    pub fn open(hive: HKEY, path: &str) -> Option<Self> {
        Self::try_open(hive, path).ok().flatten()
    }

    /// Opened for reading; none when it does not exist, an error when it cannot be read.
    pub fn try_open(hive: HKEY, path: &str) -> Result<Option<Self>> {
        let path_w = wide(path);
        let mut key = HKEY::default();
        match unsafe { RegOpenKeyExW(hive, pcwstr(&path_w), None, KEY_READ, &mut key) } {
            ERROR_SUCCESS => Ok(Some(Self(key))),
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
            error => Err(win32(&format!("Opening registry key {path} failed"), error)),
        }
    }

    /// `CreateSubKey`: opens the key for writing, creating it (and its parents) when missing.
    pub fn create(hive: HKEY, path: &str) -> Result<Self> {
        let path_w = wide(path);
        let mut key = HKEY::default();
        let error = unsafe {
            RegCreateKeyExW(hive, pcwstr(&path_w), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_READ | KEY_WRITE, None, &mut key, None)
        };
        if error == ERROR_SUCCESS { Ok(Self(key)) } else { Err(win32(&format!("Creating registry key {path} failed"), error)) }
    }

    pub fn value(&self, name: &str) -> Option<RegValue> {
        let name = wide(name);
        let (mut kind, mut size) = (REG_VALUE_TYPE::default(), 0u32);
        // Asked twice: the value can grow between the size query and the read.
        for _ in 0..3 {
            if unsafe { RegQueryValueExW(self.0, pcwstr(&name), None, Some(&mut kind), None, Some(&mut size)) } != ERROR_SUCCESS {
                return None;
            }
            let mut data = vec![0u8; size as usize + 2];
            let mut got = data.len() as u32;
            match unsafe { RegQueryValueExW(self.0, pcwstr(&name), None, Some(&mut kind), Some(data.as_mut_ptr()), Some(&mut got)) } {
                ERROR_SUCCESS => {
                    data.truncate(got as usize);
                    return Some(decode(kind, data));
                }
                _ => size = got,
            }
        }
        None
    }

    pub fn sub_key_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut buffer = [0u16; 256];
        for index in 0.. {
            let mut length = buffer.len() as u32;
            let error = unsafe { RegEnumKeyExW(self.0, index, Some(PWSTR(buffer.as_mut_ptr())), &mut length, None, None, None, None) };
            if error != ERROR_SUCCESS {
                break;
            }
            names.push(String::from_utf16_lossy(&buffer[..length as usize]));
        }
        names
    }

    pub fn set_dword(&self, name: &str, value: u32) -> Result<()> {
        self.set(name, REG_DWORD, &value.to_le_bytes())
    }

    pub fn set_string(&self, name: &str, value: &str) -> Result<()> {
        let bytes: Vec<u8> = wide(value).iter().flat_map(|u| u.to_le_bytes()).collect();
        self.set(name, REG_SZ, &bytes)
    }

    fn set(&self, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> Result<()> {
        let name_w = wide(name);
        let error = unsafe { RegSetValueExW(self.0, pcwstr(&name_w), None, kind, Some(data)) };
        if error == ERROR_SUCCESS { Ok(()) } else { Err(win32(&format!("Writing registry value {name} failed"), error)) }
    }

    /// `DeleteValue(name, throwOnMissingValue: false)`.
    pub fn delete_value(&self, name: &str) -> Result<()> {
        let name_w = wide(name);
        match unsafe { RegDeleteValueW(self.0, pcwstr(&name_w)) } {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
            error => Err(win32(&format!("Deleting registry value {name} failed"), error)),
        }
    }
}

fn utf16(data: &[u8]) -> Vec<u16> {
    data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect()
}

fn decode(kind: REG_VALUE_TYPE, data: Vec<u8>) -> RegValue {
    let text = |data: &[u8]| {
        let units = utf16(data);
        let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
        String::from_utf16_lossy(&units[..end])
    };
    match kind {
        REG_DWORD if data.len() >= 4 => RegValue::Dword(u32::from_le_bytes(data[..4].try_into().unwrap())),
        REG_QWORD if data.len() >= 8 => RegValue::Qword(u64::from_le_bytes(data[..8].try_into().unwrap())),
        REG_SZ => RegValue::Text(text(&data)),
        REG_EXPAND_SZ => RegValue::Text(expand_environment(&text(&data))),
        REG_MULTI_SZ => {
            let units = utf16(&data);
            let mut parts: Vec<String> = units.split(|u| *u == 0).map(String::from_utf16_lossy).collect();
            while parts.last().is_some_and(String::is_empty) {
                parts.pop();
            }
            RegValue::MultiText(parts)
        }
        _ => RegValue::Binary(data),
    }
}

/// One value, or none when the key or the value is missing or unreadable.
pub fn value(hive: HKEY, path: &str, name: &str) -> Option<RegValue> {
    Key::open(hive, path)?.value(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_read_as_dotnet_gives_them() {
        // Read-only: keys every Windows has.
        let build = value(LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuildNumber").unwrap();
        assert!(build.as_text().unwrap().parse::<i32>().unwrap() > 10000);
        let major = value(LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentMajorVersionNumber").unwrap();
        assert_eq!(major.to_dotnet_string(), "10");
        assert!(value(LOCAL_MACHINE, r"SOFTWARE\Optima\No\Such\Key", "x").is_none());
        let keys = Key::open(LOCAL_MACHINE, "SOFTWARE").unwrap().sub_key_names();
        assert!(keys.iter().any(|k| k == "Microsoft"));
    }

    #[test]
    fn a_dword_prints_as_the_signed_int_dotnet_boxes() {
        assert_eq!(RegValue::Dword(u32::MAX).to_dotnet_string(), "-1");
        assert_eq!(decode(REG_MULTI_SZ, "a\0b\0\0".encode_utf16().flat_map(|u| u.to_le_bytes()).collect()), RegValue::MultiText(vec!["a".into(), "b".into()]));
    }
}
