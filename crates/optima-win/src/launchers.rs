//! Optima.Platform.Windows.Launchers: the four ways to start the game, tried in order.

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::sync::Arc;

use optima_core::abstractions::{GameDetector, GameLauncher};
use optima_core::detection::RulesProvider;
use optima_core::error::Result;
use optima_core::models::InstalledGame;
use tracing::warn;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

use crate::native::{pcwstr, wide};

/// `Process.Start` with UseShellExecute: ShellExecute on a thread of its own in a single-threaded
/// apartment, as .NET does, since shell extensions and protocol handlers expect one.
pub fn shell_execute(file: &str, parameters: Option<&str>) -> std::result::Result<(), String> {
    let (file, parameters) = (wide(file), parameters.map(wide));
    std::thread::spawn(move || {
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        let p = parameters.as_deref().map_or(PCWSTR::null(), pcwstr);
        let code = unsafe { ShellExecuteW(None, w!("open"), pcwstr(&file), p, PCWSTR::null(), SW_SHOWNORMAL) }.0 as isize;
        if initialized {
            unsafe { CoUninitialize() };
        }
        // Above 32 is success; below is an error code of ShellExecute's own.
        if code > 32 { Ok(()) } else { Err(format!("ShellExecute failed with code {code}")) }
    })
    .join()
    .unwrap_or_else(|_| Err("ShellExecute panicked".into()))
}

/// Strategy 1: ShellExecute the googleplaygames:// launch URI so Windows routes it through the
/// registered protocol handler, the same path the official Start-menu shortcut takes.
#[derive(Default)]
pub struct ProtocolUriLauncher;

impl GameLauncher for ProtocolUriLauncher {
    fn name(&self) -> &str {
        "Protocol URI"
    }
    fn order(&self) -> i32 {
        10
    }
    fn can_launch(&self, game: &InstalledGame) -> Result<bool> {
        Ok(!game.launch_uri.trim().is_empty())
    }
    fn launch(&self, game: &InstalledGame) -> Result<bool> {
        Ok(shell_execute(&game.launch_uri, None).inspect_err(|e| warn!(uri = game.launch_uri, error = e, "Protocol URI launch failed")).is_ok())
    }
}

/// Strategy 2: Bootstrapper.exe directly, with the launch URI as its argument.
pub struct BootstrapperExeLauncher {
    detector: Arc<dyn GameDetector>,
}

impl BootstrapperExeLauncher {
    pub fn new(detector: Arc<dyn GameDetector>) -> Self {
        Self { detector }
    }
}

impl GameLauncher for BootstrapperExeLauncher {
    fn name(&self) -> &str {
        "Bootstrapper executable"
    }
    fn order(&self) -> i32 {
        20
    }
    fn can_launch(&self, game: &InstalledGame) -> Result<bool> {
        if game.launch_uri.trim().is_empty() {
            return Ok(false);
        }
        Ok(self.detector.detect_platform()?.is_some_and(|p| !p.bootstrapper_path.is_empty()))
    }
    fn launch(&self, game: &InstalledGame) -> Result<bool> {
        let Some(platform) = self.detector.detect_platform()?.filter(|p| !p.bootstrapper_path.is_empty()) else { return Ok(false) };
        let mut command = std::process::Command::new(&platform.bootstrapper_path);
        command.raw_arg(format!("\"{}\"", game.launch_uri));
        if !platform.install_directory.is_empty() {
            command.current_dir(&platform.install_directory);
        }
        Ok(command.spawn().inspect_err(|e| warn!(error = %e, "Bootstrapper launch failed")).is_ok())
    }
}

/// Strategy 3: ShellExecute the game's own Start-menu or desktop shortcut.
#[derive(Default)]
pub struct ShortcutLauncher;

impl GameLauncher for ShortcutLauncher {
    fn name(&self) -> &str {
        "Game shortcut"
    }
    fn order(&self) -> i32 {
        30
    }
    fn can_launch(&self, game: &InstalledGame) -> Result<bool> {
        Ok(!game.shortcut_path.trim().is_empty() && Path::new(&game.shortcut_path).is_file())
    }
    fn launch(&self, game: &InstalledGame) -> Result<bool> {
        Ok(shell_execute(&game.shortcut_path, None).inspect_err(|e| warn!(path = game.shortcut_path, error = e, "Shortcut launch failed")).is_ok())
    }
}

/// Strategy 4: a user-configured command line; "{uri}" and "{package}" are substituted.
pub struct CustomCommandLauncher {
    rules: RulesProvider,
}

impl CustomCommandLauncher {
    pub fn new(rules: RulesProvider) -> Self {
        Self { rules }
    }
}

/// `Replace(old, new, StringComparison.OrdinalIgnoreCase)` for an ASCII placeholder.
fn replace_ignore_case(text: &str, placeholder: &str, value: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = lower[at..].find(placeholder) {
        out.push_str(&text[at..at + found]);
        out.push_str(value);
        at += found + placeholder.len();
    }
    out.push_str(&text[at..]);
    out
}

/// The program and its arguments, quoted or not. Unquoted, the program's path may hold spaces
/// itself ("C:\Program Files\..."): the longest leading part that is a file on disk is the program.
pub fn split_command(command: &str) -> (String, String) {
    let trimmed = command.trim();
    if let Some(rest) = trimmed.strip_prefix('"')
        && let Some(end) = rest.find('"')
        && end > 0
    {
        return (rest[..end].to_string(), rest[end + 1..].trim_start().to_string());
    }
    let mut end = trimmed.len();
    while end > 0 {
        if Path::new(&trimmed[..end]).is_file() {
            return (trimmed[..end].to_string(), trimmed[end..].trim_start().to_string());
        }
        match trimmed[..end].rfind(' ') {
            Some(space) => end = space,
            None => break,
        }
    }
    match trimmed.find(' ') {
        Some(space) => (trimmed[..space].to_string(), trimmed[space + 1..].to_string()),
        None => (trimmed.to_string(), String::new()),
    }
}

impl GameLauncher for CustomCommandLauncher {
    fn name(&self) -> &str {
        "Custom command"
    }
    fn order(&self) -> i32 {
        40
    }
    fn can_launch(&self, _game: &InstalledGame) -> Result<bool> {
        Ok((self.rules)()?.custom_launch_command.is_some_and(|c| !c.trim().is_empty()))
    }
    fn launch(&self, game: &InstalledGame) -> Result<bool> {
        let Some(command) = (self.rules)()?.custom_launch_command.filter(|c| !c.trim().is_empty()) else { return Ok(false) };
        let command = replace_ignore_case(&replace_ignore_case(&command, "{uri}", &game.launch_uri), "{package}", &game.package_id);
        let (exe, args) = split_command(&command);
        let parameters = (!args.is_empty()).then_some(args.as_str());
        Ok(shell_execute(&exe, parameters).inspect_err(|e| warn!(command, error = e, "Custom launch command failed")).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_command_handles_quoting_variants() {
        let cases = [
            (r#""C:\Program Files\x.exe" --flag"#, r"C:\Program Files\x.exe", "--flag"),
            (r"C:\x.exe --flag value", r"C:\x.exe", "--flag value"),
            (r"C:\x.exe", r"C:\x.exe", ""),
            (r#""C:\x.exe""#, r"C:\x.exe", ""),
        ];
        for (command, exe, args) in cases {
            assert_eq!(split_command(command), (exe.to_string(), args.to_string()));
        }
    }

    #[test]
    fn split_command_finds_an_unquoted_program_whose_path_has_spaces() {
        let folder = std::env::temp_dir().join(format!("optima launcher {}-{}", std::process::id(), optima_core::json::unix_ticks_now()));
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join("my tool.exe");
        std::fs::write(&program, "").unwrap();
        let program = program.to_str().unwrap().to_string();
        let split = split_command(&format!("{program} --uri x y"));
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(split, (program, "--uri x y".to_string()));
    }

    #[test]
    fn placeholders_are_replaced_in_any_case() {
        assert_eq!(replace_ignore_case("run {URI} --p {Package} {uri}", "{uri}", "gpg://x"), "run gpg://x --p {Package} gpg://x");
    }
}
