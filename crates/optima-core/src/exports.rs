//! Exports (Optima.Core.Exports): the sessions digest as a PDF.

const PAGE_WIDTH: f32 = 595.0; // A4, points
const PAGE_HEIGHT: f32 = 842.0;
const MARGIN: f32 = 54.0;
const LINE_HEIGHT: f32 = 14.0;

/// SimplePdf: a minimal single-font PDF of one or more A4 pages of text lines. Enough for a
/// readable digest that opens anywhere; not a general PDF library. The bytes are 0.8.8's
/// (golden: tests/golden/simple-pdf-*.pdf).
pub fn simple_pdf<S: AsRef<str>>(lines: &[S], title: &str) -> Vec<u8> {
    let pages: Vec<&[S]> = if lines.is_empty() { vec![&[]] } else { lines.chunks(lines_per_page()).collect() };

    // Object 1: catalog. Object 2: pages tree. Objects 3..: font, then one page + content pair each.
    let font_id = 3;
    let first_page_id = 4;
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            (0..pages.len()).map(|i| format!("{} 0 R", first_page_id + i * 2)).collect::<Vec<_>>().join(" "),
            pages.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".to_string(),
    ];
    for (i, page) in pages.iter().enumerate() {
        let page_id = first_page_id + i * 2;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_WIDTH} {PAGE_HEIGHT}] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {} 0 R >>",
            page_id + 1
        ));
        objects.push(content_stream(page, title, i + 1, pages.len()));
    }

    // .NET counted offsets and the stream length in UTF-16 units; Latin-1 encoding writes one
    // byte per unit, so they are byte counts too.
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::with_capacity(objects.len());
    let mut length = utf16_len(&pdf);
    for (i, object) in objects.iter().enumerate() {
        offsets.push(length);
        let entry = format!("{} 0 obj\n{object}\nendobj\n", i + 1);
        length += utf16_len(&entry);
        pdf.push_str(&entry);
    }

    pdf.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
    pdf.push_str("0000000000 65535 f \n");
    for offset in offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{length}\n%%EOF", objects.len() + 1));
    latin1(&pdf)
}

fn lines_per_page() -> usize {
    ((PAGE_HEIGHT - 2.0 * MARGIN - 2.0 * LINE_HEIGHT) / LINE_HEIGHT) as usize
}

fn content_stream<S: AsRef<str>>(lines: &[S], title: &str, page_number: usize, page_count: usize) -> String {
    let top = PAGE_HEIGHT - MARGIN;
    let mut content = format!("BT /F1 16 Tf {MARGIN} {top} Td ({}) Tj ET\n", escape(title));
    content.push_str(&format!("BT /F1 9 Tf {} {top} Td (page {page_number}/{page_count}) Tj ET\n", PAGE_WIDTH - MARGIN - 60.0));

    let mut y = PAGE_HEIGHT - MARGIN - 2.0 * LINE_HEIGHT;
    for line in lines {
        content.push_str(&format!("BT /F1 9 Tf {MARGIN} {y:.0} Td ({}) Tj ET\n", escape(line.as_ref())));
        y -= LINE_HEIGHT;
    }
    format!("<< /Length {} >>\nstream\n{content}endstream", utf16_len(&content))
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)")
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// .NET's `Encoding.Latin1`: Latin-1 as is, a best-fit letter for some others (ā to a, the em
/// dash to -), '?' for the rest, and one '?' per UTF-16 unit of a character outside the BMP.
fn latin1(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    for c in text.chars() {
        let u = c as u32;
        match u {
            0..=0xFF => bytes.push(u as u8),
            // Fullwidth ASCII.
            0xFF01..=0xFF5E => bytes.push((u - 0xFEE0) as u8),
            0x10000.. => bytes.extend_from_slice(b"??"),
            _ => bytes.push(BEST_FIT.binary_search_by_key(&(u as u16), |p| p.0).map_or(b'?', |i| BEST_FIT[i].1)),
        }
    }
    bytes
}

/// What `Encoding.Latin1` writes for a BMP character above U+00FF, below the fullwidth block
/// (read out of .NET 10 for every character). Sorted.
const BEST_FIT: &[(u16, u8)] = &[
    (0x0100, b'A'), (0x0101, b'a'), (0x0102, b'A'), (0x0103, b'a'), (0x0104, b'A'), (0x0105, b'a'), (0x0106, b'C'), (0x0107, b'c'),
    (0x0108, b'C'), (0x0109, b'c'), (0x010A, b'C'), (0x010B, b'c'), (0x010C, b'C'), (0x010D, b'c'), (0x010E, b'D'), (0x010F, b'd'),
    (0x0110, b'D'), (0x0111, b'd'), (0x0112, b'E'), (0x0113, b'e'), (0x0114, b'E'), (0x0115, b'e'), (0x0116, b'E'), (0x0117, b'e'),
    (0x0118, b'E'), (0x0119, b'e'), (0x011A, b'E'), (0x011B, b'e'), (0x011C, b'G'), (0x011D, b'g'), (0x011E, b'G'), (0x011F, b'g'),
    (0x0120, b'G'), (0x0121, b'g'), (0x0122, b'G'), (0x0123, b'g'), (0x0124, b'H'), (0x0125, b'h'), (0x0126, b'H'), (0x0127, b'h'),
    (0x0128, b'I'), (0x0129, b'i'), (0x012A, b'I'), (0x012B, b'i'), (0x012C, b'I'), (0x012D, b'i'), (0x012E, b'I'), (0x012F, b'i'),
    (0x0130, b'I'), (0x0131, b'i'), (0x0134, b'J'), (0x0135, b'j'), (0x0136, b'K'), (0x0137, b'k'), (0x0139, b'L'), (0x013A, b'l'),
    (0x013B, b'L'), (0x013C, b'l'), (0x013D, b'L'), (0x013E, b'l'), (0x0141, b'L'), (0x0142, b'l'), (0x0143, b'N'), (0x0144, b'n'),
    (0x0145, b'N'), (0x0146, b'n'), (0x0147, b'N'), (0x0148, b'n'), (0x014C, b'O'), (0x014D, b'o'), (0x014E, b'O'), (0x014F, b'o'),
    (0x0150, b'O'), (0x0151, b'o'), (0x0152, b'O'), (0x0153, b'o'), (0x0154, b'R'), (0x0155, b'r'), (0x0156, b'R'), (0x0157, b'r'),
    (0x0158, b'R'), (0x0159, b'r'), (0x015A, b'S'), (0x015B, b's'), (0x015C, b'S'), (0x015D, b's'), (0x015E, b'S'), (0x015F, b's'),
    (0x0160, b'S'), (0x0161, b's'), (0x0162, b'T'), (0x0163, b't'), (0x0164, b'T'), (0x0165, b't'), (0x0166, b'T'), (0x0167, b't'),
    (0x0168, b'U'), (0x0169, b'u'), (0x016A, b'U'), (0x016B, b'u'), (0x016C, b'U'), (0x016D, b'u'), (0x016E, b'U'), (0x016F, b'u'),
    (0x0170, b'U'), (0x0171, b'u'), (0x0172, b'U'), (0x0173, b'u'), (0x0174, b'W'), (0x0175, b'w'), (0x0176, b'Y'), (0x0177, b'y'),
    (0x0178, b'Y'), (0x0179, b'Z'), (0x017A, b'z'), (0x017B, b'Z'), (0x017C, b'z'), (0x017D, b'Z'), (0x017E, b'z'), (0x0180, b'b'),
    (0x0189, b'D'), (0x0191, b'F'), (0x0192, b'f'), (0x0197, b'I'), (0x019A, b'l'), (0x019F, b'O'), (0x01A0, b'O'), (0x01A1, b'o'),
    (0x01AB, b't'), (0x01AE, b'T'), (0x01AF, b'U'), (0x01B0, b'u'), (0x01B6, b'z'), (0x01CD, b'A'), (0x01CE, b'a'), (0x01CF, b'I'),
    (0x01D0, b'i'), (0x01D1, b'O'), (0x01D2, b'o'), (0x01D3, b'U'), (0x01D4, b'u'), (0x01D5, b'U'), (0x01D6, b'u'), (0x01D7, b'U'),
    (0x01D8, b'u'), (0x01D9, b'U'), (0x01DA, b'u'), (0x01DB, b'U'), (0x01DC, b'u'), (0x01DE, b'A'), (0x01DF, b'a'), (0x01E4, b'G'),
    (0x01E5, b'g'), (0x01E6, b'G'), (0x01E7, b'g'), (0x01E8, b'K'), (0x01E9, b'k'), (0x01EA, b'O'), (0x01EB, b'o'), (0x01EC, b'O'),
    (0x01ED, b'o'), (0x01F0, b'j'), (0x0261, b'g'), (0x02B9, b'\''), (0x02BA, b'"'), (0x02BC, b'\''), (0x02C4, b'^'), (0x02C6, b'^'),
    (0x02C8, b'\''), (0x02CB, b'`'), (0x02CD, b'_'), (0x02DC, b'~'), (0x0300, b'`'), (0x0302, b'^'), (0x0303, b'~'), (0x030E, b'"'),
    (0x0331, b'_'), (0x0332, b'_'), (0x2000, b' '), (0x2001, b' '), (0x2002, b' '), (0x2003, b' '), (0x2004, b' '), (0x2005, b' '),
    (0x2006, b' '), (0x2010, b'-'), (0x2011, b'-'), (0x2013, b'-'), (0x2014, b'-'), (0x2018, b'\''), (0x2019, b'\''), (0x201A, b','),
    (0x201C, b'"'), (0x201D, b'"'), (0x201E, b'"'), (0x2022, b'.'), (0x2026, b'.'), (0x2032, b'\''), (0x2035, b'`'), (0x2039, b'<'),
    (0x203A, b'>'), (0x2122, b'T'),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn latin1_text(bytes: &[u8]) -> String {
        bytes.iter().map(|b| *b as char).collect()
    }

    #[test]
    fn renders_a_valid_single_page_document() {
        let text = latin1_text(&simple_pdf(&["Optima weekly digest", "3 sessions \u{b7} 2W-1L"], "Optima sessions"));
        assert!(text.starts_with("%PDF-1.4"));
        assert!(text.trim_end().ends_with("%%EOF"));
        assert!(text.contains("/Type /Catalog"));
        assert!(text.contains("/Count 1"));
        assert!(text.contains("Optima weekly digest"));
        assert!(text.contains("2W-1L"));
    }

    #[test]
    fn many_lines_produce_multiple_pages() {
        // A4 minus margins at 14pt leading fits 50 lines per page; 200 lines means 4 pages.
        let lines: Vec<String> = (0..200).map(|i| format!("session row {i}")).collect();
        let text = latin1_text(&simple_pdf(&lines, "Optima sessions"));
        assert!(text.contains("/Count 4"));
        assert!(text.contains("page 4/4"));
        assert!(text.contains("page 1/4"));
    }

    #[test]
    fn parentheses_in_text_are_escaped() {
        let text = latin1_text(&simple_pdf(&["win rate 60% (ranked only)"], "t"));
        assert!(text.contains("\\(ranked only\\)"));
    }

    #[test]
    fn the_best_fit_table_is_sorted() {
        assert!(BEST_FIT.windows(2).all(|w| w[0].0 < w[1].0));
    }
}
