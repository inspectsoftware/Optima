//! Passive reader for Google Play Games on PC's own log folder
//! (%LOCALAPPDATA%\Google\Play Games\Logs) (GpgLogReader.cs).

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{LocalOffset, local_text, unix_ticks};
use crate::detection::driver_package::decode_text;

const SERIAL_LOG_NAME: &str = "AndroidSerial.log";
const TAIL_BYTES: u64 = 512 * 1024;

pub struct GpgLogReader {
    logs_directory: PathBuf,
}

impl GpgLogReader {
    pub fn new(logs_directory: impl Into<PathBuf>) -> Self {
        Self { logs_directory: logs_directory.into() }
    }

    /// The signed-in user's GPG log folder.
    pub fn for_current_user() -> Self {
        Self::new(PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join(r"Google\Play Games\Logs"))
    }

    pub fn logs_folder_exists(&self) -> bool {
        self.logs_directory.is_dir()
    }

    /// The live logcat file GPG is writing to now (it is rotated to a backup name when full).
    pub fn serial_log_path(&self) -> PathBuf {
        self.logs_directory.join(SERIAL_LOG_NAME)
    }

    /// The sibling CrashReporting folder, when it exists.
    pub fn crash_reporting_directory(&self) -> Option<PathBuf> {
        Some(self.logs_directory.parent()?.join("CrashReporting")).filter(|d| d.is_dir())
    }

    /// The last `max_lines` (C# default 400) of the live file, with the newest backup in front when
    /// the live file is short (it was just rotated). Unreadable files give nothing.
    pub fn read_recent_serial_lines(&self, max_lines: usize) -> Vec<String> {
        self.try_read_recent_serial_lines(max_lines).unwrap_or_default()
    }

    fn try_read_recent_serial_lines(&self, max_lines: usize) -> io::Result<Vec<String>> {
        if !self.logs_folder_exists() {
            return Ok(Vec::new());
        }
        let live = read_tail_lines(&self.serial_log_path())?;
        let mut lines = Vec::new();
        if live.len() < max_lines {
            let newest_backup = files_with_times(&self.logs_directory)?
                .into_iter()
                .filter(|(path, _)| is_backup_name(path))
                .max_by_key(|(_, modified)| *modified);
            if let Some((path, _)) = newest_backup {
                lines.extend(read_tail_lines(&path)?);
            }
        }
        lines.extend(live);
        Ok(lines.split_off(lines.len().saturating_sub(max_lines)))
    }

    /// How long ago GPG's Service.log was written, in minutes.
    pub fn service_log_age_minutes(&self) -> Option<f64> {
        let modified = fs::metadata(self.logs_directory.join("Service.log")).ok()?.modified().ok()?;
        Some(match SystemTime::now().duration_since(modified) {
            Ok(age) => age.as_secs_f64() / 60.0,
            Err(ahead) => -ahead.duration().as_secs_f64() / 60.0,
        })
    }

    /// "name (N KB, yyyy-MM-dd HH:mm:ss)" for the newest `max` files (C# default 10) in
    /// CrashReporting, in local time.
    pub fn list_minidump_names(&self, max: usize, local_offset: LocalOffset) -> Vec<String> {
        let Some(dir) = self.crash_reporting_directory() else { return Vec::new() };
        let Ok(mut files) = files_with_times(&dir) else { return Vec::new() };
        files.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
        files
            .into_iter()
            .take(max)
            .filter_map(|(path, modified)| {
                let kb = fs::metadata(&path).ok()?.len() / 1024;
                let at = unix_ticks(modified);
                let name = path.file_name()?.to_string_lossy().into_owned();
                Some(format!("{name} ({kb} KB, {})", local_text(at, local_offset(at))))
            })
            .collect()
    }
}

/// `AndroidSerial-bkup-*.log`, in any case as Windows matches it.
fn is_backup_name(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    name.starts_with("androidserial-bkup-") && name.ends_with(".log")
}

/// The folder's files (not subfolders) and when each was last written.
fn files_with_times(dir: &Path) -> io::Result<Vec<(PathBuf, SystemTime)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_file() {
            files.push((entry.path(), meta.modified()?));
        }
    }
    Ok(files)
}

/// The last 512 KiB of a file as lines; a cut first line is dropped.
fn read_tail_lines(path: &Path) -> io::Result<Vec<String>> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let mut file = File::open(path)?;
    let cut = file.metadata()?.len() > TAIL_BYTES;
    if cut {
        file.seek(SeekFrom::End(-(TAIL_BYTES as i64)))?;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let mut lines = read_lines(&decode_text(&bytes));
    if cut && !lines.is_empty() {
        lines.remove(0);
    }
    Ok(lines)
}

/// `StreamReader.ReadLine` until the end: CR, LF or CRLF end a line; no empty line after the last end.
fn read_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text.replace("\r\n", "\n").split(['\n', '\r']).map(String::from).collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::store::tests::TempDir;

    fn write_lines(path: &Path, lines: &[&str]) {
        fs::write(path, lines.iter().map(|l| format!("{l}\r\n")).collect::<String>()).unwrap();
    }

    #[test]
    fn a_missing_folder_reads_as_empty() {
        let root = TempDir::new("gpg");
        let reader = GpgLogReader::new(root.0.join("does-not-exist"));
        assert!(!reader.logs_folder_exists());
        assert!(reader.read_recent_serial_lines(400).is_empty());
        assert!(reader.list_minidump_names(10, |_| 0).is_empty());
    }

    #[test]
    fn reads_the_live_file_tail() {
        let root = TempDir::new("gpg");
        let logs = root.0.join("Logs");
        fs::create_dir_all(&logs).unwrap();
        let lines: Vec<String> = (1..=50).map(|i| format!("line {i}")).collect();
        write_lines(&logs.join("AndroidSerial.log"), &lines.iter().map(String::as_str).collect::<Vec<_>>());

        let read = GpgLogReader::new(&logs).read_recent_serial_lines(10);

        assert_eq!(read.len(), 10);
        assert_eq!(read.first().unwrap(), "line 41");
        assert_eq!(read.last().unwrap(), "line 50");
    }

    #[test]
    fn a_short_live_file_gets_the_newest_backup_in_front() {
        let root = TempDir::new("gpg");
        let logs = root.0.join("Logs");
        fs::create_dir_all(&logs).unwrap();
        write_lines(&logs.join("AndroidSerial-bkup-20260830-0001.log"), &["old rotation A", "old rotation B"]);
        // Newest backup written last so its timestamp wins.
        std::thread::sleep(std::time::Duration::from_millis(30));
        write_lines(&logs.join("AndroidSerial-bkup-20260830-0002.log"), &["new rotation A", "new rotation B"]);
        write_lines(&logs.join("AndroidSerial.log"), &["fresh 1"]);

        let read = GpgLogReader::new(&logs).read_recent_serial_lines(10);

        assert_eq!(read, ["new rotation A", "new rotation B", "fresh 1"]);
    }

    #[test]
    fn minidump_names_come_from_the_sibling_crash_reporting_folder() {
        let root = TempDir::new("gpg");
        let logs = root.0.join("Logs");
        let crash_dir = root.0.join("CrashReporting");
        fs::create_dir_all(&logs).unwrap();
        fs::create_dir_all(&crash_dir).unwrap();
        fs::write(crash_dir.join("dump-1.dmp"), [0u8; 2048]).unwrap();

        let names = GpgLogReader::new(&logs).list_minidump_names(10, |_| 0);

        assert_eq!(names.len(), 1);
        assert!(names[0].starts_with("dump-1.dmp (2 KB"), "{names:?}");
    }

    #[test]
    fn lines_end_at_cr_lf_or_crlf() {
        assert_eq!(read_lines("a\r\nb\rc\n\nd"), ["a", "b", "c", "", "d"]);
        assert_eq!(read_lines("a\n"), ["a"]);
        assert!(read_lines("").is_empty());
    }
}
