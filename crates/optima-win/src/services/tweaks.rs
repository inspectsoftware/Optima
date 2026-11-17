//! WindowsTweakService: applies the curated tweak catalog. The values a tweak replaces are saved
//! first, in backups\tweaks-original-values.json (tweak id → "KeyPath::ValueName" → the original
//! data, null for a value that did not exist), and written back when it is switched off.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use optima_core::abstractions::{ElevationBroker, TweakService, TweakState};
use optima_core::configuration::{AppPaths, JsonStore};
use optima_core::error::{Cancel, Error, Result};
use optima_core::ipc::{IpcCommand, IpcRequest};
use optima_core::json;
use optima_core::models::{TweakDefinition, TweakHive, TweakStatus, TweakValue, TweakValueKind, tweak_catalog};
use optima_core::text;
use tracing::info;

use crate::native::registry::{self, CURRENT_USER, Key, LOCAL_MACHINE, RegValue};
use crate::native::{friendly, windows_build};

/// The saved originals, in the shape 0.8.8 wrote: `Dictionary<string, Dictionary<string, string?>>`.
type Backups = IndexMap<String, IndexMap<String, Option<String>>>;

// The PERFORMANCE page re-reads the whole catalog on every navigation. The states are plain
// registry reads, so a short-lived snapshot is enough: changes made through Optima invalidate it,
// and the lifetime keeps Regedit-side edits honest.
const STATE_CACHE_LIFETIME: Duration = Duration::from_secs(10);

pub struct WindowsTweakService {
    elevation: Arc<dyn ElevationBroker>,
    paths: AppPaths,
    store: JsonStore,
    gate: Mutex<()>,
    states: Mutex<Option<(Instant, Vec<TweakState>)>>,
}

impl WindowsTweakService {
    pub fn new(elevation: Arc<dyn ElevationBroker>, paths: AppPaths, store: JsonStore) -> Self {
        Self { elevation, paths, store, gate: Mutex::new(()), states: Mutex::new(None) }
    }

    fn apply_elevated(&self, tweak_id: &str, targets: &IndexMap<String, Option<String>>) -> Result<()> {
        let cancel = Cancel::new();
        if !self.elevation.ensure_started(&cancel)? {
            return Err(friendly(
                "ELEVATION_DECLINED",
                "Administrator access is needed for this tweak.",
                "It writes machine-wide (HKLM) registry values, which only the elevated helper may do.",
                "",
                &["Approve the administrator prompt when it appears"],
            ));
        }
        let values = String::from_utf8(json::to_compact(targets)).expect("JSON is UTF-8");
        let request = IpcRequest::new(IpcCommand::ApplyTweakValues).arg("tweakId", tweak_id).arg("values", values);
        let response = self.elevation.send(request, &cancel)?;
        if !response.success {
            return Err(friendly("TWEAK_WRITE_FAILED", "Windows refused the tweak change.", &response.error, "", &[]));
        }
        Ok(())
    }
}

fn read_data(value: &TweakValue) -> Option<String> {
    let hive = if value.hive == TweakHive::CurrentUser { CURRENT_USER } else { LOCAL_MACHINE };
    Some(match registry::value(hive, &value.key_path, &value.value_name)? {
        // An int read back as the unsigned number it was written as.
        RegValue::Dword(d) => d.to_string(),
        other => other.to_dotnet_string(),
    })
}

fn evaluate(definition: &TweakDefinition) -> TweakStatus {
    // A tweak with no values has nothing that could be on: none of zero is not "all of them".
    if definition.values.is_empty() {
        return TweakStatus::Disabled;
    }
    let matches = definition.values.iter().filter(|v| read_data(v).is_some_and(|d| text::eq_ignore_case(&d, &v.enabled_data))).count();
    match matches {
        m if m == definition.values.len() => TweakStatus::Enabled,
        0 => TweakStatus::Disabled,
        _ => TweakStatus::Mixed,
    }
}

fn write_current_user(value: &TweakValue, data: Option<&str>) -> Result<()> {
    let key = Key::create(CURRENT_USER, &value.key_path)?;
    match data {
        None => key.delete_value(&value.value_name),
        Some(d) if value.kind == TweakValueKind::Dword => {
            let number = d.trim().parse::<u32>().map_err(|_| Error::other(format!("'{d}' is not a DWORD for {}", value.key())))?;
            key.set_dword(&value.value_name, number)
        }
        Some(d) => key.set_string(&value.value_name, d),
    }
}

/// What each value should hold: the tweak's data when enabling; the saved original, else the
/// catalog default (none: delete it), when disabling.
fn targets<'a>(definition: &'a TweakDefinition, enable: bool, captured: Option<&IndexMap<String, Option<String>>>) -> Vec<(&'a TweakValue, Option<String>)> {
    definition
        .values
        .iter()
        .map(|v| {
            let data = if enable {
                Some(v.enabled_data.clone())
            } else {
                captured.and_then(|c| c.get(&tweak_catalog::value_key(v)).cloned()).unwrap_or_else(|| v.default_data.clone())
            };
            (v, data)
        })
        .collect()
}

impl TweakService for WindowsTweakService {
    fn states(&self) -> Result<Vec<TweakState>> {
        if let Some((at, cached)) = self.states.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            && at.elapsed() < STATE_CACHE_LIFETIME
        {
            return Ok(cached.clone());
        }
        let build = windows_build();
        let states: Vec<TweakState> = tweak_catalog::all()
            .iter()
            .filter(|t| build >= t.min_windows_build)
            .map(|t| TweakState { definition: t.clone(), status: evaluate(t) })
            .collect();
        *self.states.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), states.clone()));
        Ok(states)
    }

    fn set_enabled(&self, tweak_id: &str, enable: bool) -> Result<TweakState> {
        let definition = tweak_catalog::find(tweak_id)
            .or_else(|| tweak_catalog::session_find(tweak_id))
            .ok_or_else(|| Error::other(format!("Unknown tweak id '{tweak_id}'.")))?;
        let _gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        let file = &self.paths.tweaks_backup_file;
        let mut backups: Backups = self.store.load(file)?.unwrap_or_default();

        if enable && !backups.contains_key(tweak_id) {
            backups.insert(tweak_id.into(), definition.values.iter().map(|v| (tweak_catalog::value_key(v), read_data(v))).collect());
            self.store.save(file, &backups)?;
        }

        let targets = targets(definition, enable, backups.get(tweak_id));
        for (value, data) in targets.iter().filter(|(v, _)| v.hive == TweakHive::CurrentUser) {
            write_current_user(value, data.as_deref())?;
        }
        let machine: IndexMap<String, Option<String>> = targets
            .iter()
            .filter(|(v, _)| v.hive == TweakHive::LocalMachine)
            .map(|(v, d)| (tweak_catalog::value_key(v), d.clone()))
            .collect();
        if !machine.is_empty() {
            self.apply_elevated(tweak_id, &machine)?;
        }

        if !enable && backups.shift_remove(tweak_id).is_some() {
            self.store.save(file, &backups)?;
        }

        info!(tweak = tweak_id, action = if enable { "enabled" } else { "disabled" }, "Tweak changed");
        *self.states.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(TweakState { definition: definition.clone(), status: evaluate(definition) })
    }

    fn captured_ids(&self) -> Result<Vec<String>> {
        let _gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        let backups: Option<Backups> = self.store.load(&self.paths.tweaks_backup_file)?;
        Ok(backups.map(|b| b.into_keys().collect()).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use optima_core::abstractions::ElevationStartFailure;
    use optima_core::ipc::{IpcEvent, IpcResponse};
    use optima_core::abstractions::Handler;

    use super::*;

    struct NoHelper;

    impl ElevationBroker for NoHelper {
        fn is_connected(&self) -> bool {
            false
        }
        fn last_start_failure(&self) -> ElevationStartFailure {
            ElevationStartFailure::Declined
        }
        fn current_process_is_elevated(&self) -> bool {
            false
        }
        fn ensure_started(&self, _cancel: &Cancel) -> Result<bool> {
            Ok(false)
        }
        fn send(&self, _request: IpcRequest, _cancel: &Cancel) -> Result<IpcResponse> {
            unreachable!("never started")
        }
        fn add_event_handler(&self, _handler: Handler<IpcEvent>) {}
    }

    fn temp_root(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("optima-win-{tag}-{}-{}", std::process::id(), json::unix_ticks_now()))
    }

    #[test]
    fn the_backup_file_has_the_shape_0_8_8_wrote() {
        // JsonStore's Dictionary<string, Dictionary<string, string?>>: CRLF, two-space indent,
        // backslashes escaped, a missing original as null.
        let mut backups = Backups::new();
        backups.insert("game-mode".into(), IndexMap::from([
            (r"Software\Microsoft\GameBar::AutoGameModeEnabled".to_string(), Some("0".to_string())),
            (r"Software\Microsoft\GameBar::AllowAutoGameMode".to_string(), None),
        ]));
        let expected = "{\r\n  \"game-mode\": {\r\n    \"Software\\\\Microsoft\\\\GameBar::AutoGameModeEnabled\": \"0\",\r\n    \"Software\\\\Microsoft\\\\GameBar::AllowAutoGameMode\": null\r\n  }\r\n}";
        assert_eq!(String::from_utf8(json::to_indented(&backups)).unwrap(), expected);
        let back: Backups = json::from_slice(expected.as_bytes()).unwrap().unwrap();
        assert_eq!(back, backups);
    }

    #[test]
    fn disabling_puts_back_the_original_then_the_default() {
        let definition = tweak_catalog::all().iter().find(|t| !t.values.is_empty()).unwrap();
        let first = &definition.values[0];
        let captured = IndexMap::from([(first.key(), Some("7".to_string()))]);
        let off = targets(definition, false, Some(&captured));
        assert_eq!(off[0].1.as_deref(), Some("7"));
        assert!(off[1..].iter().zip(&definition.values[1..]).all(|((_, d), v)| *d == v.default_data));
        assert!(targets(definition, true, None).iter().all(|(v, d)| d.as_deref() == Some(v.enabled_data.as_str())));
    }

    #[test]
    fn the_catalog_states_read_this_pc_and_nothing_is_captured_yet() {
        let root = temp_root("tweaks");
        let service = WindowsTweakService::new(Arc::new(NoHelper), AppPaths::new(&root), JsonStore::new());
        let states = service.states().unwrap();
        assert!(!states.is_empty());
        assert!(service.captured_ids().unwrap().is_empty());
        assert!(service.set_enabled("no-such-tweak", true).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_machine_wide_tweak_without_the_helper_saves_the_originals_and_says_why() {
        // Only reads the registry: the HKLM write is the helper's, and the helper here declines.
        let Some(machine) = tweak_catalog::all().iter().find(|t| t.values.iter().all(|v| v.hive == TweakHive::LocalMachine)) else { return };
        let root = temp_root("tweaks-hklm");
        let service = WindowsTweakService::new(Arc::new(NoHelper), AppPaths::new(&root), JsonStore::new());
        let error = service.set_enabled(&machine.id, true).unwrap_err();
        assert!(matches!(&error, Error::Optima(e) if e.code == "ELEVATION_DECLINED"));
        assert_eq!(service.captured_ids().unwrap(), std::slice::from_ref(&machine.id));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    #[ignore = "writes HKCU registry values of a tweak on this PC and puts them back"]
    fn a_user_tweak_round_trips_and_leaves_the_registry_as_found() {
        let tweak = tweak_catalog::all().iter().find(|t| t.values.iter().all(|v| v.hive == TweakHive::CurrentUser)).unwrap();
        let before: Vec<_> = tweak.values.iter().map(read_data).collect();
        let root = temp_root("tweaks-hkcu");
        let service = WindowsTweakService::new(Arc::new(NoHelper), AppPaths::new(&root), JsonStore::new());
        assert_eq!(service.set_enabled(&tweak.id, true).unwrap().status, TweakStatus::Enabled);
        service.set_enabled(&tweak.id, false).unwrap();
        let after: Vec<_> = tweak.values.iter().map(read_data).collect();
        let _ = std::fs::remove_dir_all(root);
        assert_eq!(before, after);
    }
}
