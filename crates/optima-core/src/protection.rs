//! Optima.Core.Protection (ShieldLoader.cs): everything the app knows about protected play: where
//! the module is, when to start it and what it last said. The checks themselves are in Optima
//! Shield, a separate program that signs its own reports and sends them to OptimaBot itself, so
//! nothing here can speak for it; what is read back only feeds the player's own screen.
//!
//! Protected play is not a setting. A linked PC runs the module in every session, and unlinking is
//! what turns it off.
//!
//! shield-link.json and shield-status.json are System.Text.Json web defaults: compact camelCase,
//! property names in any case and numbers also as strings on reading, `botUrl` left out when none.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};
use tracing::{debug, error, warn};

use crate::abstractions::{ElevationBroker, ElevationStartFailure, Handler};
use crate::error::{Cancel, Error, Result};
use crate::ipc::{IpcCommand, IpcRequest};
use crate::json;

pub const EXE_NAME: &str = "Optima.Shield.exe";

/// What the player is told when the module is gone during a session and starting it again did not help.
pub const NOT_RUNNING: &str = "Optima Shield is not running.";

/// The version of the "what protected play does" text this build shows before linking.
pub const DISCLOSURE_VERSION: i32 = 1;

const TICKS_PER_SECOND: i64 = 10_000_000;
/// The module writes its status with every report, about every ten seconds. Three missed and it is gone.
const STALE: i64 = 45 * TICKS_PER_SECOND;
/// How long a freshly started module is given before its silence means anything.
const SETTLE: i64 = 20 * TICKS_PER_SECOND;
/// How often `watch` looks at the module.
pub const WATCH_INTERVAL: Duration = Duration::from_secs(5);

/// What protected play is doing on this PC right now, as far as the app can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShieldPresence {
    /// This build of Optima was made without the protection module.
    NoModule,
    /// This build came with the module and the file is gone, which is what security software does to it.
    Removed,
    /// The player has not read what this version of protected play does. The module is not started until they have.
    NeedsDisclosure,
    /// This PC is not linked, so the module has nothing to report and is not started.
    NotLinked,
    /// The module is not running.
    Stopped,
    /// The module ran, or is running, and its reports are not being taken. The message says why.
    Unprotected,
    /// The module is running and OptimaBot is taking its reports.
    Protected,
}

/// `elevated`: whether the module has administrator rights, which is what full coverage needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShieldState {
    pub kind: ShieldPresence,
    pub elevated: bool,
    pub message: String,
}

impl ShieldState {
    pub fn new(kind: ShieldPresence, elevated: bool, message: &str) -> Self {
        Self { kind, elevated, message: message.into() }
    }
}

/// Starts a program with arguments. With wait it returns what the program wrote once it has exited;
/// without, it returns at once. None when it could not be started.
pub type RunProgram = Box<dyn Fn(&Path, &str, bool) -> Option<String> + Send + Sync>;

#[derive(Default)]
struct Watch {
    declined: bool,
    relaunched: bool,
    /// Unix ticks.
    started_at: i64,
    told: Option<ShieldState>,
}

pub struct ShieldLoader {
    elevation: Arc<dyn ElevationBroker>,
    exe_path: PathBuf,
    link_path: PathBuf,
    status_path: PathBuf,
    run: RunProgram,
    is_administrator: Box<dyn Fn() -> bool + Send + Sync>,
    /// Unix ticks.
    now: Box<dyn Fn() -> i64 + Send + Sync>,
    bundled: bool,
    /// One start or check at a time; a check that finds it taken is skipped.
    gate: Mutex<Watch>,
    session_mode: Mutex<Option<String>>,
    changed: Mutex<Vec<Handler<ShieldState>>>,
}

impl ShieldLoader {
    /// `app_directory`: where Optima.exe is; the module is the file beside it and no other.
    /// `data_directory`: %LOCALAPPDATA%\Optima. `is_administrator`: whether this Windows account can
    /// approve an administrator prompt itself. `now`: unix ticks. `bundled`: whether this build was
    /// made with the module, which tells a build without one from an install that lost it.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        elevation: Arc<dyn ElevationBroker>,
        app_directory: &Path,
        data_directory: &Path,
        run: RunProgram,
        is_administrator: Box<dyn Fn() -> bool + Send + Sync>,
        now: Box<dyn Fn() -> i64 + Send + Sync>,
        bundled: bool,
    ) -> Self {
        Self {
            elevation,
            exe_path: app_directory.join(EXE_NAME),
            link_path: data_directory.join("shield-link.json"),
            status_path: data_directory.join("shield-status.json"),
            run,
            is_administrator,
            now,
            bundled,
            gate: Mutex::default(),
            session_mode: Mutex::default(),
            changed: Mutex::default(),
        }
    }

    /// Called when what `read` returns has changed during a session.
    pub fn add_changed_handler(&self, handler: Handler<ShieldState>) {
        self.changed.lock().unwrap().push(handler);
    }

    pub fn installed(&self) -> bool {
        self.exe_path.is_file()
    }

    pub fn linked(&self) -> bool {
        self.link_path.is_file()
    }

    /// Whether this PC is linked and its player last read an older "what protected play does" than
    /// this build shows. The module is not started until `accept_disclosure` was called.
    pub fn needs_disclosure(&self) -> bool {
        self.read_link().is_some_and(|l| l.disclosure_version < DISCLOSURE_VERSION)
    }

    /// Records that the player has read the current text. The link itself is unchanged.
    pub fn accept_disclosure(&self) -> io::Result<()> {
        match self.read_link() {
            Some(link) if link.account_id > 0 => {
                fs::write(&self.link_path, json::to_compact(&LinkFile { disclosure_version: DISCLOSURE_VERSION, ..link }))
            }
            _ => Ok(()),
        }
    }

    fn read_link(&self) -> Option<LinkFile> {
        let o = read_object(&self.link_path)?;
        Some(LinkFile {
            account_id: number(&o, "accountId").ok()?,
            disclosure_version: i32::try_from(number(&o, "disclosureVersion").ok()?).ok()?,
            bot_url: text(&o, "botUrl").ok()?,
        })
    }

    /// Starts the module for a session: with administrator rights when they can be had without
    /// asking anyone who did not just press PLAY, otherwise without them (the session then runs with
    /// reduced coverage and its record says so). Fails only when cancelled.
    /// `mode`: "play" for a launch from Optima, "watch" for a game Optima found running.
    /// `allow_prompt`: true only for PLAY, where the one administrator prompt belongs.
    pub fn start(&self, mode: &str, allow_prompt: bool, cancel: &Cancel) -> Result<()> {
        let mut watch = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        cancel.check()?;
        if !self.installed() {
            if self.bundled && self.linked() {
                error!("Optima Shield is missing from {}", self.exe_path.display());
            }
            return Ok(());
        }
        if !self.linked() || self.needs_disclosure() {
            return Ok(());
        }

        *self.session_mode.lock().unwrap() = Some(mode.to_string());
        watch.relaunched = false;
        watch.started_at = (self.now)();
        watch.told = None;
        match self.launch(&mut watch, mode, allow_prompt, cancel) {
            // Counted from here and not from before the prompt: a player who took a while to answer
            // it has not made the module late.
            Ok(()) => watch.started_at = (self.now)(),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => warn!(error = %e, "Protected play could not be started"),
        }
        Ok(())
    }

    fn launch(&self, watch: &mut Watch, mode: &str, allow_prompt: bool, cancel: &Cancel) -> Result<()> {
        let now = self.read();
        if now.kind == ShieldPresence::Protected && now.elevated {
            return Ok(());
        }

        if self.elevated(watch, allow_prompt, cancel)? {
            let answer = self.elevation.send(IpcRequest::new(IpcCommand::LaunchShield).arg("mode", mode), cancel)?;
            if answer.success {
                return Ok(());
            }
            warn!("The helper did not start Optima Shield: {}", answer.error);
        }

        // Without the rights. An instance that is already running stays, and this one exits at once.
        if (self.run)(&self.exe_path, &format!("mode={mode}"), false).is_none() {
            warn!("Optima Shield could not be started from {}", self.exe_path.display());
        }
        Ok(())
    }

    /// Whether the elevated helper is there to start the module, asking for it only when allowed.
    fn elevated(&self, watch: &mut Watch, allow_prompt: bool, cancel: &Cancel) -> Result<bool> {
        if self.elevation.is_connected() {
            return Ok(true);
        }
        // A prompt that asks for another account's password is not put to anyone, and a No is not asked twice.
        if !allow_prompt || watch.declined || !(self.is_administrator)() {
            return Ok(false);
        }
        let started = self.elevation.ensure_started(cancel)?;
        watch.declined |= !started && self.elevation.last_start_failure() == ElevationStartFailure::Declined;
        Ok(started)
    }

    /// The session is over. The module is left to end by itself; it is only no longer restarted.
    pub fn session_ended(&self) {
        *self.session_mode.lock().unwrap() = None;
    }

    /// Calls `check` every `WATCH_INTERVAL` until `cancel` is set (the C# timer). Blocks: give it a thread.
    pub fn watch(&self, cancel: &Cancel) {
        while cancel.sleep(WATCH_INTERVAL) {
            self.check();
        }
    }

    /// Looks at the module once: tells the handlers when its state changed, and starts it again, once
    /// per session and never with a prompt, when it went silent while the session was running.
    pub fn check(&self) {
        let mut watch = match self.gate.try_lock() {
            Ok(w) => w,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        match self.check_once(&mut watch) {
            Ok(Some(state)) => {
                drop(watch);
                for h in self.changed.lock().unwrap().iter() {
                    h(&state);
                }
            }
            Ok(None) => {}
            Err(e) => debug!(error = %e, "Checking Optima Shield failed"),
        }
    }

    /// The state to tell, when it changed.
    fn check_once(&self, watch: &mut Watch) -> Result<Option<ShieldState>> {
        let Some(mode) = self.session_mode.lock().unwrap().clone() else { return Ok(None) };
        // Measured without a sign, so a clock that was set back does not switch the watch off.
        if (self.now)().saturating_sub(watch.started_at).saturating_abs() < SETTLE {
            return Ok(None);
        }

        let mut state = self.read();
        // A reason the module wrote before this session began belongs to an earlier run of it.
        if state.kind == ShieldPresence::Unprotected
            && let Some(file) = self.read_status()
            && file.updated_unix.saturating_mul(TICKS_PER_SECOND) < watch.started_at - 2 * TICKS_PER_SECOND
        {
            state = ShieldState::new(ShieldPresence::Stopped, false, "");
        }

        if state.kind == ShieldPresence::Stopped && !watch.relaunched {
            watch.relaunched = true;
            warn!("Optima Shield went silent during a session; starting it once more");
            self.launch(watch, &mode, false, &Cancel::new())?;
            // The second start gets the same time to settle as the first.
            watch.started_at = (self.now)();
            return Ok(None);
        }
        if state.kind == ShieldPresence::Stopped {
            // Started twice and still not there: the player is told, once, like any other reason.
            state = ShieldState::new(ShieldPresence::Unprotected, false, NOT_RUNNING);
        }

        if watch.told.as_ref() == Some(&state) {
            return Ok(None);
        }
        watch.told = Some(state.clone());
        Ok(Some(state))
    }

    /// What the module last wrote, read for what it says and for how old it is.
    pub fn read(&self) -> ShieldState {
        if !self.installed() {
            let kind = if self.bundled { ShieldPresence::Removed } else { ShieldPresence::NoModule };
            return ShieldState::new(kind, false, "");
        }
        if !self.linked() {
            return ShieldState::new(ShieldPresence::NotLinked, false, "");
        }
        if self.needs_disclosure() {
            return ShieldState::new(ShieldPresence::NeedsDisclosure, false, "");
        }

        match self.read_status() {
            Some(s) if s.state.as_deref() == Some("unprotected") => {
                ShieldState::new(ShieldPresence::Unprotected, s.elevated, s.message.as_deref().unwrap_or(""))
            }
            // Without a sign: a status from "the future" after the clock was set back is as stale as an old one.
            Some(s) if s.state.as_deref() == Some("protected") && s.age((self.now)()).is_some_and(|age| age <= STALE) => {
                ShieldState::new(ShieldPresence::Protected, s.elevated, "")
            }
            _ => ShieldState::new(ShieldPresence::Stopped, false, ""),
        }
    }

    /// Not there, being written this instant, or not what the module writes: none.
    fn read_status(&self) -> Option<StatusFile> {
        let o = read_object(&self.status_path)?;
        Some(StatusFile {
            state: text(&o, "state").ok()?,
            message: text(&o, "message").ok()?,
            elevated: match field(&o, "elevated") {
                None => false,
                Some(v) => v.as_bool()?,
            },
            updated_unix: number(&o, "updatedUnix").ok()?,
        })
    }

    /// This PC's protected play key, public half, as the module prints it. Linking sends it to the
    /// bot. None when there is no module or it could not say.
    pub fn public_key(&self) -> Option<String> {
        if !self.installed() {
            return None;
        }
        (self.run)(&self.exe_path, "--print-public-key", true).filter(|k| !k.is_empty()).map(|k| k.trim().to_string())
    }

    /// Writes what the module needs to run: the linked account and the version of the disclosure the
    /// player read before linking. Called after a link that enrolled this PC. `bot_url`: the bot the
    /// link was made with; only a development module reads it.
    pub fn write_link(&self, account_id: i64, bot_url: Option<&str>) -> io::Result<()> {
        if let Some(dir) = self.link_path.parent() {
            fs::create_dir_all(dir)?;
        }
        let link = LinkFile { account_id, disclosure_version: DISCLOSURE_VERSION, bot_url: bot_url.map(String::from) };
        fs::write(&self.link_path, json::to_compact(&link))
    }

    /// Removes the link file. The module starts nothing without it.
    pub fn remove_link(&self) {
        if let Err(e) = fs::remove_file(&self.link_path)
            && e.kind() != io::ErrorKind::NotFound
        {
            warn!(error = %e, "Could not remove {}", self.link_path.display());
        }
    }

    /// Asks the running module to send its final report and exit, and waits a few seconds for that.
    pub fn stop(&self) {
        self.session_ended();
        if self.installed() {
            (self.run)(&self.exe_path, "--stop", true);
        }
    }
}

struct StatusFile {
    state: Option<String>,
    message: Option<String>,
    elevated: bool,
    updated_unix: i64,
}

impl StatusFile {
    /// How far from `now` (unix ticks) the status was written, either way; none past any real date.
    fn age(&self, now: i64) -> Option<i64> {
        Some(now.checked_sub(self.updated_unix.checked_mul(TICKS_PER_SECOND)?)?.saturating_abs())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LinkFile {
    account_id: i64,
    disclosure_version: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    bot_url: Option<String>,
}

/// The document as an object; none when it is missing, not JSON, or `null`. A UTF-8 BOM is skipped,
/// comments and trailing commas are not allowed (the web defaults).
fn read_object(path: &Path) -> Option<Map<String, Value>> {
    let bytes = fs::read(path).ok()?;
    match serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).ok()? {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

/// A property by name in any case.
fn field<'a>(o: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}

/// A string property: missing or null is none, anything else not a string is an error.
fn text(o: &Map<String, Value>, name: &str) -> std::result::Result<Option<String>, ()> {
    match field(o, name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(()),
    }
}

/// A whole-number property, also written as a string; missing is 0, null or a fraction is an error.
fn number(o: &Map<String, Value>, name: &str) -> std::result::Result<i64, ()> {
    match field(o, name) {
        None => Ok(0),
        Some(Value::Number(n)) => n.as_i64().ok_or(()),
        Some(Value::String(s)) => s.parse().map_err(|_| ()),
        Some(_) => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};

    use super::*;
    use crate::configuration::store::tests::TempDir;
    use crate::ipc::{IpcEvent, IpcResponse};

    /// Launch/Fakes.cs FakeElevationBroker.
    #[derive(Default)]
    struct FakeHelper {
        is_connected: AtomicBool,
        last_start_failure: Mutex<ElevationStartFailure>,
        /// How often the helper was asked to start, each of which is an administrator prompt.
        prompts: AtomicU32,
        /// The prompt is answered with Yes: the helper is there afterwards.
        connect_on_prompt: AtomicBool,
        /// The helper is there and refuses what it is asked.
        refuse: AtomicBool,
        sent: Mutex<Vec<IpcRequest>>,
    }

    impl ElevationBroker for FakeHelper {
        fn is_connected(&self) -> bool {
            self.is_connected.load(Ordering::SeqCst)
        }
        fn last_start_failure(&self) -> ElevationStartFailure {
            *self.last_start_failure.lock().unwrap()
        }
        fn current_process_is_elevated(&self) -> bool {
            false
        }
        fn ensure_started(&self, _: &Cancel) -> Result<bool> {
            self.prompts.fetch_add(1, Ordering::SeqCst);
            if self.connect_on_prompt.load(Ordering::SeqCst) {
                self.is_connected.store(true, Ordering::SeqCst);
            }
            Ok(self.is_connected())
        }
        fn send(&self, request: IpcRequest, _: &Cancel) -> Result<IpcResponse> {
            self.sent.lock().unwrap().push(request);
            Ok(IpcResponse { success: self.is_connected() && !self.refuse.load(Ordering::SeqCst), ..Default::default() })
        }
        fn add_event_handler(&self, _: Handler<IpcEvent>) {}
    }

    // 2026-10-08 18:00 UTC.
    const T0: i64 = 1_791_482_400 * TICKS_PER_SECOND;

    struct Fixture {
        root: TempDir,
        helper: Arc<FakeHelper>,
        started: Arc<Mutex<Vec<String>>>,
        administrator: Arc<AtomicBool>,
        now: Arc<AtomicI64>,
    }

    impl Fixture {
        fn new() -> Self {
            let root = TempDir::new("shield-loader");
            fs::create_dir_all(root.0.join("app")).unwrap();
            fs::create_dir_all(root.0.join("data")).unwrap();
            Self {
                root,
                helper: Arc::default(),
                started: Arc::default(),
                administrator: Arc::new(AtomicBool::new(true)),
                now: Arc::new(AtomicI64::new(T0)),
            }
        }

        fn data(&self, name: &str) -> PathBuf {
            self.root.0.join("data").join(name)
        }

        fn loader_with(&self, installed: bool, linked: bool, bundled: bool) -> ShieldLoader {
            let app = self.root.0.join("app");
            if installed {
                fs::write(app.join(EXE_NAME), "module").unwrap();
            }
            let started = self.started.clone();
            let run: RunProgram = Box::new(move |exe, arguments, _wait| {
                started.lock().unwrap().push(format!("{} {arguments}", exe.file_name().unwrap().to_string_lossy()));
                Some(if arguments == "--print-public-key" { "PUBLICKEY".into() } else { String::new() })
            });
            let (administrator, now) = (self.administrator.clone(), self.now.clone());
            let loader = ShieldLoader::new(
                self.helper.clone(),
                &app,
                &self.root.0.join("data"),
                run,
                Box::new(move || administrator.load(Ordering::SeqCst)),
                Box::new(move || now.load(Ordering::SeqCst)),
                bundled,
            );
            if linked {
                loader.write_link(246001782, None).unwrap();
            }
            loader
        }

        fn loader(&self) -> ShieldLoader {
            self.loader_with(true, true, false)
        }

        fn status(&self, state: &str, elevated: bool, message: &str, seconds_old: i64) {
            let updated = self.now.load(Ordering::SeqCst) / TICKS_PER_SECOND - seconds_old;
            fs::write(
                self.data("shield-status.json"),
                format!(r#"{{"state":"{state}","message":"{message}","elevated":{elevated},"mode":"play","pid":1,"updatedUnix":{updated}}}"#),
            )
            .unwrap();
        }

        fn advance(&self, seconds: i64) {
            self.now.fetch_add(seconds * TICKS_PER_SECOND, Ordering::SeqCst);
        }

        fn started(&self) -> Vec<String> {
            self.started.lock().unwrap().clone()
        }

        fn prompts(&self) -> u32 {
            self.helper.prompts.load(Ordering::SeqCst)
        }

        fn launches(&self) -> Vec<String> {
            let sent = self.helper.sent.lock().unwrap();
            sent.iter().filter(|r| r.command == IpcCommand::LaunchShield).map(|r| r.args["mode"].clone()).collect()
        }
    }

    fn told(loader: &ShieldLoader) -> Arc<Mutex<Vec<ShieldState>>> {
        let told = Arc::new(Mutex::new(Vec::new()));
        let t = told.clone();
        loader.add_changed_handler(Box::new(move |s| t.lock().unwrap().push(s.clone())));
        told
    }

    fn play(loader: &ShieldLoader, allow_prompt: bool) {
        loader.start("play", allow_prompt, &Cancel::new()).unwrap();
    }

    #[test]
    fn a_build_without_the_module_starts_nothing_and_says_so() {
        let f = Fixture::new();
        let loader = f.loader_with(false, true, false);

        play(&loader, true);

        assert!(f.started().is_empty());
        assert_eq!(f.prompts(), 0);
        assert_eq!(loader.read().kind, ShieldPresence::NoModule);
    }

    #[test]
    fn an_official_build_that_lost_the_module_says_it_was_removed() {
        let f = Fixture::new();
        let loader = f.loader_with(false, true, true);

        play(&loader, true);

        assert!(f.started().is_empty());
        assert_eq!(loader.read().kind, ShieldPresence::Removed);
    }

    // The disclosure gate: the module does not start on a PC whose player has not read the current text.

    #[test]
    fn a_link_from_before_the_current_text_starts_nothing_until_it_was_read() {
        let f = Fixture::new();
        f.helper.is_connected.store(true, Ordering::SeqCst);
        let loader = f.loader_with(true, false, false);
        fs::write(
            f.data("shield-link.json"),
            format!(r#"{{"accountId":246001782,"disclosureVersion":{},"botUrl":"http://127.0.0.1:5099"}}"#, DISCLOSURE_VERSION - 1),
        )
        .unwrap();

        assert!(loader.needs_disclosure());
        play(&loader, true);

        assert!(f.started().is_empty());
        assert!(f.helper.sent.lock().unwrap().is_empty());
        assert_eq!(f.prompts(), 0);
        assert_eq!(loader.read().kind, ShieldPresence::NeedsDisclosure);

        loader.accept_disclosure().unwrap();

        assert!(!loader.needs_disclosure());
        play(&loader, true);
        assert_eq!(f.launches(), ["play"]);
        // Reading it changed nothing else about the link.
        let json = fs::read_to_string(f.data("shield-link.json")).unwrap();
        assert!(json.contains("\"accountId\":246001782"));
        assert!(json.contains("\"botUrl\":\"http://127.0.0.1:5099\""));
    }

    #[test]
    fn a_pc_that_is_not_linked_has_nothing_to_read() {
        let f = Fixture::new();
        let loader = f.loader_with(true, false, false);

        assert!(!loader.needs_disclosure());
        loader.accept_disclosure().unwrap();

        assert!(!loader.linked());
    }

    #[test]
    fn a_pc_that_is_not_linked_is_never_prompted_and_nothing_starts() {
        let f = Fixture::new();
        let loader = f.loader_with(true, false, false);

        play(&loader, true);

        assert!(f.started().is_empty());
        assert_eq!(f.prompts(), 0);
        assert_eq!(loader.read().kind, ShieldPresence::NotLinked);
    }

    #[test]
    fn with_the_helper_up_the_module_is_started_through_it_with_only_a_mode() {
        let f = Fixture::new();
        f.helper.is_connected.store(true, Ordering::SeqCst);

        f.loader().start("watch", false, &Cancel::new()).unwrap();

        assert_eq!(f.launches(), ["watch"]);
        let sent = f.helper.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].args.keys().collect::<Vec<_>>(), ["mode"]);
        assert!(f.started().is_empty());
        assert_eq!(f.prompts(), 0);
    }

    #[test]
    fn a_background_start_never_prompts_and_runs_the_module_without_administrator_rights() {
        let f = Fixture::new();

        f.loader().start("watch", false, &Cancel::new()).unwrap();

        assert_eq!(f.prompts(), 0);
        assert_eq!(f.started(), ["Optima.Shield.exe mode=watch"]);
    }

    #[test]
    fn an_account_that_is_not_an_administrator_is_never_prompted() {
        let f = Fixture::new();
        f.administrator.store(false, Ordering::SeqCst);

        play(&f.loader(), true);

        assert_eq!(f.prompts(), 0);
        assert_eq!(f.started(), ["Optima.Shield.exe mode=play"]);
    }

    #[test]
    fn play_shares_the_one_prompt_and_an_accepted_one_starts_the_module_elevated() {
        let f = Fixture::new();
        f.helper.connect_on_prompt.store(true, Ordering::SeqCst);

        play(&f.loader(), true);

        assert_eq!(f.prompts(), 1);
        assert_eq!(f.launches(), ["play"]);
        assert!(f.started().is_empty());
    }

    #[test]
    fn a_declined_prompt_is_not_asked_again_and_the_module_runs_without_the_rights() {
        let f = Fixture::new();
        *f.helper.last_start_failure.lock().unwrap() = ElevationStartFailure::Declined;
        let loader = f.loader();

        play(&loader, true);
        play(&loader, true);

        assert_eq!(f.prompts(), 1);
        assert_eq!(f.started(), ["Optima.Shield.exe mode=play", "Optima.Shield.exe mode=play"]);
    }

    #[test]
    fn a_helper_that_refuses_the_module_still_leaves_it_running_without_the_rights() {
        let f = Fixture::new();
        f.helper.is_connected.store(true, Ordering::SeqCst);
        f.helper.refuse.store(true, Ordering::SeqCst);

        play(&f.loader(), true);

        assert_eq!(f.started(), ["Optima.Shield.exe mode=play"]);
    }

    #[test]
    fn a_module_already_running_elevated_is_left_alone() {
        let f = Fixture::new();
        let loader = f.loader();
        f.status("protected", true, "", 0);

        play(&loader, true);

        assert_eq!(f.prompts(), 0);
        assert!(f.started().is_empty());
        assert!(f.helper.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn the_status_file_is_read_for_what_it_says_and_for_how_old_it_is() {
        let f = Fixture::new();
        let loader = f.loader();
        assert_eq!(loader.read().kind, ShieldPresence::Stopped);

        f.status("protected", true, "", 0);
        assert_eq!(loader.read(), ShieldState::new(ShieldPresence::Protected, true, ""));

        // A module that died says nothing more: its last word goes stale.
        f.status("protected", false, "", 46);
        assert_eq!(loader.read().kind, ShieldPresence::Stopped);

        f.status("unprotected", false, "This account is not linked.", 600);
        assert_eq!(loader.read(), ShieldState::new(ShieldPresence::Unprotected, false, "This account is not linked."));

        f.status("stopped", false, "", 0);
        assert_eq!(loader.read().kind, ShieldPresence::Stopped);

        fs::write(f.data("shield-status.json"), "{ not json").unwrap();
        assert_eq!(loader.read().kind, ShieldPresence::Stopped);
    }

    #[test]
    fn a_module_that_went_silent_during_a_session_is_started_again_once() {
        let f = Fixture::new();
        let loader = f.loader();
        play(&loader, false);
        f.status("protected", false, "", 120);
        f.advance(60);

        loader.check();
        loader.check();

        assert_eq!(f.started().len(), 2);

        // The next session gets its own one.
        play(&loader, false);
        f.advance(60);
        loader.check();
        assert_eq!(f.started().len(), 4);
    }

    #[test]
    fn a_module_that_stays_gone_after_the_second_start_is_said_once() {
        let f = Fixture::new();
        let loader = f.loader();
        let told = told(&loader);
        play(&loader, false);

        for _ in 0..5 {
            f.advance(30);
            loader.check();
        }

        assert_eq!(f.started().len(), 2);
        assert_eq!(*told.lock().unwrap(), [ShieldState::new(ShieldPresence::Unprotected, false, NOT_RUNNING)]);
    }

    #[test]
    fn a_reason_left_behind_by_an_earlier_run_is_not_this_sessions() {
        let f = Fixture::new();
        let loader = f.loader();
        let told = told(&loader);
        f.status("unprotected", false, "OptimaBot did not answer.", 600);

        play(&loader, false);
        f.advance(30);
        loader.check();

        // Read as "not running", which starts it once more, and the old sentence is not shown.
        assert_eq!(f.started().len(), 2);
        assert!(told.lock().unwrap().is_empty());
    }

    #[test]
    fn a_status_from_after_now_is_as_stale_as_an_old_one() {
        let f = Fixture::new();
        let loader = f.loader();
        f.status("protected", false, "", -3600);

        assert_eq!(loader.read().kind, ShieldPresence::Stopped);
    }

    #[test]
    fn a_module_the_bot_refused_is_not_started_again_and_the_player_is_told_once() {
        let f = Fixture::new();
        let loader = f.loader();
        let told = told(&loader);
        play(&loader, false);
        f.status("unprotected", false, "This Optima build is not recognised.", 0);
        f.advance(60);

        loader.check();
        loader.check();

        assert_eq!(f.started().len(), 1);
        let told = told.lock().unwrap();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].message, "This Optima build is not recognised.");
    }

    #[test]
    fn after_the_session_nothing_is_restarted() {
        let f = Fixture::new();
        let loader = f.loader();
        play(&loader, false);
        loader.session_ended();
        f.advance(120);

        loader.check();

        assert_eq!(f.started().len(), 1);
    }

    #[test]
    fn linking_writes_what_the_module_reads_and_unlinking_removes_it() {
        let f = Fixture::new();
        let loader = f.loader_with(true, false, false);
        assert!(!loader.linked());

        loader.write_link(246001782, Some("http://127.0.0.1:5099")).unwrap();

        assert!(loader.linked());
        let json = fs::read_to_string(f.data("shield-link.json")).unwrap();
        assert!(json.contains("\"accountId\":246001782"));
        assert!(json.contains(&format!("\"disclosureVersion\":{DISCLOSURE_VERSION}")));
        assert!(json.contains("\"botUrl\":\"http://127.0.0.1:5099\""));

        loader.remove_link();
        assert!(!loader.linked());
    }

    #[test]
    fn the_key_and_the_stop_are_asked_of_the_module_itself() {
        let f = Fixture::new();
        let loader = f.loader();

        assert_eq!(loader.public_key().as_deref(), Some("PUBLICKEY"));
        loader.stop();

        assert_eq!(f.started(), ["Optima.Shield.exe --print-public-key", "Optima.Shield.exe --stop"]);
    }

    #[test]
    fn without_the_module_there_is_no_key_and_nothing_to_stop() {
        let f = Fixture::new();
        let loader = f.loader_with(false, true, false);

        assert_eq!(loader.public_key(), None);
        loader.stop();

        assert!(f.started().is_empty());
    }

    /// What System.Text.Json's web defaults wrote and read (a throwaway .NET 10 console, 2026-11-17).
    #[test]
    fn the_link_file_is_written_and_read_as_0_8_8_does() {
        let f = Fixture::new();
        let loader = f.loader_with(true, false, false);

        loader.write_link(246001782, None).unwrap();
        assert_eq!(fs::read_to_string(f.data("shield-link.json")).unwrap(), r#"{"accountId":246001782,"disclosureVersion":1}"#);

        loader.write_link(246001782, Some("http://127.0.0.1:5099/a?b=1&c='+<\u{e9}>")).unwrap();
        let expected = [
            r#"{"accountId":246001782,"disclosureVersion":1,"botUrl":"http://127.0.0.1:5099/a?b=1"#,
            "\\u0026c=\\u0027\\u002B\\u003C\\u00E9\\u003E\"}",
        ]
        .concat();
        assert_eq!(fs::read_to_string(f.data("shield-link.json")).unwrap(), expected);

        let link = |text: &str| {
            fs::write(f.data("shield-link.json"), text).unwrap();
            loader.read_link().map(|l| (l.account_id, l.disclosure_version, l.bot_url))
        };
        assert_eq!(link(r#"{"ACCOUNTID":"42","DisclosureVersion":"1"}"#), Some((42, 1, None)));
        assert_eq!(link(r#"{"accountId":42,"disclosureVersion":1.0}"#), None);
        assert_eq!(link(r#"{"accountId":null,"disclosureVersion":1}"#), None);
        assert_eq!(link(r#"{"accountId":42,"botUrl":5}"#), None);
        assert_eq!(link(r#"{"accountId":42,} "#), None);
        assert_eq!(link("null"), None);

        let status = |text: &str| {
            fs::write(f.data("shield-status.json"), text).unwrap();
            loader.read_status().map(|s| (s.state, s.elevated, s.updated_unix))
        };
        assert_eq!(status(r#"{"STATE":"protected","elevated":"true","updatedUnix":1}"#), None);
        assert_eq!(
            status(r#"{"state":"protected","elevated":true,"updatedUnix":"1760000000"}"#),
            Some((Some("protected".into()), true, 1_760_000_000))
        );
        assert_eq!(status(r#"{"state":"protected","elevated":null,"updatedUnix":1}"#), None);
    }
}
