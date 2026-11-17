//! Registry tweaks (Tweaks.cs): the types. The catalogs are in `tweak_catalog`.

use crate::json::stj_enum;

stj_enum! {
    pub enum TweakHive { CurrentUser, LocalMachine }
}

stj_enum! {
    pub enum TweakValueKind { Dword, String }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TweakRisk {
    #[default]
    Safe,
    Moderate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TweakStatus {
    Disabled,
    Enabled,
    Mixed,
}

/// One registry value a tweak sets. `default_data` none means the value is deleted to undo it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TweakValue {
    pub hive: TweakHive,
    pub key_path: String,
    pub value_name: String,
    pub kind: TweakValueKind,
    pub enabled_data: String,
    pub default_data: Option<String>,
}

impl TweakValue {
    /// "KeyPath::ValueName", the key the saved originals are filed under.
    pub fn key(&self) -> String {
        format!("{}::{}", self.key_path, self.value_name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TweakDefinition {
    pub id: String,
    pub name: String,
    pub category: String,
    pub what_it_changes: String,
    pub potential_benefit: String,
    pub potential_downside: String,
    pub risk: TweakRisk,
    pub requires_restart: bool,
    pub min_windows_build: i32,
    pub values: Vec<TweakValue>,
}

impl TweakDefinition {
    pub fn requires_elevation(&self) -> bool {
        self.values.iter().any(|v| v.hive == TweakHive::LocalMachine)
    }
}
