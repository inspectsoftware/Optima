//! Where the virtual display driver reads its settings file (DriverSettingsLocation.cs,
//! VddSettingsDefaults.cs). The driver reads the registry's VDDPATH folder first; the registry read
//! itself is the platform crate's, and comes in here as `vdd_path`.

use std::path::{Path, PathBuf};

use crate::text;

pub const REGISTRY_KEY: &str = r"SOFTWARE\MikeTheTech\VirtualDisplayDriver";
pub const REGISTRY_VALUE: &str = "VDDPATH";
pub const FILE_NAME: &str = "vdd_settings.xml";

/// The driver's own default location.
pub const DEFAULT_PATH: &str = r"C:\VirtualDisplayDriver\vdd_settings.xml";

/// Written when a settings file has to be created: one virtual monitor and the refresh rates the
/// shipped driver supports. CRLF, as the C# source had it.
pub const DEFAULT_XML: &str = concat!(
    "<?xml version='1.0' encoding='utf-8'?>\r\n",
    "<vdd_settings>\r\n",
    "    <monitors>\r\n",
    "        <count>1</count>\r\n",
    "    </monitors>\r\n",
    "    <gpu>\r\n",
    "        <friendlyname>default</friendlyname>\r\n",
    "    </gpu>\r\n",
    "    <global>\r\n",
    "        <g_refresh_rate>60</g_refresh_rate>\r\n",
    "        <g_refresh_rate>90</g_refresh_rate>\r\n",
    "        <g_refresh_rate>120</g_refresh_rate>\r\n",
    "        <g_refresh_rate>144</g_refresh_rate>\r\n",
    "        <g_refresh_rate>165</g_refresh_rate>\r\n",
    "        <g_refresh_rate>240</g_refresh_rate>\r\n",
    "    </global>\r\n",
    "    <resolutions>\r\n",
    "        <resolution><width>1280</width><height>720</height><refresh_rate>60</refresh_rate></resolution>\r\n",
    "        <resolution><width>1920</width><height>1080</height><refresh_rate>60</refresh_rate></resolution>\r\n",
    "        <resolution><width>2560</width><height>1440</height><refresh_rate>60</refresh_rate></resolution>\r\n",
    "        <resolution><width>3840</width><height>2160</height><refresh_rate>60</refresh_rate></resolution>\r\n",
    "    </resolutions>\r\n",
    "    <options>\r\n",
    "        <CustomEdid>false</CustomEdid>\r\n",
    "        <PreventSpoof>false</PreventSpoof>\r\n",
    "        <EdidCeaOverride>false</EdidCeaOverride>\r\n",
    "        <HardwareCursor>true</HardwareCursor>\r\n",
    "        <SDR10bit>false</SDR10bit>\r\n",
    "        <HDRPlus>false</HDRPlus>\r\n",
    "        <logging>false</logging>\r\n",
    "        <debuglogging>false</debuglogging>\r\n",
    "    </options>\r\n",
    "</vdd_settings>",
);

/// The settings file and where the answer came from ("your setting", "VDDPATH" or "default"), for
/// the log. VDDPATH is looked at even when the user's own path wins: when the two differ, the
/// source names the file the driver reads instead.
pub fn locate(user_override: Option<&str>, vdd_path: Option<&str>) -> (String, String) {
    let driver_path = vdd_path
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(|f| Path::new(f).join(FILE_NAME).to_string_lossy().into_owned());
    let full = |p: &str| std::path::absolute(p).unwrap_or_else(|_| PathBuf::from(p)).to_string_lossy().into_owned();

    match (user_override.filter(|u| !u.trim().is_empty()), driver_path) {
        (Some(user), None) => (user.into(), "your setting".into()),
        (Some(user), Some(driver)) if text::eq_ignore_case(&full(&driver), &full(user)) => (user.into(), "your setting".into()),
        (Some(user), Some(driver)) => (user.into(), format!("your setting, but VDDPATH makes the driver read {driver}")),
        (None, Some(driver)) => (driver, "VDDPATH".into()),
        (None, None) => (DEFAULT_PATH.into(), "default".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_wins_and_vddpath_comes_before_the_default() {
        assert_eq!(locate(None, None), (DEFAULT_PATH.into(), "default".into()));
        assert_eq!(locate(None, Some(r" D:\vdd ")), (r"D:\vdd\vdd_settings.xml".into(), "VDDPATH".into()));
        assert_eq!(locate(Some(r"E:\mine.xml"), None).1, "your setting");
        assert_eq!(locate(Some(r"d:\VDD\vdd_settings.xml"), Some(r"D:\vdd")).1, "your setting");
        assert_eq!(
            locate(Some(r"E:\mine.xml"), Some(r"D:\vdd")).1,
            r"your setting, but VDDPATH makes the driver read D:\vdd\vdd_settings.xml"
        );
    }
}
