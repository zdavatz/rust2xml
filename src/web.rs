//! `rust2xml-web`: a small search page over the SQLite database that
//! `rust2xml --sqlite` writes, for https://mediupdatexml.oddb.org/suche/
//! (user, 15.11.2026: "wir brauchen hier eine Suchfunktion für die DB welche
//! mit rust2xml generiert wird … gleich wie wir es für cosmon implementiert
//! haben", i.e. https://trindex.oddb.org).
//!
//! Built like trindex in cosmon: blocking `tiny_http` with a few worker
//! threads and one read-only SQLite connection per request, so the file the
//! nightly run replaces (written as `.neu`, then renamed) is read at once.
//! Apache proxies `/suche/` to it and strips the prefix, so the page uses
//! relative URLs only.
//!
//! - `GET /` — the page (`static/suche.html`)
//! - `GET /api/suche?q=…` — articles by name (German or French, every word),
//!   substance, GTIN, Pharmacode or ATC code; at most 1000
//! - `GET /api/artikel?id=…` — one article with its product, limitations and
//!   BAG indication codes
//! - `GET /api/stand` — counts and the day of the run

use crate::sqlite_export::fold;
use rusqlite::{params, Connection, OpenFlags, Row};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use tiny_http::{Header, Method, Request, Response, Server};

const PAGE: &str = include_str!("../static/suche.html");
const LIMIT: usize = 1000;

pub fn serve(db: &Path, bind: &str, threads: usize) -> Result<(), String> {
    if !db.exists() {
        return Err(format!("{}: not found", db.display()));
    }
    let db: Arc<std::path::PathBuf> = Arc::new(db.to_path_buf());
    let server = Arc::new(Server::http(bind).map_err(|e| format!("{bind}: {e}"))?);
    println!("rust2xml-web: http://{bind} ({})", db.display());
    let handles: Vec<_> = (0..threads.max(1))
        .map(|_| {
            let server = server.clone();
            let db = db.clone();
            std::thread::spawn(move || {
                for request in server.incoming_requests() {
                    handle(&db, request);
                }
            })
        })
        .collect();
    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

fn header(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap()
}

fn handle(db: &Path, request: Request) {
    let url = request.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let param = |name: &str| {
        query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| decode(v))
            .unwrap_or_default()
    };
    if request.method() != &Method::Get {
        let _ = request.respond(Response::from_string("method not allowed").with_status_code(405));
        return;
    }
    let result: Result<Value, String> = match path {
        "/" | "/index.html" => {
            let _ = request.respond(
                Response::from_string(PAGE)
                    .with_header(header("Content-Type", "text/html; charset=utf-8")),
            );
            return;
        }
        "/api/suche" => open(db).and_then(|c| search(&c, &param("q"))),
        "/api/artikel" => open(db).and_then(|c| article(&c, &param("id"))),
        "/api/stand" => open(db).and_then(|c| state(&c, db)),
        _ => {
            let _ = request.respond(Response::from_string("not found").with_status_code(404));
            return;
        }
    };
    let (status, body) = match result {
        Ok(v) => (200, v),
        Err(e) => (500, json!({ "fehler": e })),
    };
    let _ = request.respond(
        Response::from_string(body.to_string())
            .with_status_code(status)
            .with_header(header("Content-Type", "application/json; charset=utf-8"))
            .with_header(header("Cache-Control", "no-store")),
    );
}

/// `%xx` and `+` of a query value.
pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match u8::from_str_radix(&s[i + 1..i + 3], 16) {
                Ok(v) => {
                    out.push(v);
                    i += 2;
                }
                Err(_) => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn open(db: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("{}: {e}", db.display()))
}

fn err(e: rusqlite::Error) -> String {
    e.to_string()
}

/// A price column as a number (`""` → null).
fn price(r: &Row, i: usize) -> rusqlite::Result<Value> {
    Ok(r
        .get::<_, Option<String>>(i)?
        .and_then(|s| s.trim().parse::<f64>().ok())
        .map_or(Value::Null, |v| json!(v)))
}

// A GTIN can carry more than one product row; the subquery takes the first.
const LIST: &str = "SELECT a.id, a.PHAR, a.ARTBAR_E13_BC, a.DSCRD, a.ARTPRI_PUBLIC,
            a.ARTPRI_FACTORY, a.SALECD, p.ATC, a.INDIKATIONSCODE
     FROM articles a
     LEFT JOIN products p ON p.id = (SELECT min(id) FROM products WHERE GTIN = a.ARTBAR_E13_BC)";

fn list_row(r: &Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, i64>(0)?,
        "phar": r.get::<_, Option<String>>(1)?,
        "gtin": r.get::<_, Option<String>>(2)?,
        "name": r.get::<_, Option<String>>(3)?,
        "ppub": price(r, 4)?,
        "pexf": price(r, 5)?,
        "salecd": r.get::<_, Option<String>>(6)?,
        "atc": r.get::<_, Option<String>>(7)?,
        "indc": r.get::<_, Option<String>>(8)?.is_some_and(|s| !s.is_empty()),
    }))
}

/// What the search box holds, decided by its shape: digits are a GTIN (from
/// 8 digits) or a Pharmacode, a letter with two digits an ATC code, anything
/// else words that must all occur in the name or the substances.
pub fn search(c: &Connection, q: &str) -> Result<Value, String> {
    let q = q.trim();
    if q.chars().count() < 2 {
        return Ok(json!({ "treffer": [], "mehr": false }));
    }
    let digits = q.chars().all(|ch| ch.is_ascii_digit());
    let atc = (3..=7).contains(&q.len())
        && q.chars().next().is_some_and(|ch| ch.is_ascii_alphabetic())
        && q.chars().skip(1).take(2).all(|ch| ch.is_ascii_digit());
    // in trade first, then by name
    let order = "ORDER BY a.SALECD <> 'A', a.DSCRD";
    let (sql, args): (String, Vec<String>) = if digits && q.len() >= 8 {
        (
            format!("{LIST} WHERE a.ARTBAR_E13_BC LIKE ?1 {order} LIMIT {}", LIMIT + 1),
            vec![format!("%{}%", q.trim_start_matches('0'))],
        )
    } else if digits {
        (
            format!(
                "{LIST} WHERE a.PHAR = ?1 OR a.PHAR LIKE ?2 {order} LIMIT {}",
                LIMIT + 1
            ),
            vec![format!("{q:0>7}"), format!("{q}%")],
        )
    } else if atc {
        (
            format!(
                "{LIST} WHERE p.ATC LIKE ?1 ORDER BY p.ATC, a.SALECD <> 'A', a.DSCRD LIMIT {}",
                LIMIT + 1
            ),
            vec![format!("{}%", q.to_uppercase())],
        )
    } else {
        let words: Vec<String> = fold(q)
            .split_whitespace()
            .map(|w| format!("%{w}%"))
            .collect();
        let cond: Vec<String> = (1..=words.len())
            .map(|i| format!("s.suche LIKE ?{i}"))
            .collect();
        (
            format!(
                "{LIST} JOIN art_suche s ON s.id = a.id WHERE {} {order} LIMIT {}",
                cond.join(" AND "),
                LIMIT + 1
            ),
            words,
        )
    };
    let mut st = c.prepare(&sql).map_err(err)?;
    let mut rows: Vec<Value> = st
        .query_map(rusqlite::params_from_iter(args.iter()), list_row)
        .map_err(err)?
        .filter_map(Result::ok)
        .collect();
    let more = rows.len() > LIMIT;
    rows.truncate(LIMIT);
    Ok(json!({ "treffer": rows, "mehr": more }))
}

/// Every column of one row as a JSON object.
fn row_object(r: &Row) -> rusqlite::Result<Value> {
    let names: Vec<String> = r
        .as_ref()
        .column_names()
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut m = serde_json::Map::new();
    for (i, n) in names.iter().enumerate() {
        let v = match r.get_ref(i)? {
            rusqlite::types::ValueRef::Null => Value::Null,
            rusqlite::types::ValueRef::Integer(x) => json!(x),
            rusqlite::types::ValueRef::Real(x) => json!(x),
            rusqlite::types::ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
            rusqlite::types::ValueRef::Blob(_) => Value::Null,
        };
        m.insert(n.clone(), v);
    }
    Ok(Value::Object(m))
}

/// `INDIKATIONSCODE_TEXT` holds one `XXXXX.NN: text` per line; a text may
/// itself run over several lines, so a new entry starts only at a line that
/// opens with a code.
pub fn indication_codes(text: &str) -> Vec<Value> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let head = line.split_once(": ").filter(|(code, _)| {
            code.len() == 8
                && code.as_bytes()[5] == b'.'
                && code[..5].chars().all(|ch| ch.is_ascii_digit())
        });
        match (head, out.last_mut()) {
            (Some((code, rest)), _) => out.push((code.to_string(), rest.to_string())),
            (None, Some(last)) => {
                last.1.push('\n');
                last.1.push_str(line);
            }
            (None, None) => {}
        }
    }
    out.into_iter()
        .map(|(code, text)| json!({ "code": code, "text": text.trim() }))
        .collect()
}

fn article(c: &Connection, id: &str) -> Result<Value, String> {
    let id: i64 = id.parse().map_err(|_| format!("ungültige id {id}"))?;
    let a = c
        .query_row("SELECT * FROM articles WHERE id = ?1", params![id], row_object)
        .map_err(|_| format!("Artikel {id} nicht gefunden"))?;
    let gtin = a["ARTBAR_E13_BC"].as_str().unwrap_or_default().to_string();
    let smno = a["SMNO"].as_str().unwrap_or_default().to_string();
    let product = c
        .query_row(
            "SELECT * FROM products WHERE GTIN = ?1 ORDER BY id LIMIT 1",
            params![gtin],
            row_object,
        )
        .ok();
    // limitations of the pack, by GTIN, else by Swissmedic number
    let mut st = c
        .prepare(
            "SELECT LIMNAMEBAG, LIMTYP, LIMVAL, LIMNIV, DSCRD, DSCRF, VDAT FROM limitations
             WHERE (GTIN <> '' AND GTIN = ?1) OR (?1 = '' AND ?2 <> '' AND SwissmedicNo8 = ?2)
             ORDER BY VDAT, LIMNAMEBAG",
        )
        .map_err(err)?;
    let mut seen = std::collections::HashSet::new();
    let limitations: Vec<Value> = st
        .query_map(params![gtin, smno], |r| {
            Ok(json!({
                "code": r.get::<_, Option<String>>(0)?,
                "typ": r.get::<_, Option<String>>(1)?,
                "wert": r.get::<_, Option<String>>(2)?,
                "niveau": r.get::<_, Option<String>>(3)?,
                "text": r.get::<_, Option<String>>(4)?,
                "text_fr": r.get::<_, Option<String>>(5)?,
                "gueltig_ab": r.get::<_, Option<String>>(6)?,
            }))
        })
        .map_err(err)?
        .filter_map(Result::ok)
        .filter(|l| seen.insert(format!("{}|{}", l["code"], l["text"])))
        .collect();
    let indc = indication_codes(a["INDIKATIONSCODE_TEXT"].as_str().unwrap_or_default());
    Ok(json!({
        "artikel": a,
        "produkt": product,
        "limitationen": limitations,
        "indikationscodes": indc,
    }))
}

fn state(c: &Connection, db: &Path) -> Result<Value, String> {
    let count = |sql: &str| -> Result<i64, String> {
        c.query_row(sql, [], |r| r.get(0)).map_err(err)
    };
    let stand: Option<String> = c
        .query_row("SELECT value FROM meta WHERE key = 'release_date'", [], |r| r.get(0))
        .ok();
    let mtime = std::fs::metadata(db)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    Ok(json!({
        "artikel": count("SELECT count(*) FROM articles")?,
        "im_handel": count("SELECT count(*) FROM articles WHERE SALECD = 'A'")?,
        "produkte": count("SELECT count(DISTINCT GTIN) FROM products")?,
        "mit_indikationscode": count("SELECT count(*) FROM articles WHERE INDIKATIONSCODE <> ''")?,
        "limitationen": count("SELECT count(*) FROM limitations")?,
        "stand": stand,
        "stand_unix": mtime,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values_are_decoded() {
        assert_eq!(decode("L%C3%B6s+200"), "Lös 200");
    }

    #[test]
    fn indication_texts_split_at_codes_only() {
        let v = indication_codes("22180.XX: alle\nweiter\n22180.01: Psoriasis");
        // 22180.XX is not a numeric code suffix, but still an entry head
        assert_eq!(v.len(), 2);
        assert_eq!(v[0]["code"], "22180.XX");
        assert_eq!(v[0]["text"], "alle\nweiter");
        assert_eq!(v[1]["code"], "22180.01");
    }

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE articles (id INTEGER PRIMARY KEY, PHAR TEXT, ARTBAR_E13_BC TEXT,
               DSCRD TEXT, DSCRF TEXT, ARTPRI_PUBLIC TEXT, ARTPRI_FACTORY TEXT, SALECD TEXT,
               SMNO TEXT, INDIKATIONSCODE TEXT, INDIKATIONSCODE_TEXT TEXT);
             CREATE TABLE products (id INTEGER PRIMARY KEY, GTIN TEXT, ATC TEXT,
               SubstanceSwissmedic TEXT);
             CREATE TABLE art_suche (id INTEGER PRIMARY KEY, suche TEXT);
             INSERT INTO articles VALUES
               (1, '3894268', '7680583140015', 'PRIVIGEN 10% Inf Lös 25 ml Dfl', 'PRIVIGEN sol perf',
                '198.20', '167.14', 'A', '58314001', '', ''),
               (2, '', '7680583140053', 'PRIVIGEN 10% Inf Lös 400 ml Dfl', '', '', '', 'I', '', '', '');
             INSERT INTO products VALUES (1, '7680583140015', 'J06BA02', 'immunoglobulinum humanum normale');
             INSERT INTO art_suche VALUES
               (1, 'privigen 10% inf loes 25 ml dfl privigen sol perf immunoglobulinum humanum normale'),
               (2, 'privigen 10% inf loes 400 ml dfl');",
        )
        .unwrap();
        c
    }

    fn ids(v: &Value) -> Vec<i64> {
        v["treffer"].as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect()
    }

    #[test]
    fn search_by_shape() {
        let c = db();
        assert_eq!(ids(&search(&c, "privigen lös").unwrap()), vec![1, 2]); // in trade first
        assert_eq!(ids(&search(&c, "400 ml").unwrap()), vec![2]);
        assert_eq!(ids(&search(&c, "immunoglobulinum").unwrap()), vec![1]);
        assert_eq!(ids(&search(&c, "7680583140053").unwrap()), vec![2]);
        assert_eq!(ids(&search(&c, "3894268").unwrap()), vec![1]);
        assert_eq!(ids(&search(&c, "j06ba").unwrap()), vec![1]);
        assert_eq!(search(&c, "x").unwrap()["treffer"].as_array().unwrap().len(), 0);
        let t = &search(&c, "privigen 25").unwrap()["treffer"][0];
        assert_eq!(t["ppub"], 198.2);
    }
}
