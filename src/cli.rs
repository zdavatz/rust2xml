//! Pipeline orchestration — port of `lib/oddb2xml/cli.rb`.
//!
//! Downloads data sources in parallel, runs each through its extractor,
//! hands the normalized maps to `Builder`, writes each output file
//! into the current working directory, optionally compresses the
//! bundle.  Mirrors the Ruby `Cli#run` method.

use crate::builder::{Builder, Inputs};
use crate::compressor::{CompressExt, Compressor};
use crate::downloader::{self, SwissmedicKind};
use crate::extractor::{
    BagXmlExtractor, EphaExtractor, FirstbaseExtractor, LppvExtractor,
    RefdataExtractor,
    swissmedic::{SwissmedicExtractor, SwissmedicKind as ExtKind},
    ZurroseExtractor,
};
use crate::fhir_support::{FhirDownloader, FhirExtractor, DEFAULT_FHIR_URL};
use crate::options::{Format, Options};
use crate::util;
use anyhow::{Context, Result};
use rayon::prelude::*;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

pub struct Cli {
    pub opts: Options,
}

impl Cli {
    pub fn new(opts: Options) -> Self {
        Self { opts }
    }

    /// Run the same download/extract pipeline as `run()`, writing the
    /// result into a SQLite database at `sqlite_path` *and* emitting
    /// the usual XML files into `~/rust2xml/xml/`.  Used by the GUI
    /// binary.
    pub fn run_to_sqlite(self, sqlite_path: &std::path::Path) -> Result<()> {
        util::save_options(util::GlobalOptions {
            skip_download: self.opts.skip_download,
            log: self.opts.log,
            work_dir: util::home_data_root(),
            downloads_dir: util::home_downloads_dir(),
        });
        let _ = fs::create_dir_all(util::downloads_dir());

        util::progress(0.02, "Starting pipeline");
        let inputs = self.collect_inputs()?;
        util::progress(0.85, "Building records");
        let b = Builder::new(self.opts.clone(), inputs);
        util::progress(0.92, "Writing SQLite database");
        crate::sqlite_export::write_sqlite(&b, sqlite_path)?;

        // GUI runs leave the same XML files in ~/rust2xml/xml/ as the
        // CLI does — the seven oddb_*.xml outputs plus, for the
        // Artikelstamm modes, the Elexis XML + companion CSV.
        util::progress(0.95, "Writing XML files");
        for path in self.write_xml_files(&b)? {
            util::log(format!("XML written: {}", path.display()));
        }
        util::progress(1.0, "Done");
        Ok(())
    }

    /// Write the standard oddb XML outputs — and, when
    /// `opts.artikelstamm` is set, the Elexis Artikelstamm XML +
    /// companion CSV — into `~/rust2xml/xml/`.  Shared by `run()`
    /// (Format::Xml) and `run_to_sqlite()`.
    fn write_xml_files(&self, b: &Builder) -> Result<Vec<PathBuf>> {
        type BuildFn = fn(&Builder) -> Result<String>;
        let mut jobs: Vec<(&str, BuildFn)> = vec![
            ("oddb_product.xml", Builder::build_product),
            ("oddb_article.xml", Builder::build_article),
            ("oddb_substance.xml", Builder::build_substance),
            ("oddb_limitation.xml", Builder::build_limitation),
            ("oddb_interaction.xml", Builder::build_interaction),
            ("oddb_code.xml", Builder::build_code),
        ];
        if self.opts.calc || self.opts.extended {
            jobs.push(("oddb_calc.xml", Builder::build_calc));
        }
        let xml_dir = util::home_xml_dir();
        let mut outputs: Vec<PathBuf> = jobs
            .par_iter()
            .map(|(name, task)| {
                let xml = task(b)?;
                let path = xml_dir.join(*name);
                fs::write(&path, xml)
                    .with_context(|| format!("writing {}", path.display()))?;
                Ok(path)
            })
            .collect::<Result<Vec<PathBuf>>>()?;

        // Elexis Artikelstamm v6 (+ companion CSV) for `--artikelstamm`.
        // Bespoke three-section shape.  v6 (default) plus, when
        // --artikelstamm-v5 is set, the legacy v5 (no <ARTSL>).
        if self.opts.artikelstamm {
            let mut versions: Vec<u8> = vec![6];
            if self.opts.artikelstamm_v5 {
                versions.push(5);
            }
            for version in versions {
                let xml = b.build_artikelstamm(version)?;
                let xml_path = xml_dir.join(format!("artikelstamm_v{version}.xml"));
                fs::write(&xml_path, xml)
                    .with_context(|| format!("writing {}", xml_path.display()))?;
                outputs.push(xml_path);

                let csv = b.artikelstamm_csv();
                let csv_path = xml_dir.join(format!("artikelstamm_v{version}.csv"));
                fs::write(&csv_path, csv)
                    .with_context(|| format!("writing {}", csv_path.display()))?;
                outputs.push(csv_path);
            }
        }
        Ok(outputs)
    }

    pub fn run(self) -> Result<Vec<PathBuf>> {
        // Push options into the global holder so util::log / skip_download
        // work exactly as their Ruby counterparts.  All output paths
        // anchor on `~/rust2xml/` (`util::home_data_root()`) so the
        // sandboxed Mac App Store build writes into its container and
        // every other build leaves files in one predictable folder.
        util::save_options(util::GlobalOptions {
            skip_download: self.opts.skip_download,
            log: self.opts.log,
            work_dir: util::home_data_root(),
            downloads_dir: util::home_downloads_dir(),
        });
        let _ = fs::create_dir_all(util::downloads_dir());

        let inputs = self.collect_inputs()?;
        let b = Builder::new(self.opts.clone(), inputs);

        let mut outputs: Vec<PathBuf> = Vec::new();

        match self.opts.format {
            Format::Xml => {
                outputs.extend(self.write_xml_files(&b)?);
            }
            Format::Dat => {
                let path = util::home_xml_dir().join("oddb.dat");
                fs::write(&path, b.build_dat())?;
                outputs.push(path);
            }
        }

        // Optional BAG Indikationscode XLSX export.  Independent of
        // the XML/DAT output target; runs against the same Builder.
        if let Some(path) = self.opts.indc_xlsx.as_deref() {
            let xlsx_path = std::path::PathBuf::from(path);
            let n = crate::indc_xlsx::write_indc_xlsx(&b, &xlsx_path)?;
            util::log(format!(
                "indc-xlsx: wrote {} rows to {}",
                n,
                xlsx_path.display()
            ));
            outputs.push(xlsx_path);
        }

        // Optional compression.
        if let Some(ext) = self.opts.compress_ext.as_deref() {
            if let Some(ce) = CompressExt::from_str(ext) {
                let mut c = Compressor::new("oddb", self.opts.format, Some(ce));
                c.contents = outputs.clone();
                c.finalize().context("compressing outputs")?;
                // Compressor removes the originals on success.
                outputs.clear();
                outputs.push(c.compress_file().to_path_buf());
            }
        }

        // Optional SQLite database (`--sqlite PATH`): the same tables the
        // GUI writes plus the search table of `rust2xml-web`.  Written to
        // `PATH.neu` and renamed, so a running search server never opens
        // a half-written file.
        if let Some(path) = self.opts.sqlite.as_deref() {
            let path = std::path::PathBuf::from(path);
            let tmp = path.with_extension("sqlite.neu");
            let _ = fs::remove_file(&tmp);
            crate::sqlite_export::write_sqlite(&b, &tmp)?;
            crate::sqlite_export::add_search_table(&tmp)?;
            fs::rename(&tmp, &path)
                .with_context(|| format!("renaming {} to {}", tmp.display(), path.display()))?;
            util::log(format!("sqlite: wrote {}", path.display()));
            outputs.push(path);
        }

        Ok(outputs)
    }

    /// Download + extract every source this run needs.  Threaded — each
    /// source is independent until the builder consumes them all.
    fn collect_inputs(&self) -> Result<Inputs> {
        let inputs = Mutex::new(Inputs::default());

        // Describe each job as a labelled closure that mutates `inputs`.
        // The label feeds the GUI progress bar.
        type Job = Box<dyn Fn(&Mutex<Inputs>) -> Result<()> + Send + Sync>;
        let mut jobs: Vec<(&'static str, Job)> = Vec::new();

        let use_fhir = self.opts.fhir;
        let fhir_url = self.opts.fhir_url.clone();

        if use_fhir {
            let url = fhir_url.unwrap_or_else(|| DEFAULT_FHIR_URL.to_string());
            jobs.push(("BAG (FHIR de/fr/it)", Box::new(move |store: &Mutex<Inputs>| {
                // Download + extract de/fr/it in parallel.  Failures on fr/it
                // are logged but ignored; the run still completes from de.
                let mut langs: Vec<(&'static str, String)> =
                    vec![("de", url.clone())];
                for lang in ["fr", "it"] {
                    let lang_url = url.replace("-de.ndjson", &format!("-{lang}.ndjson"));
                    if lang_url != url {
                        langs.push((lang, lang_url));
                    }
                }

                let results: Vec<(&'static str, Result<_>)> = langs
                    .par_iter()
                    .map(|(lang, lang_url)| {
                        let lang = *lang;
                        let res = (|| {
                            let dl = FhirDownloader::new(lang_url.clone())?;
                            let body = dl.download()?;
                            let ext = if lang == "de" {
                                FhirExtractor::new(body)
                            } else {
                                FhirExtractor::new_with_lang(body, lang)
                            };
                            ext.to_hash()
                        })();
                        (lang, res)
                    })
                    .collect();

                let mut bag = None;
                let mut translations = Vec::new();
                for (lang, res) in results {
                    match res {
                        Ok(h) if lang == "de" => bag = Some(h),
                        Ok(h) => translations.push(h),
                        Err(e) => util::log(format!("FHIR {lang} failed: {e}")),
                    }
                }
                let mut bag = bag.ok_or_else(|| {
                    anyhow::anyhow!("FHIR de bundle download/extract failed")
                })?;
                for translation in translations {
                    crate::fhir_support::merge_translations(&mut bag, translation);
                }

                store.lock().unwrap().bag.extend(bag);
                Ok(())
            })));
        } else {
            jobs.push(("BAG XMLPublications", Box::new(|store: &Mutex<Inputs>| {
                let d = downloader::BagXmlDownloader::new()?;
                let xml = d.download()?;
                let e = BagXmlExtractor::new(xml);
                let bag = e.to_hash()?;
                store.lock().unwrap().bag.extend(bag);
                Ok(())
            })));
        }

        jobs.push(("Refdata Articles", Box::new(|store: &Mutex<Inputs>| {
            let d = downloader::RefdataDownloader::new()?;
            let xml = d.download()?;
            let pharma = RefdataExtractor::new(xml.clone(), "PHARMA").to_hash()?;
            let non = RefdataExtractor::new(xml, "NONPHARMA").to_hash()?;
            let mut s = store.lock().unwrap();
            s.refdata_pharma.extend(pharma);
            s.refdata_nonpharma.extend(non);
            Ok(())
        })));

        jobs.push(("EPha interactions", Box::new(|store: &Mutex<Inputs>| {
            let d = downloader::EphaDownloader::new()?;
            let bytes = d.download()?;
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let v = EphaExtractor::new(text).to_vec();
            store.lock().unwrap().epha_interactions.extend(v);
            Ok(())
        })));

        jobs.push(("LPPV list", Box::new(|store: &Mutex<Inputs>| {
            let d = downloader::LppvDownloader::new()?;
            let bytes = d.download()?;
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let h = LppvExtractor::new(text).to_hash();
            store.lock().unwrap().lppv_ean13s.extend(h);
            Ok(())
        })));

        // Weleda / WALA Kapitel-70 SL recovery (issue #121): SL flag + BAG group
        // price for complementary medicines missing from the FHIR feed. Needed
        // by the Artikelstamm and the -e/-b article feeds. Each CSV falls back
        // to its bundled copy when the live download is unavailable.
        if self.opts.artikelstamm || self.opts.extended || self.opts.firstbase {
            jobs.push(("Weleda/WALA SL prices", Box::new(|store: &Mutex<Inputs>| {
                fn fetch(dl: Result<Vec<u8>>, bundled: &str) -> String {
                    match dl {
                        Ok(b) if !b.is_empty() => String::from_utf8_lossy(&b).into_owned(),
                        _ => bundled.to_string(),
                    }
                }
                let weleda = fetch(
                    downloader::WeledaDownloader::new().and_then(|d| d.download()),
                    crate::weleda_sl::BUNDLED_WELEDA,
                );
                let wala = fetch(
                    downloader::WalaDownloader::new().and_then(|d| d.download()),
                    crate::weleda_sl::BUNDLED_WALA,
                );
                let prices = fetch(
                    downloader::BagSlGroupPricesDownloader::new().and_then(|d| d.download()),
                    crate::weleda_sl::BUNDLED_BAG_SL_GROUP_PRICES,
                );
                let map = crate::weleda_sl::load(&weleda, &wala, &prices);
                store.lock().unwrap().weleda_sl.extend(map);
                Ok(())
            })));
        }

        // -r/--rogger: preferred German article names from the "Rogger
        // Mediliste" Google Sheet.  An unusable download (offline, sheet no
        // longer link-shared → HTML sign-in page) falls back to the bundled
        // data/rogger_liste.csv, so this job never fails the run.
        if self.opts.rogger {
            jobs.push(("Rogger Mediliste", Box::new(|store: &Mutex<Inputs>| {
                let downloaded = downloader::RoggerDownloader::new()
                    .and_then(|d| d.download())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .map_err(|e| {
                        crate::util::log(format!(
                            "RoggerNames: download of rogger_liste.csv failed ({e})"
                        ));
                        e
                    })
                    .ok();
                let map = crate::rogger_names::load(downloaded.as_deref());
                store.lock().unwrap().rogger_names.extend(map);
                Ok(())
            })));
        }

        // Swissmedic packages.xlsx — supplies GTIN, PRODNO, IT,
        // PackGrSwissmedic, EinheitSwissmedic, SubstanceSwissmedic,
        // CompositionSwissmedic per no8.
        jobs.push(("Swissmedic packages.xlsx", Box::new(|store: &Mutex<Inputs>| {
            let d = downloader::SwissmedicDownloader::new(SwissmedicKind::Package)?;
            let path = d.download()?;
            let e = SwissmedicExtractor::new(&path, ExtKind::Package);
            let h = e.to_hash()?;
            store.lock().unwrap().swissmedic_packages.extend(h);
            Ok(())
        })));

        // Firstbase GS1 CSV — non-pharma items published by GS1 CH.
        if self.opts.firstbase {
            jobs.push(("Firstbase GS1 CSV", Box::new(|store: &Mutex<Inputs>| {
                let d = downloader::FirstbaseDownloader::new()?;
                let path = d.download()?;
                let h = FirstbaseExtractor::new(&path).to_hash()?;
                store.lock().unwrap().firstbase.extend(h);
                Ok(())
            })));
        }

        // ZurRose transfer.dat — supplies PHAR / PRICE / VAT / VDAT.
        let want_zurrose = self.opts.price.is_some()
            || self.opts.extended
            || self.opts.artikelstamm
            || self.opts.percent.is_some();
        if want_zurrose {
            let transfer_dat_path = self.opts.transfer_dat.clone();
            jobs.push(("ZurRose transfer.dat", Box::new(move |store: &Mutex<Inputs>| {
                let text = if let Some(path) = &transfer_dat_path {
                    // Operator passed a path — read it as ISO-8859 and decode.
                    let bytes = fs::read(path)
                        .with_context(|| format!("reading {path}"))?;
                    let (cow, _, _) = encoding_rs::WINDOWS_1252.decode(&bytes);
                    cow.into_owned()
                } else {
                    let d = downloader::ZurroseDownloader::new()?;
                    d.download()?
                };
                let e = ZurroseExtractor::new(text, true, false);
                let h = e.to_hash();
                store.lock().unwrap().zurrose.extend(h);
                Ok(())
            })));
        }

        // Run the jobs in parallel.  Any single failure is logged but
        // does not abort the whole run — matches the Ruby behaviour of
        // warning and pressing on.  Progress: 5%–82% across the parallel
        // job set, leaving headroom for builder + sqlite write.
        let total = jobs.len() as f32;
        let done_counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        util::progress(0.05, format!("Starting {} parallel sources", jobs.len()));
        jobs.par_iter().for_each(|(label, job)| {
            if let Err(e) = job(&inputs) {
                util::log(format!("download/extract failed ({label}): {e}"));
                eprintln!("{e:#}");
            }
            let n = done_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let frac = 0.05 + (n as f32 / total) * 0.77;
            util::progress(frac, format!("{label} done ({n}/{})", total as usize));
        });

        let mut inputs = inputs.into_inner().unwrap();
        inputs.release_date = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        if self.opts.log {
            eprintln!(
                "  sources: bag={}, refdata_pharma={}, refdata_nonpharma={}, swissmedic={}, zurrose={}, firstbase={}, epha={}, lppv={}",
                inputs.bag.len(),
                inputs.refdata_pharma.len(),
                inputs.refdata_nonpharma.len(),
                inputs.swissmedic_packages.len(),
                inputs.zurrose.len(),
                inputs.firstbase.len(),
                inputs.epha_interactions.len(),
                inputs.lppv_ean13s.len(),
            );
        }
        Ok(inputs)
    }
}
