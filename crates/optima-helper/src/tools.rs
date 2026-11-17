//! The Windows tools the helper runs (pnputil, bcdedit, dism): CommandExecutor.RunProcessAsync.

use std::io::{self, Read};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::Globalization::{CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Every tool gets a limit: the helper answers one request at a time and would not even see the app
/// closing behind a tool that never returns.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// `Environment.SystemDirectory`.
pub fn system_dir() -> PathBuf {
    let mut buffer = [0u16; 260];
    // SAFETY: writes at most the buffer's length.
    let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    PathBuf::from(String::from_utf16_lossy(&buffer[..len.min(buffer.len())]))
}

/// A console tool's output, in the console's OEM code page as .NET read it (a German pnputil writes
/// its umlauts there, not in UTF-8).
pub fn decode_oem(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    // SAFETY: a size query, then a buffer of that size.
    unsafe {
        let len = MultiByteToWideChar(CP_OEMCP, flags, bytes, None);
        let mut wide = vec![0u16; len.max(0) as usize];
        let written = MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut wide));
        String::from_utf16_lossy(&wide[..written.max(0) as usize])
    }
}

/// The first 400 characters, trimmed, for a log line or an error.
pub fn truncate(text: &str) -> String {
    match text.char_indices().nth(400) {
        None => text.trim().to_string(),
        Some((at, _)) => format!("{}…", text[..at].trim()),
    }
}

enum Chunk {
    Line(String),
    Done(Vec<u8>),
}

/// Runs `file` from System32 with `arguments` passed exactly as written, no window, and returns its
/// exit code with stdout then stderr. Always the System32 copy: a bare name is looked up in the
/// helper's own folder first, which is the user's, and a file dropped there under a tool's name would
/// run with administrator rights. `on_line` hears each output line as it comes, split on `\r` too,
/// because dism redraws its progress on one line. After `timeout` the tool's process tree is killed
/// and the answer is a synthetic failure (-1).
pub fn run(file: &str, arguments: &str, timeout: Duration, mut on_line: Option<&mut dyn FnMut(&str)>) -> io::Result<(i32, String)> {
    let mut child = Command::new(system_dir().join(file))
        .raw_arg(arguments)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + timeout;

    // Both streams are read at once: a tool that fills the error pipe while only its output is
    // being read never exits.
    let mut stderr = child.stderr.take().expect("piped");
    let errors = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        bytes
    });
    let mut stdout = child.stdout.take().expect("piped");
    let streaming = on_line.is_some();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut all, mut line, mut buffer) = (Vec::new(), Vec::new(), [0u8; 512]);
        while let Ok(n) = stdout.read(&mut buffer) {
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buffer[..n]);
            if !streaming {
                continue;
            }
            for &b in &buffer[..n] {
                // CR and LF are never part of a multi-byte character in an OEM code page.
                if b == b'\r' || b == b'\n' {
                    if !line.is_empty() {
                        let _ = tx.send(Chunk::Line(decode_oem(&std::mem::take(&mut line))));
                    }
                } else {
                    line.push(b);
                }
            }
        }
        if !line.is_empty() {
            let _ = tx.send(Chunk::Line(decode_oem(&line)));
        }
        let _ = tx.send(Chunk::Done(all));
    });

    let mut lines: Vec<String> = Vec::new();
    let output = loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Chunk::Line(text)) => {
                if let Some(f) = on_line.as_mut() {
                    f(&text);
                }
                lines.push(text);
            }
            // Streamed output comes back as its lines, as 0.8.8 rebuilt it.
            Ok(Chunk::Done(all)) => {
                break if streaming { lines.join("\r\n") } else { decode_oem(&all) };
            }
            Err(_) => return Ok(kill_tree(&mut child, file, timeout)),
        }
    };
    let code = loop {
        if let Some(status) = child.try_wait()? {
            break status.code().unwrap_or(-1);
        }
        if Instant::now() >= deadline {
            return Ok(kill_tree(&mut child, file, timeout));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let errors = errors.join().unwrap_or_default();
    Ok((code, output + &decode_oem(&errors)))
}

fn kill_tree(child: &mut std::process::Child, file: &str, timeout: Duration) -> (i32, String) {
    // Already gone or access denied: either way there is nothing more to do.
    let _ = Command::new(system_dir().join("taskkill.exe"))
        .args(["/T", "/F", "/PID", &child.id().to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    (-1, format!("{file} was killed after {:.0} min with no result.", timeout.as_secs_f64() / 60.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_cut_at_400_characters() {
        assert_eq!(truncate("  short \r\n"), "short");
        let long = "é".repeat(500);
        let cut = truncate(&long);
        assert_eq!(cut.chars().count(), 401);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn oem_text_decodes() {
        assert_eq!(decode_oem(b"Published Name: oem12.inf\r\n"), "Published Name: oem12.inf\r\n");
        assert_eq!(decode_oem(b""), "");
    }

    // Read-only: `where` answers and changes nothing. Checks the System32 lookup, the exit code and
    // the line streaming.
    #[test]
    fn a_system32_tool_runs_hidden_and_its_lines_stream() {
        assert!(system_dir().join("pnputil.exe").is_file());
        let mut seen = Vec::new();
        let (code, output) = run("where.exe", "where.exe", Duration::from_secs(30), Some(&mut |l: &str| seen.push(l.to_string()))).unwrap();
        assert_eq!(code, 0, "{output}");
        assert!(seen.iter().any(|l| l.to_ascii_lowercase().ends_with(r"\where.exe")), "{seen:?}");
        let (code, _) = run("where.exe", "optima-no-such-tool-xyz", Duration::from_secs(30), None).unwrap();
        assert_eq!(code, 1);
    }

    #[test]
    fn a_tool_past_its_time_is_killed() {
        let (code, output) = run("ping.exe", "-n 30 127.0.0.1", Duration::from_millis(300), None).unwrap();
        assert_eq!(code, -1);
        assert_eq!(output, "ping.exe was killed after 0 min with no result.");
    }
}
