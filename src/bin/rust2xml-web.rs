//! `rust2xml-web`: the search page over the SQLite database that
//! `rust2xml --sqlite` writes, served at https://mediupdatexml.oddb.org/suche/.
//!
//! ```sh
//! rust2xml-web --db /home/zdavatz/oddb2xml/artikelstamm/rust2xml/rust2xml.sqlite \
//!              --bind 127.0.0.1:3020
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut db: Option<PathBuf> = None;
    let mut bind = String::from("127.0.0.1:3020");
    let mut threads = 4usize;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--db" => db = args.next().map(PathBuf::from),
            "--bind" => bind = args.next().unwrap_or(bind),
            "--threads" => threads = args.next().and_then(|t| t.parse().ok()).unwrap_or(threads),
            "-h" | "--help" => {
                println!("rust2xml-web --db <rust2xml.sqlite> [--bind 127.0.0.1:3020] [--threads 4]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(db) = db else {
        eprintln!("--db <rust2xml.sqlite> is required");
        return ExitCode::from(2);
    };
    match rust2xml::web::serve(&db, &bind, threads) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}
