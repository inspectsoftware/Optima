//! The official Critical Ops updates page (CopsNews.cs): a scraper for criticalopsgame.com/updates/
//! and a cache of its last good answer in the data folder (news-cache.json, as 0.8.8 wrote it).

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::configuration::AppPaths;
use crate::net::{self, Transport};
use crate::{json, text};

const BASE_URL: &str = "https://criticalopsgame.com";
const UPDATES_URL: &str = "https://criticalopsgame.com/updates/";
const TIMEOUT: Duration = Duration::from_secs(15);

/// One update entry. The cache holds it PascalCase with `IsLive` written too, as .NET serialized it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CopsNewsEntry {
    pub name: String,
    pub version: String,
    pub status: String,
    pub headlines: Vec<String>,
    pub notes_url: String,
}

impl CopsNewsEntry {
    pub fn is_live(&self) -> bool {
        text::eq_ignore_case(&self.status, "LIVE")
    }
}

impl Serialize for CopsNewsEntry {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "PascalCase")]
        struct Written<'a> {
            name: &'a str,
            version: &'a str,
            status: &'a str,
            headlines: &'a [String],
            notes_url: &'a str,
            is_live: bool,
        }
        Written {
            name: &self.name,
            version: &self.version,
            status: &self.status,
            headlines: &self.headlines,
            notes_url: &self.notes_url,
            is_live: self.is_live(),
        }
        .serialize(s)
    }
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

static ARTICLE: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"(?s)<article>\s*<p class="comment[^"]*">(?<status>[^<]+)</p>\s*<h3><a href="(?<url>[^"]+)">(?<title>[^<]+)</a></h3>\s*<div>(?<body>.*?)</div>\s*</article>"#)
});
static PARAGRAPH: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)<p>(?<text>.*?)</p>"));
static NOTES_LINK: LazyLock<Regex> = LazyLock::new(|| regex(r#"href="(?<href>/news/[^"]+)""#));
static TRAILING_VERSION: LazyLock<Regex> = LazyLock::new(|| regex(r"(?<version>\d+(?:\.\d+)+)\s*$"));
static TAG: LazyLock<Regex> = LazyLock::new(|| regex("<[^>]+>"));

/// The entries on the updates page, newest first; none when its shape has drifted.
pub fn parse(html: &str) -> Vec<CopsNewsEntry> {
    ARTICLE
        .captures_iter(html)
        .map(|article| {
            let title = html_decode(&article["title"]).trim().to_string();
            let (name, version) = match TRAILING_VERSION.captures(&title) {
                Some(v) => {
                    let at = v.get(0).map_or(title.len(), |m| m.start());
                    (title[..at].trim_end_matches([' ', '-']).trim().to_string(), v["version"].to_string())
                }
                None => (title.clone(), String::new()),
            };
            let body = &article["body"];
            let headlines = PARAGRAPH
                .captures_iter(body)
                .map(|p| html_decode(&TAG.replace_all(&p["text"], "")).trim().to_string())
                .filter(|t| !t.is_empty() && !text::contains_ignore_case(t, "patch notes"))
                .collect();
            let notes_url = match NOTES_LINK.captures(body) {
                Some(link) => format!("{BASE_URL}{}", &link["href"]),
                None => format!("{BASE_URL}{}", &article["url"]),
            };
            CopsNewsEntry {
                name,
                version,
                status: html_decode(&article["status"]).trim().to_uppercase(),
                headlines,
                notes_url,
            }
        })
        .collect()
}

pub fn latest_live_version(entries: &[CopsNewsEntry]) -> Option<&str> {
    entries.iter().find(|e| e.is_live() && !e.version.is_empty()).map(|e| e.version.as_str())
}

/// `WebUtility.HtmlDecode` for numeric references and the named entities in use on the page.
// shortcut: a short list of named entities, not HTML's 2,000; an unknown one stays as written, as .NET leaves it. Add names as the page uses them.
fn html_decode(text: &str) -> String {
    const NAMED: [(&str, char); 16] = [
        ("amp", '&'),
        ("lt", '<'),
        ("gt", '>'),
        ("quot", '"'),
        ("apos", '\''),
        ("nbsp", '\u{a0}'),
        ("hellip", '\u{2026}'),
        ("mdash", '\u{2014}'),
        ("ndash", '\u{2013}'),
        ("lsquo", '\u{2018}'),
        ("rsquo", '\u{2019}'),
        ("ldquo", '\u{201c}'),
        ("rdquo", '\u{201d}'),
        ("copy", '\u{a9}'),
        ("reg", '\u{ae}'),
        ("trade", '\u{2122}'),
    ];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest.find(';').filter(|end| *end <= 10).and_then(|end| {
            let name = &rest[1..end];
            let c = match name.strip_prefix('#') {
                Some(hex) if hex.starts_with(['x', 'X']) => u32::from_str_radix(&hex[1..], 16).ok().and_then(char::from_u32),
                Some(dec) => dec.parse::<u32>().ok().and_then(char::from_u32),
                None => NAMED.iter().find(|(n, _)| *n == name).map(|(_, c)| *c),
            };
            c.map(|c| (c, end + 1))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Fetch and cache for the official updates page.
pub struct CopsNewsService<'a> {
    http: &'a dyn Transport,
    cache_path: PathBuf,
}

impl<'a> CopsNewsService<'a> {
    pub fn new(paths: &AppPaths, http: &'a dyn Transport) -> Self {
        Self { http, cache_path: paths.root.join("news-cache.json") }
    }

    /// The page's entries, or the cached ones when it cannot be read or parses to nothing.
    pub fn entries(&self) -> Vec<CopsNewsEntry> {
        match self.fetch() {
            Ok(html) => {
                let entries = parse(&html);
                if !entries.is_empty() {
                    if let Err(e) = std::fs::write(&self.cache_path, json::to_compact(&entries)) {
                        tracing::debug!("News cache could not be written: {e}");
                    }
                    return entries;
                }
                tracing::warn!("The updates page parsed to zero entries; its shape may have changed");
            }
            Err(e) => tracing::debug!("News fetch failed; trying the cache: {e}"),
        }
        self.load_cache()
    }

    fn fetch(&self) -> Result<String, String> {
        let request = net::get(UPDATES_URL).ok_or("bad address")?;
        let mut response = self.http.send(request, TIMEOUT).map_err(|e| e.to_string())?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("HTTP {}", status.as_u16()));
        }
        response.body_mut().read_to_string().map_err(|e| e.to_string())
    }

    fn load_cache(&self) -> Vec<CopsNewsEntry> {
        std::fs::read(&self.cache_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Option<Vec<CopsNewsEntry>>>(&bytes).ok().flatten())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::store::tests::TempDir;
    use crate::net::tests::Fake;

    /// The live page captured 2026-08-30, truncated to 60k (NewsFixtures.cs).
    const UPDATES_PAGE_HTML: &str = include_str!("../tests/fixtures/news-updates-page.html");

    #[test]
    fn parses_the_live_updates_page() {
        let entries = parse(UPDATES_PAGE_HTML);
        assert!(entries.len() >= 2, "expected multiple entries, got {}", entries.len());
        let first = &entries[0];
        assert_eq!((first.name.as_str(), first.version.as_str(), first.status.as_str()), ("SCATTERSHOT", "1.80.0", "BETA"));
        assert!(first.headlines.iter().any(|h| h == "CLAN REWORK"));
        assert!(!first.headlines.iter().any(|h| text::contains_ignore_case(h, "patch notes")));
        assert!(first.notes_url.starts_with("https://criticalopsgame.com/news/"));
    }

    #[test]
    fn latest_live_skips_beta_entries() {
        assert_eq!(latest_live_version(&parse(UPDATES_PAGE_HTML)), Some("1.70.0"));
    }

    #[test]
    fn shape_drift_yields_empty_not_panic() {
        for html in ["", "<html><body>nothing here</body></html>", "not html at all"] {
            assert!(parse(html).is_empty(), "{html}");
        }
    }

    #[test]
    fn entry_without_trailing_version_keeps_full_title() {
        let html = "<article><p class=\"comment date current\">LIVE</p><h3><a href=\"/updates/x/\">Anniversary Special</a></h3>\n<div><p>PARTY</p></div></article>";
        let entries = parse(html);
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].name.as_str(), entries[0].version.as_str()), ("Anniversary Special", ""));
        assert_eq!(latest_live_version(&entries), None);
    }

    #[test]
    fn entities_decode_like_web_utility() {
        assert_eq!(html_decode("A &amp; B&hellip; &#8230;&#x2026; &bogus; & x"), "A & B\u{2026} \u{2026}\u{2026} &bogus; & x");
    }

    #[test]
    fn a_failed_fetch_falls_back_to_the_last_good_answer() {
        let dir = TempDir::new("news");
        let paths = AppPaths::new(&dir.0);
        let page = Fake::answering(200, UPDATES_PAGE_HTML);
        let fresh = CopsNewsService::new(&paths, &page).entries();
        assert!(!fresh.is_empty());

        let outage = Fake::always_throws();
        assert_eq!(CopsNewsService::new(&paths, &outage).entries(), fresh);
        let drifted = Fake::answering(200, "<html></html>");
        assert_eq!(CopsNewsService::new(&paths, &drifted).entries(), fresh);
    }

    /// The cache 0.8.8 left in the baseline data folder loads and saves back byte for byte. Skipped
    /// when the folder is not on this machine (it is not in the repository).
    #[test]
    fn the_0_8_8_news_cache_round_trips_byte_for_byte() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../artifacts/baseline-088/data/news-cache.json");
        let Ok(bytes) = std::fs::read(&path) else {
            eprintln!("skipped: {} is not here", path.display());
            return;
        };
        let entries: Vec<CopsNewsEntry> = serde_json::from_slice(&bytes).unwrap();
        assert!(!entries.is_empty());
        assert_eq!(String::from_utf8(json::to_compact(&entries)).unwrap(), String::from_utf8(bytes).unwrap());
    }
}
