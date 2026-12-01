//! Download adapters for the 11 Swiss drug data sources.
//! Port of `lib/oddb2xml/downloader.rb`.
//!
//! Design notes:
//!  * Everything is `blocking` — the Ruby original was synchronous and
//!    used threads at the CLI layer; the Rust CLI will do the same.
//!  * `skip_download` short-circuits a fetch when a cached copy is
//!    already sitting in `downloads/`.
//!  * Successful fetches copy the downloaded file into `downloads/`
//!    for the next run (same behaviour as `Oddb2xml.download_finished`).

use crate::util;
use anyhow::{Context, Result};
use reqwest::blocking::Client;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn default_client() -> Result<Client> {
    let client = Client::builder()
        .cookie_store(true)
        .user_agent("Mozilla/5.0 (X11; Linux x86_64; rv:16.0) Gecko/20100101 Firefox/16.0")
        .timeout(Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::limited(5))
        .danger_accept_invalid_certs(true)
        .build()
        .context("building HTTP client")?;
    Ok(client)
}

/// Common helper: download `url` to `file`, respecting skip_download cache.
/// Returns the raw bytes of what was downloaded (or re-read from cache).
pub fn download_as<P: AsRef<Path>>(
    client: &Client,
    url: &str,
    file: P,
) -> Result<Vec<u8>> {
    let file = file.as_ref();
    let basename = file
        .file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("download.tmp"));
    let work_dir = util::work_dir();
    let temp_file = work_dir.join(&basename);
    let dest = util::downloads_dir().join(&basename);

    if let Some(parent) = file.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).ok();
        }
    }

    util::log(format!(
        "download_as {} from {}",
        basename.display(),
        url
    ));

    if util::skip_download_cached(file) {
        let data = fs::read(file)?;
        util::log(format!(
            "skip_download: reused cached {} ({} bytes)",
            file.display(),
            data.len()
        ));
        return Ok(data);
    }

    let buf = fetch_bytes(client, url, &basename)?;

    // Write to the caller's path and also seed the downloads/ cache.
    {
        let mut out = File::create(file)
            .with_context(|| format!("creating {}", file.display()))?;
        out.write_all(&buf)?;
    }

    // Mirror Oddb2xml.download_finished: copy work-dir file to downloads/.
    let _ = fs::create_dir_all(&util::downloads_dir());
    if temp_file.exists() && temp_file != dest {
        let _ = fs::copy(&temp_file, &dest);
    } else if file != dest {
        let _ = fs::copy(file, &dest);
    }

    Ok(buf)
}

/// Fetch `url` into memory, logging progress every 10 MB.  Split out of
/// `download_as` so a caller can inspect the body *before* it touches the
/// file on disk — see `FirstbaseDownloader::download`, where writing an
/// error page over the cached CSV is worse than not downloading at all.
/// `basename` is used for the progress lines only.
fn fetch_bytes(client: &Client, url: &str, basename: &Path) -> Result<Vec<u8>> {
    let mut resp = client
        .get(url)
        .send()
        .with_context(|| format!("GET {url}"))?;

    if !resp.status().is_success() {
        anyhow::bail!("HTTP {} fetching {}", resp.status(), url);
    }

    // Stream the body in chunks so big downloads (FHIR NDJSON, Refdata XML)
    // can log periodic progress to the GUI log panel — otherwise the run
    // looks hung while the largest file streams in.
    let total = resp.content_length();
    let mut buf: Vec<u8> = Vec::with_capacity(total.unwrap_or(0) as usize);
    let mut chunk = [0u8; 64 * 1024];
    let mut last_log_mb: u64 = 0;
    const MB: u64 = 1024 * 1024;
    const LOG_EVERY_MB: u64 = 10;
    const PROGRESS_THRESHOLD: u64 = 5 * MB;
    loop {
        let n = resp.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        let mb = buf.len() as u64 / MB;
        if mb >= last_log_mb + LOG_EVERY_MB {
            match total {
                Some(t) if t >= PROGRESS_THRESHOLD => {
                    let pct = (buf.len() as f64) * 100.0 / (t as f64);
                    let line = format!(
                        "  {}: {} MB / {} MB ({:.0}%)",
                        basename.display(),
                        mb,
                        t / MB,
                        pct
                    );
                    util::log(&line);
                    util::progress_label(line.trim_start().to_string());
                    last_log_mb = mb;
                }
                None => {
                    let line = format!(
                        "  {}: {} MB downloaded (no Content-Length)",
                        basename.display(),
                        mb
                    );
                    util::log(&line);
                    util::progress_label(line.trim_start().to_string());
                    last_log_mb = mb;
                }
                _ => {
                    last_log_mb = mb;
                }
            }
        }
    }

    Ok(buf)
}

/// Base type mirroring the Ruby `Oddb2xml::Downloader` superclass.  Concrete
/// downloaders compose a `BaseDownloader` rather than inheriting.
pub struct BaseDownloader {
    pub client: Client,
    pub url: String,
}

impl BaseDownloader {
    pub fn new(url: impl Into<String>) -> Result<Self> {
        Ok(Self {
            client: default_client()?,
            url: url.into(),
        })
    }
}

// -----------------------------------------------------------------
// Concrete downloaders — real implementations to be filled in
// phase 3.  Each has its canonical URL and produces either bytes
// (for XML/CSV/text) or a file path (for large binaries like xlsx).
// -----------------------------------------------------------------

pub struct EphaDownloader {
    pub base: BaseDownloader,
}

impl EphaDownloader {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new(
                "https://raw.githubusercontent.com/zdavatz/oddb2xml_files/master/interactions_de_utf8.csv",
            )?,
        })
    }

    pub fn download(&self) -> Result<Vec<u8>> {
        let path = util::work_dir().join("epha_interactions.csv");
        download_as(&self.base.client, &self.base.url, &path)
    }
}

pub struct LppvDownloader {
    pub base: BaseDownloader,
}

impl LppvDownloader {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new(
                "https://raw.githubusercontent.com/zdavatz/oddb2xml_files/master/LPPV.txt",
            )?,
        })
    }

    pub fn download(&self) -> Result<Vec<u8>> {
        let path = util::work_dir().join("rust2xml_lppv.txt");
        download_as(&self.base.client, &self.base.url, &path)
    }
}

/// Weleda / WALA Kapitel-70 SL recovery CSVs (issue #121). Each falls back to
/// the bundled `data/` copy in `weleda_sl.rs` when the download is unavailable.
pub struct WeledaDownloader {
    pub base: BaseDownloader,
}

impl WeledaDownloader {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new(
                "https://raw.githubusercontent.com/zdavatz/oddb2xml_files/master/weleda_arzneimittel.csv",
            )?,
        })
    }

    pub fn download(&self) -> Result<Vec<u8>> {
        let path = util::work_dir().join("weleda_arzneimittel.csv");
        download_as(&self.base.client, &self.base.url, &path)
    }
}

pub struct WalaDownloader {
    pub base: BaseDownloader,
}

impl WalaDownloader {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new(
                "https://raw.githubusercontent.com/zdavatz/oddb2xml_files/master/wala_arzneimittel.csv",
            )?,
        })
    }

    pub fn download(&self) -> Result<Vec<u8>> {
        let path = util::work_dir().join("wala_arzneimittel.csv");
        download_as(&self.base.client, &self.base.url, &path)
    }
}

pub struct BagSlGroupPricesDownloader {
    pub base: BaseDownloader,
}

impl BagSlGroupPricesDownloader {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new(
                "https://raw.githubusercontent.com/zdavatz/oddb2xml_files/master/bag_sl_group_prices.csv",
            )?,
        })
    }

    pub fn download(&self) -> Result<Vec<u8>> {
        let path = util::work_dir().join("bag_sl_group_prices.csv");
        download_as(&self.base.client, &self.base.url, &path)
    }
}

/// "Rogger Mediliste": GTIN → preferred German article name (Vitabyte / Zur
/// Rose name-conflict corrections). Fetched directly as the CSV export of the
/// shared Google Sheet that is the source of truth, so edits there reach the
/// feeds without any release step. The sheet must be shared as "anyone with
/// the link can view" — otherwise Google serves a sign-in page and
/// [`crate::rogger_names::load`] falls back to the bundled copy.
pub struct RoggerDownloader {
    pub base: BaseDownloader,
}

impl RoggerDownloader {
    pub const SHEET_ID: &'static str = "1NXJZ8KYzVsX0OQU767tl_AwCyvFVieHWnTWXqhflwdc";

    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new(format!(
                "https://docs.google.com/spreadsheets/d/{}/export?format=csv&gid=0",
                Self::SHEET_ID
            ))?,
        })
    }

    pub fn download(&self) -> Result<Vec<u8>> {
        let path = util::work_dir().join("rogger_liste.csv");
        download_as(&self.base.client, &self.base.url, &path)
    }
}

pub struct BagXmlDownloader {
    pub base: BaseDownloader,
}

impl BagXmlDownloader {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new(
                "https://www.spezialitaetenliste.ch/File.axd?file=XMLPublications.zip",
            )?,
        })
    }

    pub fn download(&self) -> Result<String> {
        let zip_path = util::work_dir().join("XMLPublications.zip");
        download_as(&self.base.client, &self.base.url, &zip_path)?;
        let xml = read_xml_from_zip(&zip_path, "Preparations.xml")?;
        Ok(xml)
    }
}

pub struct RefdataDownloader {
    pub base: BaseDownloader,
}

impl RefdataDownloader {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new(
                "https://files.refdata.ch/simis-public-prod/Articles/1.0/Refdata.Articles.zip",
            )?,
        })
    }

    pub fn download(&self) -> Result<String> {
        let zip_path = util::work_dir().join("Refdata.Articles.zip");
        download_as(&self.base.client, &self.base.url, &zip_path)?;
        read_xml_from_zip(&zip_path, "Refdata.Articles.xml")
    }
}

pub struct FirstbaseDownloader {
    pub base: BaseDownloader,
}

impl FirstbaseDownloader {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new("https://id.gs1.ch/01/07612345000961")?,
        })
    }

    /// A valid firstbase export is a non-empty CSV.  When GS1 is unavailable
    /// the GetFirstbaseHealthcare endpoint answers with an HTML error page
    /// ("403 - Forbidden: Access is denied", as it did for weeks in July
    /// 2026) — sometimes with a 200 status.  Writing that body over
    /// `downloads/firstbase.csv` destroys the last-good copy and silently
    /// drops every NONPHARMA article from the -b feed, so reject non-CSV
    /// bodies before touching the file.
    /// Port of `Oddb2xml::FirstbaseDownloader#firstbase_csv?` (oddb2xml 3.0.29).
    pub fn is_firstbase_csv(body: &[u8]) -> bool {
        let head = String::from_utf8_lossy(&body[..body.len().min(512)]);
        let head = head
            .trim_start_matches('\u{feff}')
            .trim()
            .to_lowercase();
        if head.is_empty() {
            return false;
        }
        if head.starts_with("<!doctype") || head.starts_with("<html") || head.starts_with("<?xml") {
            return false;
        }
        if head.contains("403 - forbidden") || head.contains("access is denied") {
            return false;
        }
        true
    }

    pub fn download(&self) -> Result<PathBuf> {
        let path = util::downloads_dir().join("firstbase.csv");
        let cached = fs::metadata(&path).ok().map(|m| m.len()).filter(|n| *n > 0);

        // Price-increment / Artikelstamm runs (--skip-download) reuse the
        // cached CSV rather than pulling 150 MB from GS1 again.  Do NOT skip
        // merely because the file exists — the deploy seeds a last-good copy
        // so a GS1 outage cannot blank the feed, and a downloading run must
        // still try for fresh data so a recovered GS1 refreshes it.
        if let Some(n) = cached {
            if util::skip_download_flag() {
                util::log(format!(
                    "FirstbaseDownloader: --skip-download, reusing cached {} ({n} bytes)",
                    path.display()
                ));
                return Ok(path);
            }
        }

        let _ = fs::create_dir_all(util::downloads_dir());
        util::log(format!("download_as firstbase.csv from {}", self.base.url));
        let fetched = fetch_bytes(&self.base.client, &self.base.url, Path::new("firstbase.csv"));

        match fetched {
            Ok(body) if Self::is_firstbase_csv(&body) => {
                fs::write(&path, &body)
                    .with_context(|| format!("writing {}", path.display()))?;
                util::log(format!(
                    "FirstbaseDownloader: fetched fresh firstbase.csv ({} bytes)",
                    body.len()
                ));
                Ok(path)
            }
            // 403 / blocked / unreachable / HTML error page: keep whatever is
            // already there (e.g. the last-good copy) rather than truncating it.
            other => {
                let why = match &other {
                    Ok(body) => format!("GS1 returned no CSV ({} bytes)", body.len()),
                    Err(e) => format!("download failed ({e:#})"),
                };
                match cached {
                    Some(n) => {
                        util::log(format!(
                            "FirstbaseDownloader: {why}; keeping existing {} ({n} bytes)",
                            path.display()
                        ));
                        Ok(path)
                    }
                    None => anyhow::bail!("FirstbaseDownloader: {why} and no cached firstbase.csv to fall back to"),
                }
            }
        }
    }
}

/// Unpack a single entry matching `needle` from `zip_path` into
/// `downloads/` and return the UTF-8 text.
pub fn read_xml_from_zip(zip_path: &Path, needle: &str) -> Result<String> {
    let f = File::open(zip_path)
        .with_context(|| format!("opening zip {}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(f)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_string();
        if name.contains(needle) {
            let mut buf = String::new();
            entry.read_to_string(&mut buf)?;
            let basename = Path::new(&name)
                .file_name()
                .unwrap_or(Path::new(needle).as_os_str());
            let dest = util::downloads_dir().join(basename);
            let _ = fs::create_dir_all(util::downloads_dir());
            if let Err(e) = fs::write(&dest, &buf) {
                util::log(format!("failed to cache unzipped {}: {e}", dest.display()));
            }
            return Ok(buf);
        }
    }
    anyhow::bail!(
        "no entry matching '{}' in {}",
        needle,
        zip_path.display()
    )
}

// -----------------------------------------------------------------
// Swissmedic packages.xlsx / orphan.xlsx
// -----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwissmedicKind {
    Package,
    Orphan,
}

/// Swissmedic's lists of authorised packages and of orphan drugs.
///
/// Swissmedic moved to a new website on 01.12.2026: the old listing page
/// `/swissmedic/de/home/services/listen_neu.html` answers 404, the lists hang
/// off [`SWISSMEDIC_LISTING_URL`] and are linked by file name
/// (`zugelassene-packungen-ham_de_fr.<hash>.xlsx`) instead of "Zugelassene
/// Packungen". The hash changes with every update, so the link is still read
/// off the page.
///
/// The new site published both lists dated 28.02.2026 while the old one had
/// served 31.10.2026. Every download is therefore checked for its
/// "Stand / Etat au" date: with `RUST2XML_LAST_GOOD_DIR` set the newest list
/// seen is kept there, and a download dated earlier, a failed download or a
/// missing link fall back to it; without it an old list only warns. Same rules
/// as oddb2xml 3.0.37 (`ODDB2XML_LAST_GOOD_DIR`).
pub struct SwissmedicDownloader {
    pub base: BaseDownloader,
    pub kind: SwissmedicKind,
    pub listing_url: String,
}

pub const SWISSMEDIC_LISTING_URL: &str = "https://www.swissmedic.ch/de/therapeutic-products-lists-data/listen-und-verzeichnisse/verzeichnisse-humanarzneimittel.html";
const SWISSMEDIC_STALE_DAYS: i64 = 62;

/// The "Stand / Etat au: dd.mm.yyyy" date in a Swissmedic list's header.
pub fn swissmedic_stand(xlsx: &[u8]) -> Option<chrono::NaiveDate> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(xlsx)).ok()?;
    let mut strings = String::new();
    archive
        .by_name("xl/sharedStrings.xml")
        .ok()?
        .read_to_string(&mut strings)
        .ok()?;
    let re = regex::Regex::new(r"Stand\s*/\s*[EÉ]tat au:?\s*(\d{1,2})\.(\d{1,2})\.(\d{4})").unwrap();
    let c = re.captures(&strings)?;
    chrono::NaiveDate::from_ymd_opt(c[3].parse().ok()?, c[2].parse().ok()?, c[1].parse().ok()?)
}

/// The list's link on the listing page: by file name, else by the old link text.
pub fn find_swissmedic_link(html: &str, kind: SwissmedicKind) -> Option<String> {
    let doc = scraper::Html::parse_document(html);
    let anchor_sel = scraper::Selector::parse("a[href]").unwrap();
    let (file, text) = match kind {
        SwissmedicKind::Package => ("zugelassene-packungen-ham", "Zugelassene Packungen"),
        SwissmedicKind::Orphan => ("liste-orphandrug", "Humanarzneimittel mit Status Orphan Drug"),
    };
    let anchors: Vec<_> = doc.select(&anchor_sel).collect();
    let href = anchors
        .iter()
        .filter_map(|a| a.value().attr("href"))
        .find(|h| {
            let l = h.to_lowercase();
            l.contains(file) && l.contains(".xls")
        })
        .or_else(|| {
            anchors
                .iter()
                .find(|a| a.text().collect::<String>().contains(text))
                .and_then(|a| a.value().attr("href"))
        })?;
    Some(if href.starts_with("http") {
        href.to_string()
    } else {
        format!("https://www.swissmedic.ch{href}")
    })
}

impl SwissmedicDownloader {
    pub fn new(kind: SwissmedicKind) -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new("")?,
            kind,
            listing_url: SWISSMEDIC_LISTING_URL.into(),
        })
    }

    fn fname(&self) -> &'static str {
        match self.kind {
            SwissmedicKind::Package => "swissmedic_package.xlsx",
            SwissmedicKind::Orphan => "swissmedic_orphan.xlsx",
        }
    }

    fn label(&self) -> &'static str {
        match self.kind {
            SwissmedicKind::Package => "package",
            SwissmedicKind::Orphan => "orphan",
        }
    }

    fn last_good(&self) -> Option<PathBuf> {
        std::env::var("RUST2XML_LAST_GOOD_DIR")
            .ok()
            .filter(|d| !d.is_empty())
            .map(|d| PathBuf::from(d).join(self.fname()))
    }

    /// Fetch the list, or why not.
    fn fetch(&self) -> Result<(String, Vec<u8>)> {
        let html = self
            .base
            .client
            .get(&self.listing_url)
            .send()
            .and_then(|r| r.error_for_status())
            .with_context(|| format!("GET {}", self.listing_url))?
            .text()?;
        let url = find_swissmedic_link(&html, self.kind).with_context(|| {
            format!("no link to the {} list on {}", self.label(), self.listing_url)
        })?;
        let mut last_err = None;
        for _ in 0..3 {
            match fetch_bytes(&self.base.client, &url, Path::new(self.fname())) {
                Ok(buf) if buf.starts_with(b"PK") && zip::ZipArchive::new(std::io::Cursor::new(&buf)).is_ok() => {
                    return Ok((url, buf))
                }
                Ok(buf) => last_err = Some(anyhow::anyhow!("{url}: not an xlsx ({} bytes)", buf.len())),
                Err(e) => last_err = Some(e),
            }
            std::thread::sleep(Duration::from_secs(5));
        }
        Err(last_err.unwrap())
    }

    pub fn download(&self) -> Result<PathBuf> {
        let path = util::downloads_dir().join(self.fname());
        if util::skip_download_cached(&path) {
            return Ok(path);
        }
        let _ = fs::create_dir_all(util::downloads_dir());
        let kept = self.last_good();
        let kept_bytes = kept.as_ref().and_then(|k| fs::read(k).ok());
        let kept_stand = kept_bytes.as_deref().and_then(swissmedic_stand);
        let use_kept = |reason: String| -> Result<PathBuf> {
            match (&kept_bytes, &kept) {
                (Some(b), Some(k)) => {
                    fs::write(&path, b)?;
                    eprintln!(
                        "rust2xml: Swissmedic {} list: {reason}; using the last good copy dated {} ({})",
                        self.label(),
                        kept_stand.map(|d| d.to_string()).unwrap_or_else(|| "?".into()),
                        k.display()
                    );
                    Ok(path.clone())
                }
                _ => anyhow::bail!("Swissmedic {} list: {reason}", self.label()),
            }
        };
        let (url, buf) = match self.fetch() {
            Ok(x) => x,
            Err(e) => return use_kept(format!("download failed: {e:#}")),
        };
        let stand = swissmedic_stand(&buf);
        if let (Some(s), Some(k)) = (stand, kept_stand) {
            if s < k {
                return use_kept(format!("{url} is dated {s}, older than the last good copy"));
            }
        }
        fs::write(&path, &buf).with_context(|| format!("writing {}", path.display()))?;
        if let (Some(k), Some(_)) = (&kept, stand) {
            if let Some(dir) = k.parent() {
                let _ = fs::create_dir_all(dir);
            }
            fs::write(k, &buf).with_context(|| format!("writing {}", k.display()))?;
        }
        match stand {
            None => eprintln!("rust2xml: Swissmedic {} list {url} carries no readable Stand date", self.label()),
            Some(s) => {
                let age = (chrono::Local::now().date_naive() - s).num_days();
                if age > SWISSMEDIC_STALE_DAYS {
                    eprintln!("rust2xml: Swissmedic {} list {url} is dated {s}, {age} days old", self.label());
                }
                util::log(format!("Swissmedic {} list dated {s}", self.label()));
            }
        }
        Ok(path)
    }
}

#[cfg(test)]
mod swissmedic_tests {
    use super::*;

    const PAGE: &str = r#"<a href="/de/x.html">Listen und Verzeichnisse</a>
        <a href="/dam/jcr:8a79/erweiterte-arzneimittelliste-ham_de_fr.e710.xlsx">erweiterte-arzneimittelliste-ham_de_fr XLSX 2 MB</a>
        <a href="/dam/jcr:4ae7/zugelassene-packungen-ham_de_fr.ea30.xlsx">zugelassene-packungen-ham_de_fr XLSX 3 MB</a>
        <a href="/dam/jcr:4366/liste-orphandrug-internet_de_fr.33c6.xlsx">liste-orphandrug-internet_de_fr XLSX 335 KB</a>"#;

    #[test]
    fn finds_lists_by_file_name_on_the_new_site() {
        assert_eq!(
            find_swissmedic_link(PAGE, SwissmedicKind::Package).unwrap(),
            "https://www.swissmedic.ch/dam/jcr:4ae7/zugelassene-packungen-ham_de_fr.ea30.xlsx"
        );
        assert!(find_swissmedic_link(PAGE, SwissmedicKind::Orphan).unwrap().contains("liste-orphandrug"));
    }

    #[test]
    fn finds_lists_by_link_text_on_the_old_site() {
        let old = r#"<a href="/dam/swissmedic/a.xlsx">Zugelassene Packungen</a>"#;
        assert_eq!(
            find_swissmedic_link(old, SwissmedicKind::Package).unwrap(),
            "https://www.swissmedic.ch/dam/swissmedic/a.xlsx"
        );
    }

    #[test]
    fn reads_the_stand_date() {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            zip.start_file("xl/sharedStrings.xml", zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all("<sst><si><t>Stand / État au: 28.02.2026</t></si></sst>".as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        assert_eq!(swissmedic_stand(buf.get_ref()), chrono::NaiveDate::from_ymd_opt(2026, 2, 28));
    }
}

// -----------------------------------------------------------------
// Migel non-pharma.xls (legacy — optional)
// -----------------------------------------------------------------

pub struct MigelDownloader {
    pub base: BaseDownloader,
}

impl MigelDownloader {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new(
                "https://github.com/zdavatz/oddb2xml_files/raw/master/NON-Pharma.xls",
            )?,
        })
    }

    pub fn download(&self) -> Result<PathBuf> {
        let path = util::downloads_dir().join("rust2xml_nonpharma.xls");
        download_as(&self.base.client, &self.base.url, &path)?;
        Ok(path)
    }
}

// -----------------------------------------------------------------
// ZurRose transfer.dat via FTP + ZIP.
// -----------------------------------------------------------------

pub struct ZurroseDownloader {
    pub base: BaseDownloader,
}

impl ZurroseDownloader {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new("http://pillbox.oddb.org/TRANSFER.ZIP")?,
        })
    }

    /// Fetch TRANSFER.ZIP, unzip `transfer.dat` into `downloads/` and
    /// return its text re-encoded as UTF-8.  Matches the Ruby
    /// `ZurroseDownloader`'s `File.open(dest, "r:iso-8859-1:utf-8").read`.
    pub fn download(&self) -> Result<String> {
        let zip_path = util::work_dir().join("transfer.zip");
        download_as(&self.base.client, &self.base.url, &zip_path)?;
        let f = File::open(&zip_path)?;
        let mut archive = zip::ZipArchive::new(f)?;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let name = entry.name().to_string();
            if !name.to_lowercase().contains("transfer.dat") {
                continue;
            }
            let mut raw: Vec<u8> = Vec::new();
            entry.read_to_end(&mut raw)?;
            let dest = util::downloads_dir().join("transfer.dat");
            let _ = fs::write(&dest, &raw);
            // ISO-8859-1 → UTF-8 conversion.
            let (cow, _, _) = encoding_rs::WINDOWS_1252.decode(&raw);
            return Ok(cow.into_owned());
        }
        anyhow::bail!("TRANSFER.ZIP did not contain transfer.dat")
    }
}

// -----------------------------------------------------------------
// SwissmedicInfo (Fachinfo) — the Mechanize form flow for the
// http://download.swissmedicinfo.ch accept screen.  Ports
// `SwissmedicInfoDownloader` in downloader.rb.
// -----------------------------------------------------------------

pub struct SwissmedicInfoDownloader {
    pub base: BaseDownloader,
}

impl SwissmedicInfoDownloader {
    pub fn new() -> Result<Self> {
        Ok(Self {
            base: BaseDownloader::new(
                "http://download.swissmedicinfo.ch/Accept.aspx?ReturnUrl=%2f",
            )?,
        })
    }

    /// Two-step form submission on the Swissmedic Accept page.
    ///
    /// The Ruby version uses `Mechanize.form_with(id: 'Form1')` + button
    /// click twice; we parse the hidden fields and replay the POST.
    pub fn download(&self) -> Result<String> {
        let dest_zip = util::downloads_dir().join("swissmedic_info.zip");
        if dest_zip.exists() && util::skip_download_flag() {
            let xml = read_xml_from_zip(&dest_zip, "AipsDownload_")?;
            return Ok(xml);
        }

        let mut current_url = self.base.url.clone();
        for step in 0..2 {
            let html = self.base.client.get(&current_url).send()?.text()?;
            let doc = scraper::Html::parse_document(&html);
            let form_sel = scraper::Selector::parse("form#Form1").unwrap();
            let form = match doc.select(&form_sel).next() {
                Some(f) => f,
                None => anyhow::bail!("Form1 not found at step {step}"),
            };
            let action = form
                .value()
                .attr("action")
                .unwrap_or_else(|| self.base.url.as_str())
                .to_string();
            let input_sel = scraper::Selector::parse("input[type=hidden]").unwrap();
            let mut form_fields: Vec<(String, String)> = Vec::new();
            for inp in form.select(&input_sel) {
                if let (Some(n), Some(v)) = (
                    inp.value().attr("name"),
                    inp.value().attr("value"),
                ) {
                    form_fields.push((n.to_string(), v.to_string()));
                }
            }
            let btn_name = if step == 0 {
                "ctl00$MainContent$btnOK"
            } else {
                "ctl00$MainContent$BtnYes"
            };
            form_fields.push((btn_name.to_string(), "on".to_string()));
            let resp = self.base.client.post(&action).form(&form_fields).send()?;
            if step == 1 {
                let bytes = resp.bytes()?;
                fs::write(&dest_zip, &bytes)?;
            } else {
                current_url = resp.url().to_string();
            }
        }

        read_xml_from_zip(&dest_zip, "AipsDownload_")
    }
}

// -----------------------------------------------------------------
// Medregbm companies/persons — served behind NTLM.
// -----------------------------------------------------------------

pub struct MedregbmDownloader {
    pub base: BaseDownloader,
    pub kind: MedregKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MedregKind {
    Company,
    Person,
}

impl MedregbmDownloader {
    pub fn new(kind: MedregKind) -> Result<Self> {
        let action = match kind {
            MedregKind::Company => "CreateExcelListBetriebs",
            MedregKind::Person => "CreateExcelListMedizinalPersons",
        };
        let url = format!("https://www.medregbm.admin.ch/Publikation/{action}");
        Ok(Self {
            base: BaseDownloader::new(url)?,
            kind,
        })
    }

    pub fn download(&self) -> Result<String> {
        let fname = match self.kind {
            MedregKind::Company => "medregbm_company.txt",
            MedregKind::Person => "medregbm_person.txt",
        };
        let path = util::downloads_dir().join(fname);
        let bytes = download_as(&self.base.client, &self.base.url, &path)?;
        let (cow, _, _) = encoding_rs::WINDOWS_1252.decode(&bytes);
        Ok(cow.into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Point work_dir/downloads_dir at a temp dir for the duration of a test
    /// and put the previous globals back afterwards (also on panic).
    struct DirGuard {
        saved: util::GlobalOptions,
        _tmp: tempfile::TempDir,
        dir: PathBuf,
    }

    impl DirGuard {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().to_path_buf();
            let saved = util::global_options();
            util::save_options(util::GlobalOptions {
                work_dir: dir.clone(),
                downloads_dir: dir.clone(),
                ..saved.clone()
            });
            Self { saved, _tmp: tmp, dir }
        }
    }

    impl Drop for DirGuard {
        fn drop(&mut self) {
            util::save_options(self.saved.clone());
        }
    }

    /// Serve one canned HTTP/1.1 response on an ephemeral port; returns its URL.
    /// Stands in for GS1 answering 200 with an error page instead of the CSV.
    fn serve_once(body: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/firstbase.csv", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let mut req = [0u8; 1024];
                let _ = sock.read(&mut req);
                let _ = sock.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = sock.flush();
            }
        });
        url
    }

    const GOOD_CSV: &str = "Gtin,TradeItemDescription_DE\n7612345000961,Testartikel\n";

    #[test]
    #[serial_test::serial]
    fn firstbase_keeps_the_last_good_csv_when_gs1_is_unreachable() {
        let g = DirGuard::new();
        let cached = g.dir.join("firstbase.csv");
        fs::write(&cached, GOOD_CSV).unwrap();

        // Port 1 refuses instantly — stands in for a 403 / blocked / dead GS1.
        let dl = FirstbaseDownloader {
            base: BaseDownloader::new("http://127.0.0.1:1/firstbase.csv").unwrap(),
        };
        let path = dl.download().expect("a failed fetch must fall back to the cache");

        assert_eq!(path, cached);
        assert_eq!(
            fs::read_to_string(&cached).unwrap(),
            GOOD_CSV,
            "the last-good CSV must survive a failed download untouched"
        );
    }

    #[test]
    #[serial_test::serial]
    fn firstbase_does_not_overwrite_the_cache_with_an_error_page() {
        let g = DirGuard::new();
        let cached = g.dir.join("firstbase.csv");
        fs::write(&cached, GOOD_CSV).unwrap();

        let dl = FirstbaseDownloader {
            base: BaseDownloader::new(serve_once("403 - Forbidden: Access is denied.")).unwrap(),
        };
        let path = dl.download().expect("an error page must fall back to the cache");

        assert_eq!(path, cached);
        assert_eq!(
            fs::read_to_string(&cached).unwrap(),
            GOOD_CSV,
            "a 200-with-error-page must not truncate the cached CSV"
        );
    }

    #[test]
    #[serial_test::serial]
    fn firstbase_writes_a_fresh_csv_over_the_cache() {
        let g = DirGuard::new();
        let cached = g.dir.join("firstbase.csv");
        fs::write(&cached, "Gtin,TradeItemDescription_DE\n1,stale\n").unwrap();

        let dl = FirstbaseDownloader {
            base: BaseDownloader::new(serve_once(GOOD_CSV)).unwrap(),
        };
        dl.download().expect("a valid CSV must be stored");

        assert_eq!(fs::read_to_string(&cached).unwrap(), GOOD_CSV);
    }

    #[test]
    #[serial_test::serial]
    fn firstbase_errors_when_it_fails_with_no_cache_to_fall_back_on() {
        let _g = DirGuard::new();
        let dl = FirstbaseDownloader {
            base: BaseDownloader::new("http://127.0.0.1:1/firstbase.csv").unwrap(),
        };
        assert!(dl.download().is_err(), "no CSV and no cache is a real failure");
    }

    #[test]
    fn firstbase_csv_accepts_a_real_export() {
        // The live GS1 body starts with a UTF-8 BOM followed by the header.
        let body = "\u{feff}Gtin,TargetMarketCountryCode,InformationProviderGln\n\
                    7612345000961,756,7612345000015\n";
        assert!(FirstbaseDownloader::is_firstbase_csv(body.as_bytes()));
    }

    #[test]
    fn firstbase_csv_rejects_the_gs1_error_page() {
        for body in [
            "",
            "   \n",
            "<!DOCTYPE html><html><body>oops</body></html>",
            "<html><head><title>403</title></head></html>",
            "<?xml version=\"1.0\"?><error/>",
            "403 - Forbidden: Access is denied.",
            "Access is denied.",
        ] {
            assert!(
                !FirstbaseDownloader::is_firstbase_csv(body.as_bytes()),
                "should have rejected {body:?}"
            );
        }
    }
}
