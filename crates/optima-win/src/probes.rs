//! Optima.Platform.Windows.Probes: the real registry, file system and process list behind the
//! game detection engine, the .lnk URI scan, and the resource readings of the health checks.

use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use optima_core::abstractions::{DriveSpace, FileSystemProbe, ProcessProbe, ProcessUsage, RegistryProbe, ResourceProbe, ShortcutResolver};
use optima_core::error::{Error, Result};
use optima_core::text;
use regex::Regex;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::native::registry::{CLASSES_ROOT, CURRENT_USER, Key, LOCAL_MACHINE};
use crate::native::{from_wide, pcwstr, process, wide};

/// Real registry access; `key_path` starts with its hive ("HKLM\...", "HKEY_CURRENT_USER\...").
#[derive(Default)]
pub struct WindowsRegistryProbe;

fn split(key_path: &str) -> Option<(windows::Win32::System::Registry::HKEY, &str)> {
    let (hive, sub_path) = key_path.split_once('\\')?;
    let hive = match hive.to_ascii_uppercase().as_str() {
        "HKLM" | "HKEY_LOCAL_MACHINE" => LOCAL_MACHINE,
        "HKCU" | "HKEY_CURRENT_USER" => CURRENT_USER,
        "HKCR" | "HKEY_CLASSES_ROOT" => CLASSES_ROOT,
        _ => return None,
    };
    Some((hive, sub_path))
}

impl RegistryProbe for WindowsRegistryProbe {
    fn value(&self, key_path: &str, value_name: &str) -> Option<String> {
        let (hive, sub_path) = split(key_path)?;
        Key::open(hive, sub_path)?.value(value_name).map(|v| v.to_dotnet_string())
    }

    fn sub_key_names(&self, key_path: &str) -> Vec<String> {
        split(key_path).and_then(|(hive, sub_path)| Key::open(hive, sub_path)).map(|k| k.sub_key_names()).unwrap_or_default()
    }
}

#[derive(Default)]
pub struct WindowsFileSystemProbe;

/// A `*` / `?` wildcard against a file name, in any case, as Directory.EnumerateFiles matches.
fn wildcard(pattern: &[char], name: &[char]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some('*'), _) => wildcard(&pattern[1..], name) || (!name.is_empty() && wildcard(pattern, &name[1..])),
        (Some('?'), Some(_)) => wildcard(&pattern[1..], &name[1..]),
        (Some(p), Some(n)) => text::eq_ignore_case(&p.to_string(), &n.to_string()) && wildcard(&pattern[1..], &name[1..]),
        _ => false,
    }
}

/// File.ReadAllText: the encoding from a byte order mark, UTF-8 without one.
fn decode_text(bytes: &[u8]) -> String {
    let utf16 = |b: &[u8], le: bool| {
        let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| if le { u16::from_le_bytes(*c) } else { u16::from_be_bytes(*c) }).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, true),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, false),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

impl FileSystemProbe for WindowsFileSystemProbe {
    fn file_exists(&self, path: &str) -> bool {
        Path::new(path).is_file()
    }

    fn directory_exists(&self, path: &str) -> bool {
        Path::new(path).is_dir()
    }

    fn enumerate_files(&self, directory: &str, pattern: &str) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(directory) else { return Vec::new() };
        let pattern: Vec<char> = pattern.chars().collect();
        entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .filter(|e| wildcard(&pattern, &e.file_name().to_string_lossy().chars().collect::<Vec<_>>()))
            .map(|e| Path::new(directory).join(e.file_name()).to_string_lossy().into_owned())
            .collect()
    }

    fn read_all_text(&self, path: &str) -> Option<String> {
        std::fs::read(path).ok().map(|b| decode_text(&b))
    }
}

#[derive(Default)]
pub struct WindowsProcessProbe;

impl ProcessProbe for WindowsProcessProbe {
    fn processes(&self) -> Vec<(i32, String)> {
        process::running()
    }
}

/// Extracts protocol URIs from .lnk shortcuts by scanning the raw bytes for URI text.
#[derive(Default)]
pub struct LnkShortcutResolver;

// 0.8.8's pattern ended in a lazy run and a lookahead for a non-printable character or the end;
// a greedy run of printable characters stops at exactly the same place.
static URI_PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-zA-Z][a-zA-Z0-9+.-]{2,30}://[\x20-\x7E]+").unwrap());

fn utf16_le(bytes: &[u8]) -> String {
    String::from_utf16_lossy(&bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>())
}

pub fn extract_uri(bytes: &[u8]) -> Option<String> {
    let find = |text: String| URI_PATTERN.find(&text).map(|m| m.as_str().to_string());
    find(utf16_le(bytes))
        // The string table is not aligned: after an odd-length ANSI block the UTF-16 text starts on
        // an odd byte and the decode above sees garbage.
        .or_else(|| (bytes.len() > 1).then(|| find(utf16_le(&bytes[1..]))).flatten())
        .or_else(|| find(bytes.iter().map(|b| *b as char).collect()))
}

impl ShortcutResolver for LnkShortcutResolver {
    fn extract_uri(&self, shortcut_path: &str) -> Option<String> {
        extract_uri(&std::fs::read(shortcut_path).ok()?)
    }

    fn display_name(&self, shortcut_path: &str) -> Option<String> {
        Path::new(shortcut_path).file_stem().map(|s| s.to_string_lossy().into_owned())
    }
}

/// What the Disk Space and Optima Overhead checks read.
#[derive(Default)]
pub struct WindowsResourceProbe;

impl ResourceProbe for WindowsResourceProbe {
    fn system_drive(&self) -> Result<DriveSpace> {
        let mut buffer = [0u16; 260];
        let length = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
        let directory = from_wide(&buffer[..length.min(buffer.len())]);
        let name = match directory.get(..3) {
            Some(root) if root.ends_with(":\\") => root.to_string(),
            _ => r"C:\".to_string(),
        };
        let root = wide(&name);
        let mut available = 0u64;
        unsafe { GetDiskFreeSpaceExW(pcwstr(&root), Some(&mut available), None, None) }
            .map_err(|e| Error::other(format!("Reading the free space on {name} failed: {}", e.message())))?;
        Ok(DriveSpace { name, available_bytes: available })
    }

    fn own_process(&self) -> Result<ProcessUsage> {
        let me = unsafe { GetCurrentProcess() };
        let own = std::process::id() as i32;
        Ok(ProcessUsage {
            total_processor_time: process::total_processor_time(me).unwrap_or(Duration::ZERO),
            working_set_bytes: process::working_set_bytes(me).unwrap_or(0),
            threads: process::entries().into_iter().find(|e| e.id == own).map_or(0, |e| e.threads),
        })
    }

    fn helper_working_sets(&self) -> Vec<u64> {
        process::running()
            .into_iter()
            .filter(|(_, name)| text::eq_ignore_case(name, "Optima.Watchdog"))
            .filter_map(|(id, _)| process::open_query(id).and_then(|h| process::working_set_bytes(*h)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16_bytes(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }

    #[test]
    fn a_uri_is_found_in_utf16_at_either_alignment_and_in_ansi() {
        let uri = "googleplaygames://launch/?id=com.criticalforceentertainment.criticalops&lid=1";
        let mut lnk = vec![0x4C, 0, 0, 0, 1, 2, 3];
        lnk.extend(utf16_bytes(uri));
        lnk.extend([0, 0, 0x10]);
        assert_eq!(extract_uri(&lnk).as_deref(), Some(uri));
        let mut aligned = vec![0x4C, 0, 0, 0];
        aligned.extend(utf16_bytes(uri));
        assert_eq!(extract_uri(&aligned).as_deref(), Some(uri));
        let mut ansi = vec![1, 2];
        ansi.extend(uri.bytes());
        ansi.push(0);
        assert_eq!(extract_uri(&ansi).as_deref(), Some(uri));
        assert_eq!(extract_uri(b"no uri here"), None);
        assert_eq!(LnkShortcutResolver.display_name(r"C:\x\Critical Ops.lnk").as_deref(), Some("Critical Ops"));
    }

    #[test]
    fn registry_paths_name_their_hive() {
        let probe = WindowsRegistryProbe;
        let build = probe.value(r"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuildNumber");
        assert!(build.unwrap().parse::<i32>().unwrap() > 10000);
        assert!(probe.value(r"HKXX\SOFTWARE", "x").is_none());
        assert!(probe.sub_key_names(r"HKLM\SOFTWARE").iter().any(|k| k == "Microsoft"));
    }

    #[test]
    fn files_are_listed_by_wildcard_and_read_by_their_mark() {
        let folder = std::env::temp_dir().join(format!("optima-probe-{}-{}", std::process::id(), optima_core::json::unix_ticks_now()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("Game.LNK"), [0xEF, 0xBB, 0xBF, b'h', b'i']).unwrap();
        std::fs::write(folder.join("game.lnkx"), "").unwrap();
        std::fs::write(folder.join("notes.txt"), [0xFF, 0xFE, b'o', 0, b'k', 0]).unwrap();
        let probe = WindowsFileSystemProbe;
        let dir = folder.to_str().unwrap();
        let found = probe.enumerate_files(dir, "*.lnk");
        let text = probe.read_all_text(folder.join("notes.txt").to_str().unwrap());
        let bom = probe.read_all_text(folder.join("Game.LNK").to_str().unwrap());
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(found, [folder.join("Game.LNK").to_str().unwrap()]);
        assert_eq!((text.as_deref(), bom.as_deref()), (Some("ok"), Some("hi")));
        assert!(probe.enumerate_files(r"C:\optima-no-such-folder", "*").is_empty());
    }

    #[test]
    fn the_resource_readings_describe_this_process() {
        let probe = WindowsResourceProbe;
        let drive = probe.system_drive().unwrap();
        assert!(drive.name.ends_with(":\\") && drive.available_bytes > 0);
        let usage = probe.own_process().unwrap();
        assert!(usage.working_set_bytes > 0 && usage.threads > 0);
        let _ = probe.helper_working_sets();
    }
}
