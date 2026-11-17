//! Picks the driver package to install out of the folder that ships next to the application
//! (BundledDriverPackage.cs). A distribution can hold several INFs (one per architecture, plus
//! unrelated drivers), so selection is explicit rather than "first file found": the package must be
//! Display class and target the OS architecture. Where an INF lists several hardware ids, the
//! root-enumerated one wins, since that is the only kind of device node the installer can create.

use std::fs;
use std::path::{Path, PathBuf};

use super::inf::{self, Architecture};
use crate::abstractions::DriverPackageInfo;
use crate::text;

/// `architecture` is the OS's (an x64 build can run on Arm64 Windows); `note` hears every skip.
pub fn find(folder: &Path, architecture: Architecture, note: &mut dyn FnMut(String)) -> Option<DriverPackageInfo> {
    if !folder.is_dir() {
        return None;
    }

    let mut infs = Vec::new();
    collect_files(folder, "inf", &mut infs);
    infs.sort();

    let mut other_architecture = false;
    for inf_path in infs {
        let inf = inf_path.to_string_lossy().into_owned();
        let parsed = match fs::read(&inf_path) {
            Ok(bytes) => inf::parse(&decode_text(&bytes)),
            Err(e) => {
                note(format!("Could not read driver package {inf}: {e}"));
                continue;
            }
        };
        let Some(hardware_id) = parsed.hardware_id.clone().filter(|id| !id.trim().is_empty()) else {
            note(format!("Skipping {inf}: no hardware id declared"));
            continue;
        };

        // The installer creates a Display-class device node, so anything else in the folder (an
        // audio driver, for instance) must not be selected.
        let class = parsed.device_class.as_deref().unwrap_or("");
        if !text::eq_ignore_case(class, "Display") {
            note(format!("Skipping {inf}: class is {class}, not Display"));
            continue;
        }

        if !parsed.targets_architecture(architecture) {
            other_architecture = true;
            continue;
        }
        let stem = inf_path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let mut catalogs = Vec::new();
        if let Some(dir) = inf_path.parent() {
            list_files(dir, "cat", &mut catalogs);
        }
        return Some(DriverPackageInfo {
            inf_path: inf,
            hardware_id,
            provider: parsed.provider.unwrap_or_default(),
            display_name: parsed.description.unwrap_or(stem),
            has_catalog: !catalogs.is_empty(),
        });
    }

    if other_architecture {
        note(format!("A bundled driver was found but none targets {architecture:?}"));
    }
    None
}

/// `File.ReadAllText`: a UTF-8 or UTF-16 byte order mark picks the encoding, else UTF-8. The
/// shipped MttVDD.inf is UTF-16 LE.
pub fn decode_text(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], le: bool| {
        let units: Vec<u16> =
            rest.as_chunks::<2>().0.iter().map(|&c| if le { u16::from_le_bytes(c) } else { u16::from_be_bytes(c) }).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, true),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, false),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension))
}

/// The folder's own files with this extension; an unreadable folder has none.
fn list_files(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_file() && has_extension(&path, extension) {
            out.push(path);
        }
    }
}

/// The same, through every subfolder.
fn collect_files(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, extension, out);
        } else if has_extension(&path, extension) {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::store::tests::TempDir;
    use crate::detection::inf::tests::AUDIO_INF;

    // Shape of the shipped MttVDD.inf: tokenized strings, a decorated Models section, and a
    // root-enumerated hardware id.
    const X64_INF: &str = r#"[Version]
Signature="$Windows NT$"
Class = Display
ClassGuid = {4D36E968-E325-11CE-BFC1-08002BE10318}
Provider=%ManufacturerName%
CatalogFile=MttVDD.cat
DriverVer = 12/24/2024,11.30.4.434

[Manufacturer]
%ManufacturerName%=Standard,NTamd64

[Standard.NTamd64]
%DeviceName%=MyDevice_Install, Root\MttVDD

[Strings]
ManufacturerName="MikeTheTech"
DeviceName="Virtual Display Driver"
"#;

    fn arm64_inf() -> String {
        X64_INF.replace("NTamd64", "NTARM64")
    }

    fn write(root: &TempDir, folder: &str, name: &str, bytes: &[u8]) -> String {
        let dir = root.0.join(folder);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn find_quietly(root: &Path, architecture: Architecture) -> Option<DriverPackageInfo> {
        find(root, architecture, &mut |_| {})
    }

    fn notes_of(root: &Path, architecture: Architecture) -> (Option<DriverPackageInfo>, Vec<String>) {
        let mut notes = Vec::new();
        let found = find(root, architecture, &mut |n| notes.push(n));
        (found, notes)
    }

    #[test]
    fn picks_the_package_for_the_requested_architecture() {
        let root = TempDir::new("driver");
        let x64 = write(&root, "x64", "MttVDD.inf", X64_INF.as_bytes());
        let arm64 = write(&root, "arm64", "MttVDD.inf", arm64_inf().as_bytes());

        assert_eq!(find_quietly(&root.0, Architecture::X64).map(|p| p.inf_path), Some(x64));
        assert_eq!(find_quietly(&root.0, Architecture::Arm64).map(|p| p.inf_path), Some(arm64));
    }

    #[test]
    fn reads_the_package_facts() {
        let root = TempDir::new("driver");
        write(&root, "x64", "MttVDD.inf", X64_INF.as_bytes());
        write(&root, "x64", "MttVDD.cat", b"signed");

        let package = find_quietly(&root.0, Architecture::X64).unwrap();

        assert_eq!(package.hardware_id, r"Root\MttVDD");
        assert_eq!(package.display_name, "Virtual Display Driver");
        assert_eq!(package.provider, "MikeTheTech");
        assert!(package.has_catalog);
    }

    #[test]
    fn a_package_without_a_catalog_reports_it() {
        let root = TempDir::new("driver");
        write(&root, "x64", "MttVDD.inf", X64_INF.as_bytes());

        assert!(!find_quietly(&root.0, Architecture::X64).unwrap().has_catalog);
    }

    // The real bundled INF is UTF-16 with a byte order mark, which is legal for INF files and must
    // not turn into "no driver package ships with this build".
    #[test]
    fn reads_utf16_inf_files() {
        let root = TempDir::new("driver");
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(X64_INF.encode_utf16().flat_map(u16::to_le_bytes));
        let path = write(&root, "x64", "MttVDD.inf", &bytes);

        let package = find_quietly(&root.0, Architecture::X64);

        assert_eq!(package.as_ref().map(|p| p.inf_path.as_str()), Some(path.as_str()));
        assert_eq!(package.map(|p| p.hardware_id).as_deref(), Some(r"Root\MttVDD"));
    }

    #[test]
    fn without_a_package_for_this_architecture_nothing_is_installed() {
        let root = TempDir::new("driver");
        write(&root, "arm64", "MttVDD.inf", arm64_inf().as_bytes());

        let (found, notes) = notes_of(&root.0, Architecture::X64);
        assert_eq!(found, None);
        assert!(notes.iter().any(|n| n.contains("none targets X64")), "{notes:?}");
    }

    #[test]
    fn drivers_that_are_not_displays_are_ignored() {
        let root = TempDir::new("driver");
        write(&root, "x64", "MttVDD.inf", AUDIO_INF.as_bytes());

        let (found, notes) = notes_of(&root.0, Architecture::X64);
        assert_eq!(found, None);
        assert!(notes.iter().any(|n| n.contains("not Display")), "{notes:?}");
    }

    #[test]
    fn a_missing_folder_has_no_package() {
        let root = TempDir::new("driver");
        assert_eq!(find_quietly(&root.0.join("absent"), Architecture::X64), None);
    }

    // Smoke test against the package that actually ships: catches a corrupted or unexpectedly
    // shaped INF in the repository before it reaches an installer.
    #[test]
    fn the_shipped_driver_folder_yields_an_installable_package() {
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\drivers\VirtualDisplayDriver");
        if !shipped.is_dir() {
            return;
        }
        for architecture in [Architecture::X64, Architecture::Arm64] {
            let package = find_quietly(&shipped, architecture).unwrap();
            assert_eq!(package.hardware_id, r"Root\MttVDD");
            assert!(package.has_catalog);
        }
    }
}
