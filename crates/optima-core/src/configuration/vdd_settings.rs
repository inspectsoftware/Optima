//! The virtual display driver's vdd_settings.xml, read and edited without disturbing it
//! (VddSettingsDocument.cs): a mode a session needs is added as a resolution and/or a global
//! refresh rate, everything else is left alone. Edits are spliced into the original text at the
//! parser's byte positions, so comments, layout, quotes and line endings outside the edited nodes
//! stay byte for byte. (0.8.8 re-serialized the whole file through XDocument, which rewrote the
//! declaration's quotes and the line endings; the driver reads either.)

use std::ops::Range;
use std::path::Path;

use roxmltree::{Document, Node};

use crate::error::{Error, Result};
use crate::models::DisplayMode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VddSettingsDocument {
    text: String,
    encoding: Encoding,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Encoding {
    #[default]
    Utf8,
    Utf16Le,
    Utf16Be,
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    char::decode_utf16(bytes.as_chunks::<2>().0.iter().map(|p| unit(*p))).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
}

/// The text and its encoding, found as XmlReader finds it: a byte order mark, or the first `<` as
/// one UTF-16 unit.
fn decode(bytes: &[u8]) -> (String, Encoding) {
    match bytes {
        [0xFF, 0xFE, rest @ ..] => (utf16(rest, u16::from_le_bytes), Encoding::Utf16Le),
        [0xFE, 0xFF, rest @ ..] => (utf16(rest, u16::from_be_bytes), Encoding::Utf16Be),
        [b'<', 0, ..] => (utf16(bytes, u16::from_le_bytes), Encoding::Utf16Le),
        [0, b'<', ..] => (utf16(bytes, u16::from_be_bytes), Encoding::Utf16Be),
        _ => (String::from_utf8_lossy(bytes).into_owned(), Encoding::Utf8),
    }
}

fn encode_utf16(text: &str, unit: fn(u16) -> [u8; 2]) -> Vec<u8> {
    std::iter::once(0xFEFF).chain(text.encode_utf16()).flat_map(unit).collect()
}

type Edit = (Range<usize>, String);

fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|c| c.is_element() && c.tag_name().name() == name)
}

fn children<'a, 'i>(node: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |c| c.is_element() && c.tag_name().name() == name)
}

/// XElement.Value: the text of every descendant, joined.
fn value(node: Node) -> String {
    node.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect()
}

/// int.TryParse on an element's value, 0 when absent or not a number.
fn int(node: Option<Node>) -> i32 {
    node.and_then(|n| value(n).trim().parse().ok()).unwrap_or(0)
}

fn element<'a, 'i>(doc: &'a Document<'i>, path: &[&str]) -> Option<Node<'a, 'i>> {
    path.iter().try_fold(doc.root_element(), |node, name| child(node, name))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn is_self_closing(text: &str, e: Node) -> bool {
    !e.has_children() && text[e.range()].ends_with("/>")
}

/// Where the element's end tag starts (its last `</`).
fn end_tag(text: &str, e: Node) -> usize {
    let range = e.range();
    range.start + text[range].rfind("</").expect("an element with an end tag")
}

/// The edit that makes `fragment` the element's last child, on its own line when the children
/// before it are.
fn append_edit(text: &str, parent: Node, fragment: &str) -> Edit {
    if is_self_closing(text, parent) {
        let end = parent.range().end;
        return (end - 2..end, format!(">{fragment}</{}>", parent.tag_name().name()));
    }
    match parent.children().rfind(|c| c.is_element()) {
        Some(last) => {
            // From the source, not `text()`: the parser turns CRLF into LF.
            let indent = last.prev_sibling().filter(|p| p.is_text()).map(|p| &text[p.range()]).filter(|t| t.trim().is_empty());
            let end = last.range().end;
            (end..end, format!("{}{fragment}", indent.unwrap_or("")))
        }
        None => {
            let close = end_tag(text, parent);
            (close..close, fragment.to_string())
        }
    }
}

/// The edit that replaces the element's content with `value` (the XElement.Value setter).
fn set_text_edit(text: &str, e: Node, value: &str) -> Edit {
    let escaped = escape(value);
    if is_self_closing(text, e) {
        let end = e.range().end;
        return (end - 2..end, format!(">{escaped}</{}>", e.tag_name().name()));
    }
    let after_attributes = e.attributes().map(|a| a.range().end).max().unwrap_or(e.range().start);
    let content_start = after_attributes + text[after_attributes..].find('>').expect("a start tag") + 1;
    (content_start..end_tag(text, e), escaped)
}

impl VddSettingsDocument {
    pub fn parse(xml: &str) -> Result<Self> {
        let xml = xml.strip_prefix('\u{feff}').unwrap_or(xml);
        Document::parse(xml).map_err(|e| Error::other(format!("vdd_settings.xml is not valid XML: {e}")))?;
        Ok(Self { text: xml.to_string(), encoding: Encoding::Utf8 })
    }

    /// UTF-8 or UTF-16, a byte order mark dropped; saved again in the encoding it was read in.
    pub fn load(path: &Path) -> Result<Self> {
        let (text, encoding) = decode(&std::fs::read(path)?);
        Ok(Self { encoding, ..Self::parse(&text)? })
    }

    pub fn to_xml_string(&self) -> &str {
        &self.text
    }

    /// UTF-8 without a byte order mark, as File.WriteAllText writes; UTF-16 with its byte order mark.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        match self.encoding {
            Encoding::Utf8 => std::fs::write(path, &self.text),
            Encoding::Utf16Le => std::fs::write(path, encode_utf16(&self.text, u16::to_le_bytes)),
            Encoding::Utf16Be => std::fs::write(path, encode_utf16(&self.text, u16::to_be_bytes)),
        }
    }

    fn doc(&self) -> Document<'_> {
        // Checked in `parse`, and every edit inserts well-formed, escaped markup.
        Document::parse(&self.text).expect("vdd_settings.xml stays well-formed")
    }

    pub fn monitor_count(&self) -> i32 {
        let doc = self.doc();
        element(&doc, &["monitors", "count"]).and_then(|n| value(n).trim().parse().ok()).unwrap_or(1)
    }

    pub fn gpu_friendly_name(&self) -> String {
        let doc = self.doc();
        element(&doc, &["gpu", "friendlyname"]).map_or_else(|| "default".into(), |n| value(n).trim().to_string())
    }

    pub fn set_gpu_friendly_name(&mut self, name: &str) {
        self.ensure(&["gpu", "friendlyname"]);
        let doc = self.doc();
        let edit = set_text_edit(&self.text, element(&doc, &["gpu", "friendlyname"]).expect("ensured"), name);
        self.splice(edit);
    }

    pub fn global_refresh_rates(&self) -> Vec<i32> {
        let doc = self.doc();
        let Some(global) = element(&doc, &["global"]) else { return Vec::new() };
        children(global, "g_refresh_rate").map(|e| int(Some(e))).filter(|r| *r > 0).collect()
    }

    /// (width, height, refresh rate) of each listed resolution with a size.
    pub fn resolutions(&self) -> Vec<(i32, i32, i32)> {
        let doc = self.doc();
        let Some(list) = element(&doc, &["resolutions"]) else { return Vec::new() };
        children(list, "resolution")
            .map(|r| (int(child(r, "width")), int(child(r, "height")), int(child(r, "refresh_rate"))))
            .filter(|(w, h, _)| *w > 0 && *h > 0)
            .collect()
    }

    /// Each resolution at its own rate and at every global rate, valid modes only, widest and
    /// fastest first.
    pub fn advertised_modes(&self) -> Vec<DisplayMode> {
        let globals = self.global_refresh_rates();
        let mut modes: Vec<DisplayMode> = Vec::new();
        for (width, height, refresh) in self.resolutions() {
            for rate in std::iter::once(refresh).chain(globals.iter().copied()) {
                let mode = DisplayMode::new(width, height, rate);
                if mode.is_valid() && !modes.contains(&mode) {
                    modes.push(mode);
                }
            }
        }
        modes.sort_by(|a, b| b.width.cmp(&a.width).then(b.refresh_rate.cmp(&a.refresh_rate)));
        modes
    }

    /// Adds what the driver needs to advertise `mode`; true when the document changed.
    pub fn ensure_mode(&mut self, mode: DisplayMode) -> Result<bool> {
        if !mode.is_valid() {
            return Err(Error::other(format!("Invalid display mode {mode}.")));
        }
        let mut changed = false;
        if !self.resolutions().iter().any(|(w, h, _)| *w == mode.width && *h == mode.height) {
            let (w, h, r) = (mode.width, mode.height, mode.refresh_rate);
            self.append(&["resolutions"], &format!("<resolution><width>{w}</width><height>{h}</height><refresh_rate>{r}</refresh_rate></resolution>"));
            changed = true;
        }
        if !self.advertised_modes().contains(&mode) {
            self.append(&["global"], &format!("<g_refresh_rate>{}</g_refresh_rate>", mode.refresh_rate));
            changed = true;
        }
        Ok(changed)
    }

    /// GetOrAdd down the path: a missing element is added empty, as its parent's last child.
    fn ensure(&mut self, path: &[&str]) {
        for depth in 1..=path.len() {
            let doc = self.doc();
            if element(&doc, &path[..depth]).is_some() {
                continue;
            }
            let parent = element(&doc, &path[..depth - 1]).expect("made by the step before");
            let name = path[depth - 1];
            let edit = append_edit(&self.text, parent, &format!("<{name}></{name}>"));
            self.splice(edit);
        }
    }

    fn append(&mut self, path: &[&str], fragment: &str) {
        self.ensure(path);
        let doc = self.doc();
        let edit = append_edit(&self.text, element(&doc, path).expect("ensured"), fragment);
        self.splice(edit);
    }

    fn splice(&mut self, (range, with): Edit) {
        self.text.replace_range(range, &with);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "<?xml version='1.0' encoding='utf-8'?>
<vdd_settings>
    <monitors><count>1</count></monitors>
    <gpu><friendlyname>default</friendlyname></gpu>
    <global>
        <g_refresh_rate>60</g_refresh_rate>
        <g_refresh_rate>144</g_refresh_rate>
    </global>
    <resolutions>
        <resolution><width>1920</width><height>1080</height><refresh_rate>30</refresh_rate></resolution>
        <resolution><width>2560</width><height>1440</height><refresh_rate>9999</refresh_rate></resolution>
    </resolutions>
    <options><HardwareCursor>true</HardwareCursor></options>
</vdd_settings>";

    fn sample() -> VddSettingsDocument {
        VddSettingsDocument::parse(SAMPLE).unwrap()
    }

    #[test]
    fn parse_reads_monitors_gpu_and_modes() {
        let d = sample();
        assert_eq!(d.monitor_count(), 1);
        assert_eq!(d.gpu_friendly_name(), "default");
        assert_eq!(d.global_refresh_rates(), [60, 144]);
        assert_eq!(d.resolutions().len(), 2);
    }

    #[test]
    fn advertised_modes_expand_global_rates_and_filter_bogus_rates() {
        let modes = sample().advertised_modes();
        assert!(modes.contains(&DisplayMode::new(1920, 1080, 60)));
        assert!(modes.contains(&DisplayMode::new(1920, 1080, 144)));
        assert!(modes.contains(&DisplayMode::new(2560, 1440, 144)));
        // The 9999 Hz placeholder is outside the 24-500 validity range.
        assert!(modes.iter().all(|m| m.refresh_rate <= 500));
        assert_eq!(modes[0], DisplayMode::new(2560, 1440, 144), "widest and fastest first");
    }

    #[test]
    fn ensure_mode_existing_mode_returns_false_and_leaves_the_xml_alone() {
        let mut d = sample();
        assert!(!d.ensure_mode(DisplayMode::new(1920, 1080, 144)).unwrap());
        assert_eq!(d.to_xml_string(), SAMPLE);
    }

    #[test]
    fn ensure_mode_new_resolution_adds_a_resolution_element() {
        let mut d = sample();
        assert!(d.ensure_mode(DisplayMode::new(3440, 1440, 144)).unwrap());
        assert!(d.resolutions().iter().any(|r| (r.0, r.1) == (3440, 1440)));
        assert!(d.advertised_modes().contains(&DisplayMode::new(3440, 1440, 144)));
    }

    #[test]
    fn ensure_mode_new_refresh_rate_adds_a_global_rate() {
        let mut d = sample();
        assert!(d.ensure_mode(DisplayMode::new(1920, 1080, 240)).unwrap());
        assert!(d.global_refresh_rates().contains(&240));
        assert!(d.advertised_modes().contains(&DisplayMode::new(1920, 1080, 240)));
    }

    #[test]
    fn ensure_mode_invalid_mode_is_an_error() {
        assert!(sample().ensure_mode(DisplayMode::new(0, 0, 0)).is_err());
    }

    #[test]
    fn to_xml_string_preserves_options() {
        let mut d = sample();
        d.ensure_mode(DisplayMode::new(1920, 1080, 240)).unwrap();
        let xml = d.to_xml_string();
        assert!(xml.contains("<HardwareCursor>true</HardwareCursor>"));
        assert!(xml.contains("<g_refresh_rate>240</g_refresh_rate>"));
    }

    #[test]
    fn set_gpu_friendly_name_updates_the_element() {
        let mut d = sample();
        d.set_gpu_friendly_name("NVIDIA GeForce RTX 4060 Laptop GPU");
        assert_eq!(d.gpu_friendly_name(), "NVIDIA GeForce RTX 4060 Laptop GPU");
        d.set_gpu_friendly_name("A & <B>");
        assert_eq!(d.gpu_friendly_name(), "A & <B>");
        assert!(d.to_xml_string().contains("<friendlyname>A &amp; &lt;B&gt;</friendlyname>"));
    }

    // The stage 3 test that picked the approach: bytes outside the edited nodes are unchanged.
    #[test]
    fn edits_leave_every_byte_outside_the_edited_nodes_alone() {
        let crlf = format!(
            "\u{feff}{}",
            concat!(
                "<?xml version='1.0' encoding='utf-8'?>\r\n",
                "<!-- kept: a comment, odd spacing, an attribute with single quotes -->\r\n",
                "<vdd_settings  note='x'>\r\n",
                "\t<global>\r\n",
                "\t\t<g_refresh_rate>60</g_refresh_rate>\r\n",
                "\t</global>\r\n",
                "\t<resolutions>\r\n",
                "\t\t<resolution><width>1920</width><height>1080</height><refresh_rate>60</refresh_rate></resolution>\r\n",
                "\t</resolutions>\r\n",
                "\t<options><HardwareCursor>true</HardwareCursor><!-- mine --></options>\r\n",
                "</vdd_settings>\r\n",
            )
        );
        let original = crlf.trim_start_matches('\u{feff}');
        let mut d = VddSettingsDocument::parse(&crlf).unwrap();
        assert_eq!(d.to_xml_string(), original, "parse alone changes nothing (the BOM is dropped, as ReadAllText did)");

        // A new resolution at its own rate, then a known resolution at a new global rate.
        assert!(d.ensure_mode(DisplayMode::new(2560, 1440, 165)).unwrap());
        assert!(d.ensure_mode(DisplayMode::new(1920, 1080, 120)).unwrap());
        let expected = original
            .replace(
                "<refresh_rate>60</refresh_rate></resolution>",
                "<refresh_rate>60</refresh_rate></resolution>\r\n\t\t<resolution><width>2560</width><height>1440</height><refresh_rate>165</refresh_rate></resolution>",
            )
            .replace("<g_refresh_rate>60</g_refresh_rate>", "<g_refresh_rate>60</g_refresh_rate>\r\n\t\t<g_refresh_rate>120</g_refresh_rate>");
        assert_eq!(d.to_xml_string(), expected);
    }

    #[test]
    fn missing_and_empty_elements_are_added_in_place() {
        let mut d = VddSettingsDocument::parse("<vdd_settings>\n  <monitors><count>2</count></monitors>\n  <global/>\n</vdd_settings>").unwrap();
        assert_eq!(d.monitor_count(), 2);
        assert!(d.ensure_mode(DisplayMode::new(1920, 1080, 75)).unwrap());
        assert_eq!(
            d.to_xml_string(),
            "<vdd_settings>\n  <monitors><count>2</count></monitors>\n  <global/>\n  <resolutions><resolution><width>1920</width><height>1080</height><refresh_rate>75</refresh_rate></resolution></resolutions>\n</vdd_settings>"
        );
        // The rate is the resolution's own, so no global rate was needed; another one is.
        assert!(d.ensure_mode(DisplayMode::new(1920, 1080, 120)).unwrap());
        assert!(d.to_xml_string().contains("<global><g_refresh_rate>120</g_refresh_rate></global>"));
        d.set_gpu_friendly_name("Radeon");
        assert!(d.to_xml_string().ends_with("  <gpu><friendlyname>Radeon</friendlyname></gpu>\n</vdd_settings>"));
        assert_eq!(VddSettingsDocument::parse("<vdd_settings/>").unwrap().monitor_count(), 1);
        assert!(VddSettingsDocument::parse("<vdd_settings>").is_err());
    }

    #[test]
    fn the_default_file_lists_four_resolutions_at_six_rates() {
        let d = VddSettingsDocument::parse(super::super::driver_settings::DEFAULT_XML).unwrap();
        assert_eq!(d.global_refresh_rates(), [60, 90, 120, 144, 165, 240]);
        assert_eq!(d.advertised_modes().len(), 24);
        assert_eq!(d.gpu_friendly_name(), "default");
    }

    #[test]
    fn a_utf16_file_is_read_and_saved_back_as_utf16() {
        let dir = crate::configuration::store::tests::TempDir::new("vdd-utf16");
        let file = dir.0.join("vdd_settings.xml");
        let mode = DisplayMode::new(1920, 1440, 200);
        for (unit, bom) in [(u16::to_le_bytes as fn(u16) -> [u8; 2], [0xFF, 0xFE]), (u16::to_be_bytes, [0xFE, 0xFF])] {
            std::fs::write(&file, encode_utf16(SAMPLE, unit)).unwrap();
            let mut d = VddSettingsDocument::load(&file).unwrap();
            assert_eq!(d.global_refresh_rates(), [60, 144]);
            assert!(d.ensure_mode(mode).unwrap());
            d.save(&file).unwrap();
            let saved = std::fs::read(&file).unwrap();
            assert_eq!(saved[..2], bom);
            assert!(VddSettingsDocument::load(&file).unwrap().advertised_modes().contains(&mode));
        }
        let without_bom: Vec<u8> = SAMPLE.encode_utf16().flat_map(u16::to_le_bytes).collect();
        std::fs::write(&file, without_bom).unwrap();
        assert_eq!(VddSettingsDocument::load(&file).unwrap().global_refresh_rates(), [60, 144]);
    }
}
