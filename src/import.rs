//! Brings bookmarks and history over from another Chromium browser installed here. Nothing is changed there.
//! Passwords and cookies stay: those browsers encrypt them so that other programs cannot take them.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::store::{Bookmark, Visit};

#[cfg(target_os = "macos")]
const BROWSERS: [(&str, &str); 3] = [
    ("Brave", "BraveSoftware/Brave-Browser"),
    ("Chrome", "Google/Chrome"),
    ("Edge", "Microsoft Edge"),
];

#[cfg(windows)]
const BROWSERS: [(&str, &str); 3] = [
    ("Brave", r"BraveSoftware\Brave-Browser\User Data"),
    ("Chrome", r"Google\Chrome\User Data"),
    ("Edge", r"Microsoft\Edge\User Data"),
];

// shortcut: only the newest pages; the history list is loaded whole into memory, raise when it is paged.
const HISTORY: usize = 20_000;

/// The profile the browser was last used with, if it has anything to bring.
fn profile(local: &Path, name: &str) -> Option<PathBuf> {
    let data = local.join(BROWSERS.iter().find(|(n, _)| *n == name)?.1);
    let state: Value = fs::read(data.join("Local State")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let used = state["profile"]["last_used"].as_str().filter(|p| !p.contains(['\\', '/', '.'])).unwrap_or("Default");
    let dir = data.join(used);
    (dir.join("Bookmarks").exists() || dir.join("History").exists()).then_some(dir)
}

pub fn installed(local: &Path) -> Vec<&'static str> {
    BROWSERS.iter().map(|(name, _)| *name).filter(|name| profile(local, name).is_some()).collect()
}

/// `scratch` is a folder of ours: the history database is read from a copy, the browser may have it open.
pub fn read(local: &Path, name: &str, scratch: &Path) -> Result<(Vec<Bookmark>, Vec<Visit>), String> {
    let dir = profile(local, name).ok_or("Tarayıcı bulunamadı")?;
    let mut marks = Vec::new();
    if let Ok(bytes) = fs::read(dir.join("Bookmarks")) {
        let tree: Value = serde_json::from_slice(&bytes).map_err(|_| "Yer imleri okunamadı")?;
        for root in tree["roots"].as_object().into_iter().flat_map(|r| r.values()) {
            for node in root["children"].as_array().into_iter().flatten() {
                walk(node, "", &mut marks);
            }
        }
    }
    let visits = if dir.join("History").exists() {
        let (db, journal) = (scratch.join("import.db"), scratch.join("import.db-journal"));
        let _ = fs::remove_file(&journal);
        fs::copy(dir.join("History"), &db).map_err(|_| "Geçmiş okunamadı; o tarayıcıyı kapatıp yeniden dene")?;
        let _ = fs::copy(dir.join("History-journal"), &journal);
        let visits = history(&db);
        let _ = fs::remove_file(&db);
        let _ = fs::remove_file(&journal);
        visits.ok_or("Geçmiş okunamadı; o tarayıcıyı kapatıp yeniden dene")?
    } else {
        Vec::new()
    };
    Ok((marks, visits))
}

// Folders inside folders become one name: "Okul / Ödev".
fn walk(node: &Value, folder: &str, out: &mut Vec<Bookmark>) {
    let name = node["name"].as_str().unwrap_or("");
    if let Some(url) = node["url"].as_str() {
        out.push(Bookmark { name: name.into(), url: url.into(), folder: folder.into(), icon: String::new() });
    }
    let inner = if folder.is_empty() { name.to_string() } else { format!("{folder} / {name}") };
    for child in node["children"].as_array().into_iter().flatten() {
        walk(child, &inner, out);
    }
}

// Windows and macOS ship SQLite themselves.
#[cfg_attr(windows, link(name = "winsqlite3", kind = "raw-dylib"))]
#[cfg_attr(not(windows), link(name = "sqlite3"))]
unsafe extern "system" {
    fn sqlite3_open_v2(file: *const u8, db: *mut isize, flags: i32, vfs: *const u8) -> i32;
    fn sqlite3_prepare_v2(db: isize, sql: *const u8, len: i32, statement: *mut isize, tail: *mut *const u8) -> i32;
    fn sqlite3_step(statement: isize) -> i32;
    fn sqlite3_column_text(statement: isize, column: i32) -> *const u8;
    fn sqlite3_column_bytes(statement: isize, column: i32) -> i32;
    fn sqlite3_column_int64(statement: isize, column: i32) -> i64;
    fn sqlite3_finalize(statement: isize) -> i32;
    fn sqlite3_close(db: isize) -> i32;
}

fn history(db: &Path) -> Option<Vec<Visit>> {
    const READWRITE: i32 = 2; // on our copy, so an unfinished write can be rolled back
    const ROW: i32 = 100;
    const DONE: i32 = 101;
    let file = format!("{}\0", db.to_str()?);
    let sql = format!("SELECT url, title, last_visit_time FROM urls WHERE hidden = 0 ORDER BY last_visit_time DESC LIMIT {HISTORY}\0");
    let (mut handle, mut statement) = (0, 0);
    let mut found = Vec::new();
    // SAFETY: strings end in NUL, column pointers are read at once and only for their reported length.
    let complete = unsafe {
        let ok = sqlite3_open_v2(file.as_ptr(), &mut handle, READWRITE, std::ptr::null()) == 0
            && sqlite3_prepare_v2(handle, sql.as_ptr(), -1, &mut statement, std::ptr::null_mut()) == 0;
        let mut step = 0;
        while ok {
            step = sqlite3_step(statement);
            if step != ROW {
                break;
            }
            let text = |column| {
                let start = sqlite3_column_text(statement, column);
                let len = sqlite3_column_bytes(statement, column) as usize;
                if start.is_null() { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(start, len)).into_owned() }
            };
            // Chromium counts microseconds since 1601.
            let time = (sqlite3_column_int64(statement, 2) / 1_000_000 - 11_644_473_600).max(0) as u64;
            found.push(Visit { time, url: text(0), title: text(1) });
        }
        sqlite3_finalize(statement);
        sqlite3_close(handle);
        step == DONE
    };
    complete.then_some(found)
}

/// The same file written: (site, user name, password) under the names browsers use.
#[cfg(windows)]
pub fn to_csv(rows: &[(String, String, String)]) -> String {
    let cell = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
    let mut out = String::from("name,url,username,password\r\n");
    for (site, user, password) in rows {
        out += &format!("{},{},{},{}\r\n", cell(site), cell(site), cell(user), cell(password));
    }
    out
}

/// (address, user name, password) rows of the password file a browser exports (CSV).
#[cfg(windows)]
pub fn passwords(csv: &str) -> Vec<(String, String, String)> {
    let (mut rows, mut row, mut cell, mut quoted) = (Vec::new(), Vec::new(), String::new(), false);
    let mut chars = csv.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => cell.extend(chars.next()),
            '"' => quoted = !quoted,
            ',' if !quoted => row.push(std::mem::take(&mut cell)),
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            '\r' if !quoted => {}
            _ => cell.push(c),
        }
    }
    row.push(cell);
    rows.push(row);
    // The columns differ between browsers; the first row names them.
    let column = |name: &str| rows[0].iter().position(|h| h.eq_ignore_ascii_case(name));
    let (Some(url), Some(user), Some(password)) = (column("url"), column("username"), column("password")) else { return Vec::new() };
    let get = |r: &Vec<String>, i: usize| r.get(i).cloned().unwrap_or_default();
    rows[1..].iter().map(|r| (get(r, url), get(r, user), get(r, password))).filter(|(u, _, p)| !u.is_empty() && !p.is_empty()).collect()
}

#[cfg(all(test, windows))]
mod csv_tests {
    #[test]
    fn what_is_written_reads_back() {
        let rows = vec![("https://a.example".to_string(), "a,\"b".to_string(), "p\nq \"r\"".to_string())];
        assert_eq!(super::passwords(&super::to_csv(&rows)), rows);
    }

    #[test]
    fn reads_exported_passwords() {
        let file = "\u{feff}name,url,username,password,note\r\na,https://a.example/login,u@x.com,\"p,\"\"q\",\"two\nlines\"\r\nb,https://b.example/,me,s,\r\n";
        let got = super::passwords(file);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], ("https://a.example/login".into(), "u@x.com".into(), "p,\"q".into()));
        assert!(super::passwords("\"a\",\"b\"\n1,2").is_empty());
    }
}
