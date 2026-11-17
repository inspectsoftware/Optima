//! Minimal INF reader (InfFile.cs): just enough to learn the hardware id a root-enumerated driver
//! must be installed against, plus the provider and description for display.

use std::sync::LazyLock;

use regex::Regex;

use crate::text;

static SECTION_HEADER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*\[(?<name>[^\]]+)\]\s*$").unwrap());
static KEY_VALUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?<key>[^=;]+?)\s*=\s*(?<value>[^;]*?)\s*(;.*)?$").unwrap());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Architecture {
    X86,
    X64,
    Arm,
    Arm64,
}

/// Parsed INF facts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InfInfo {
    pub hardware_id: Option<String>,
    pub provider: Option<String>,
    pub description: Option<String>,
    pub device_class: Option<String>,
    pub architectures: Vec<String>,
}

impl InfInfo {
    /// An undecorated INF applies everywhere.
    pub fn targets_architecture(&self, architecture: Architecture) -> bool {
        if self.architectures.is_empty() {
            return true;
        }
        let token = match architecture {
            Architecture::X64 => "NTamd64",
            Architecture::Arm64 => "NTARM64",
            Architecture::X86 => "NTx86",
            Architecture::Arm => return false,
        };
        self.architectures.iter().any(|a| a.get(..token.len()).is_some_and(|p| p.eq_ignore_ascii_case(token)))
    }
}

pub fn parse(inf_text: &str) -> InfInfo {
    let sections = split_sections(inf_text);
    let strings = read_strings(&sections);
    let section = |name: &str| sections.iter().find(|(n, _)| text::eq_ignore_case(n, name)).map(|(_, lines)| lines);

    let mut info = InfInfo::default();
    if let Some(version) = section("Version") {
        info.provider = expand(first_value(version, "Provider").as_deref(), &strings);
        info.device_class = expand(first_value(version, "Class").as_deref(), &strings);
    }

    let mut model_section_names = Vec::new();
    for line in section("Manufacturer").into_iter().flatten() {
        let Some(kv) = KEY_VALUE.captures(line) else { continue };
        let parts = split_list(&kv["value"]);
        let Some(first) = parts.first() else { continue };
        model_section_names.push(first.to_string());
        for decoration in &parts[1..] {
            model_section_names.push(format!("{first}.{decoration}"));
            info.architectures.push(decoration.to_string());
        }
    }
    // The most decorated section is the most specific one; the sort is stable, as OrderByDescending.
    model_section_names.sort_by_key(|n| std::cmp::Reverse(n.matches('.').count()));

    for name in &model_section_names {
        let Some(models) = section(name) else { continue };

        // A Models section can list several hardware ids for one device. Prefer a root-enumerated
        // id, since that is the kind of node the installer creates; the alternates name a bus that
        // would never appear on its own.
        let mut candidates = Vec::new();
        for line in models {
            let Some(kv) = KEY_VALUE.captures(line) else { continue };
            let parts = split_list(&kv["value"]);
            if let Some(id) = parts.get(1).and_then(|p| expand(Some(p), &strings)).filter(|id| !id.is_empty()) {
                candidates.push((id, expand(Some(&kv["key"]), &strings).unwrap_or_default()));
            }
        }

        let rooted = candidates.iter().position(|(id, _)| id.get(..5).is_some_and(|p| p.eq_ignore_ascii_case(r"Root\")));
        if let Some(i) = rooted.or((!candidates.is_empty()).then_some(0)) {
            let (id, description) = candidates.swap_remove(i);
            info.hardware_id = Some(id);
            info.description = Some(description);
            return info;
        }
    }
    info
}

/// `Split(',', TrimEntries | RemoveEmptyEntries)`.
fn split_list(value: &str) -> Vec<&str> {
    value.split(',').map(str::trim).filter(|p| !p.is_empty()).collect()
}

/// Sections by name (case-insensitive), in file order; a repeated header starts its section anew.
fn split_sections(inf_text: &str) -> Vec<(String, Vec<String>)> {
    let mut sections = vec![(String::new(), Vec::new())];
    let mut current = 0;
    for raw in inf_text.split('\n') {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(header) = SECTION_HEADER.captures(line) {
            let name = header["name"].trim();
            current = match sections.iter().position(|(n, _)| text::eq_ignore_case(n, name)) {
                Some(i) => {
                    sections[i].1.clear();
                    i
                }
                None => {
                    sections.push((name.to_string(), Vec::new()));
                    sections.len() - 1
                }
            };
            continue;
        }
        sections[current].1.push(line.to_string());
    }
    sections
}

/// Every `[Strings*]` section's tokens; a later one wins.
fn read_strings(sections: &[(String, Vec<String>)]) -> Vec<(String, String)> {
    let mut strings: Vec<(String, String)> = Vec::new();
    for (name, lines) in sections {
        if !name.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("Strings")) {
            continue;
        }
        for kv in lines.iter().filter_map(|l| KEY_VALUE.captures(l)) {
            let (key, value) = (kv["key"].trim(), kv["value"].trim().trim_matches('"'));
            match strings.iter_mut().find(|(k, _)| text::eq_ignore_case(k, key)) {
                Some(entry) => entry.1 = value.to_string(),
                None => strings.push((key.to_string(), value.to_string())),
            }
        }
    }
    strings
}

fn first_value(lines: &[String], key: &str) -> Option<String> {
    lines
        .iter()
        .filter_map(|l| KEY_VALUE.captures(l))
        .find(|kv| text::eq_ignore_case(kv["key"].trim(), key))
        .map(|kv| kv["value"].trim().to_string())
}

/// A `%token%` resolved from [Strings], left literal when unknown; none for blank text.
fn expand(value: Option<&str>, strings: &[(String, String)]) -> Option<String> {
    let value = value.filter(|v| !v.trim().is_empty())?;
    let trimmed = value.trim().trim_matches('"');
    if trimmed.len() > 2 && trimmed.starts_with('%') && trimmed.ends_with('%') {
        let token = &trimmed[1..trimmed.len() - 1];
        if let Some((_, resolved)) = strings.iter().find(|(k, _)| text::eq_ignore_case(k, token)) {
            return Some(resolved.clone());
        }
    }
    Some(trimmed.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // Shape of a real IddCx virtual display INF: tokenized strings, a decorated Models section,
    // and the hardware id as the second value of the model line.
    const VIRTUAL_DISPLAY_INF: &str = r#"
[Version]
Signature="$WINDOWS NT$"
Class=Display
ClassGuid={4d36e968-e325-11ce-bfc1-08002be10318}
Provider=%ManufacturerName%
CatalogFile=MttVDD.cat
DriverVer=01/01/2025,1.0.0.0

[Manufacturer]
%ManufacturerName%=Standard,NTamd64.10.0...16299

[Standard.NTamd64.10.0...16299]
%DeviceName% = MyDevice_Install, Root\MttVDD

[Strings]
ManufacturerName = "MikeTheTech"
DeviceName = "Virtual Display Driver"
"#;

    // The shipped MttVDD.inf lists two hardware ids for the same device: a root-enumerated one and
    // a bus-style alternate used by the vendor's sample app. Only the root id can be created as a
    // device node, so it must win regardless of file order.
    pub(crate) const MTT_VDD_INF: &str = r#"
[Version]
PnpLockdown=1
Signature="$Windows NT$"
ClassGUID = {4D36E968-E325-11CE-BFC1-08002BE10318}
Class = Display
Provider=%ManufacturerName%
CatalogFile=MttVDD.cat
DriverVer = 12/24/2024,11.30.4.434

[Manufacturer]
%ManufacturerName%=Standard,NTamd64

[Standard.NTamd64]
%DeviceName%=MyDevice_Install, Root\MttVDD  ; TODO: edit hw-id
%DeviceName%=MyDevice_Install, MttVDD       ; used by IddSampleApp.exe

[Strings]
ManufacturerName="MikeTheTech"
DeviceName="Virtual Display Driver"
"#;

    // The same distribution ships a virtual *audio* driver. It is not Display class, so the
    // installer must never select it for a display device node.
    pub(crate) const AUDIO_INF: &str = r#"
[Version]
Signature="$Windows NT$"
Class=MEDIA
ClassGuid={4d36e96c-e325-11ce-bfc1-08002be10318}
Provider=%MfgName%

[Manufacturer]
%MfgName%=VIRTUALAUDIODRIVER,NTamd64.10.0...22000

[VIRTUALAUDIODRIVER.NTamd64.10.0...22000]
%DeviceName% = Install, Root\VirtualAudioDriver

[Strings]
MfgName="VirtualAudio"
DeviceName="Virtual Audio Driver"
"#;

    #[test]
    fn reads_the_hardware_id_from_a_decorated_models_section() {
        assert_eq!(parse(VIRTUAL_DISPLAY_INF).hardware_id.as_deref(), Some(r"Root\MttVDD"));
    }

    #[test]
    fn resolves_string_tokens() {
        let info = parse(VIRTUAL_DISPLAY_INF);
        assert_eq!(info.provider.as_deref(), Some("MikeTheTech"));
        assert_eq!(info.description.as_deref(), Some("Virtual Display Driver"));
    }

    #[test]
    fn reads_an_undecorated_models_section() {
        let info = parse(
            r#"
[Version]
Provider=%Mfg%

[Manufacturer]
%Mfg%=Models

[Models]
%Desc% = Install, Root\SimpleDevice

[Strings]
Mfg = "Acme"
Desc = "Simple Device"
"#,
        );
        assert_eq!(info.hardware_id.as_deref(), Some(r"Root\SimpleDevice"));
        assert_eq!(info.provider.as_deref(), Some("Acme"));
    }

    #[test]
    fn prefers_the_decorated_section_over_the_plain_one() {
        let inf = r#"
[Manufacturer]
%Mfg%=Models,NTamd64

[Models]
%Desc% = Install, Root\WrongDevice

[Models.NTamd64]
%Desc% = Install, Root\RightDevice

[Strings]
Mfg = "Acme"
Desc = "Device"
"#;
        assert_eq!(parse(inf).hardware_id.as_deref(), Some(r"Root\RightDevice"));
    }

    #[test]
    fn ignores_comments_and_blank_lines() {
        let inf = r#"
; a leading comment
[Manufacturer]

; another comment
%Mfg%=Models    ; trailing comment

[Models]
%Desc% = Install, Root\Device

[Strings]
Mfg = "Acme"
Desc = "Device"
"#;
        assert_eq!(parse(inf).hardware_id.as_deref(), Some(r"Root\Device"));
    }

    #[test]
    fn a_missing_models_section_has_no_hardware_id() {
        let info = parse("[Version]\nProvider=%Mfg%\n\n[Strings]\nMfg = \"Acme\"\n");
        assert_eq!(info.hardware_id, None);
        assert_eq!(info.provider.as_deref(), Some("Acme"));
    }

    #[test]
    fn an_unresolvable_token_falls_back_to_the_literal() {
        let inf = "[Manufacturer]\n%Mfg%=Models\n\n[Models]\n%Missing% = Install, Root\\Device\n";
        assert_eq!(parse(inf).description.as_deref(), Some("%Missing%"));
    }

    #[test]
    fn empty_input_does_not_fail() {
        assert_eq!(parse("").hardware_id, None);
    }

    #[test]
    fn the_real_vdd_inf_prefers_the_root_enumerated_hardware_id() {
        let info = parse(MTT_VDD_INF);
        assert_eq!(info.hardware_id.as_deref(), Some(r"Root\MttVDD"));
        assert_eq!(info.device_class.as_deref(), Some("Display"));
        assert_eq!(info.provider.as_deref(), Some("MikeTheTech"));
        assert_eq!(info.description.as_deref(), Some("Virtual Display Driver"));
    }

    #[test]
    fn the_real_vdd_inf_targets_x64_only() {
        let info = parse(MTT_VDD_INF);
        assert!(info.targets_architecture(Architecture::X64));
        assert!(!info.targets_architecture(Architecture::Arm64));
    }

    #[test]
    fn the_arm64_variant_targets_arm64_only() {
        let info = parse(&MTT_VDD_INF.replace("NTamd64", "NTARM64"));
        assert!(info.targets_architecture(Architecture::Arm64));
        assert!(!info.targets_architecture(Architecture::X64));
    }

    #[test]
    fn the_audio_driver_inf_is_not_display_class() {
        assert_eq!(parse(AUDIO_INF).device_class.as_deref(), Some("MEDIA"));
    }

    #[test]
    fn an_undecorated_inf_applies_everywhere() {
        let info = parse(
            r#"
[Manufacturer]
%Mfg%=Models

[Models]
%Desc% = Install, Root\Device

[Strings]
Mfg = "Acme"
Desc = "Device"
"#,
        );
        assert!(info.targets_architecture(Architecture::X64));
        assert!(info.targets_architecture(Architecture::Arm64));
    }
}
