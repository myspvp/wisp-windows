//! Everything saved on disk: settings, bookmarks, history and the download list.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::look;

pub struct Settings {
    pub keys: [u32; ACTIONS.len()], // the Ctrl shortcut of each of ACTIONS
    pub engine: String,
    pub sleep_minutes: u64, // 0 = never
    pub clear_cookies: bool,
    pub ask_download: bool,
    pub block_popups: bool,
    pub block_permissions: bool,
    pub animations: bool,
    pub startup_sound: bool,
    pub sounds: bool,
    pub safe_browsing: bool,
    pub block_ads: bool,
    pub zoom: u64, // percent
    pub bg_color: String, // new tab page, #rrggbb
    pub theme_bg: String, // the three colours of the "custom" theme
    pub theme_bar: String,
    pub theme_text: String,
    pub wall: String,       // the moving picture behind the new tab page, one of WALLS
    pub rain_color: String, // its colour
    pub themes: Vec<[String; 4]>, // the user's saved themes: name, background, bar, text
    // The looks of our own bars and pages.
    pub theme: String,    // one of THEMES
    pub accent: String,   // #rrggbb; empty = the theme's own
    pub bar_top: bool,
    pub bar_size: String, // "small", "normal" or "big"
    pub sharp: bool,
    pub tab_mb: bool,
    pub auto_restore: bool, // last time's tabs come back without the question
    pub download_dir: String, // empty = the engine's own Downloads folder
}

/// The new tab page's colour while the user has chosen none: it then follows the theme.
pub const BG: &str = "#0b0b0b";
const THEMES: [&str; 5] = ["black", "gray", "night", "light", "custom"];
const WALLS: [&str; 7] = ["off", "rain", "stars", "snow", "net", "bubbles", "waves"];

/// What a Ctrl shortcut can be given to, with its key out of the box: the key's code, +256 with Shift; 0 is off.
pub const ACTIONS: [(&str, u32); 10] = [
    ("new", 84), ("reopen", 340), ("close", 87), ("next", 9), ("prev", 265),
    ("address", 76), ("private", 334), ("bookmark", 68), ("history", 72), ("downloads", 74),
];

impl Default for Settings {
    fn default() -> Self {
        Settings {
            keys: ACTIONS.map(|a| a.1),
            engine: "duckduckgo".into(),
            sleep_minutes: 5,
            clear_cookies: false,
            ask_download: true,
            block_popups: true,
            block_permissions: false,
            animations: true,
            startup_sound: true,
            sounds: true,
            safe_browsing: true,
            block_ads: true,
            zoom: 100,
            bg_color: BG.into(),
            theme_bg: "#120b1f".into(),
            theme_bar: "#1d1330".into(),
            theme_text: "#f3edff".into(),
            wall: "off".into(),
            rain_color: "#5fd97a".into(),
            themes: Vec::new(),
            theme: "black".into(),
            accent: String::new(),
            bar_top: false,
            bar_size: "normal".into(),
            sharp: false,
            tab_mb: true,
            auto_restore: false,
            download_dir: String::new(),
        }
    }
}

impl Settings {
    pub fn to_json(&self) -> Value {
        let keys: serde_json::Map<String, Value> = ACTIONS.iter().zip(self.keys).map(|((name, _), key)| (name.to_string(), key.into())).collect();
        json!({
            "keys": keys,
            "engine": self.engine, "sleep_minutes": self.sleep_minutes, "clear_cookies": self.clear_cookies,
            "ask_download": self.ask_download, "block_popups": self.block_popups,
            "block_permissions": self.block_permissions, "animations": self.animations, "startup_sound": self.startup_sound, "sounds": self.sounds, "safe_browsing": self.safe_browsing, "block_ads": self.block_ads, "zoom": self.zoom, "bg_color": self.bg_color,
            "theme": self.theme, "accent": self.accent,
            "theme_bg": self.theme_bg, "theme_bar": self.theme_bar, "theme_text": self.theme_text, "wall": self.wall, "rain_color": self.rain_color, "themes": self.themes, "shown": self.shown(),
            "bar_top": self.bar_top, "bar_size": self.bar_size, "sharp": self.sharp, "tab_mb": self.tab_mb,
            "auto_restore": self.auto_restore, "download_dir": self.download_dir,
        })
    }

    /// The colours to draw with: the chosen ones, corrected where something would not be seen.
    pub fn shown(&self) -> Value {
        let own = look::readable(&self.theme_bg, &self.theme_bar, &self.theme_text);
        let (bg, bar) = match self.theme.as_str() {
            "gray" => ("#1c1c1f", "#27272b"),
            "night" => ("#0a0f1e", "#131a2f"),
            "light" => ("#eceef2", "#fbfbfd"),
            "custom" => (own.0.as_str(), own.1.as_str()),
            _ => ("#0b0b0b", "#171717"),
        };
        let accent = if self.accent.is_empty() { String::new() } else { look::visible(&self.accent, bar, 2.5) };
        json!({
            "bg": own.0, "bar": own.1, "text": own.2, "accent": accent, "wall": look::visible(&self.rain_color, bg, 2.0),
            "bright": self.theme == "custom" && look::light(&own.2) < 0.18,
        })
    }

    /// Unknown or missing keys keep their current value.
    pub fn apply(&mut self, v: &Value) {
        if let Some(e) = v["engine"].as_str().filter(|e| ["duckduckgo", "google", "bing"].contains(e)) {
            self.engine = e.into();
        }
        let hex = |c: &&str| c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit());
        let colour = |key: &str, field: &mut String| {
            if let Some(c) = v[key].as_str().filter(hex) {
                *field = c.into();
            }
        };
        colour("bg_color", &mut self.bg_color);
        colour("theme_bg", &mut self.theme_bg);
        colour("theme_bar", &mut self.theme_bar);
        colour("theme_text", &mut self.theme_text);
        colour("rain_color", &mut self.rain_color);
        // Empty: the theme's own.
        if let Some(c) = v["accent"].as_str().filter(|c| c.is_empty() || hex(c)) {
            self.accent = c.into();
        }
        let choice = |key: &str, allowed: &[&str], field: &mut String| {
            if let Some(c) = v[key].as_str().filter(|c| allowed.contains(c)) {
                *field = c.into();
            }
        };
        choice("theme", &THEMES, &mut self.theme);
        choice("wall", &WALLS, &mut self.wall);
        // Records from before there was more than one moving picture.
        if v["wall"].is_null() && v["rain"].as_bool() == Some(true) {
            self.wall = "rain".into();
        }
        if let Some(list) = v["themes"].as_array() {
            let one = |t: &Value| {
                let part = |i: usize| t[i].as_str().map(str::to_string);
                let colour = |i: usize| part(i).filter(|c| hex(&c.as_str()));
                Some([part(0)?.chars().take(24).collect(), colour(1)?, colour(2)?, colour(3)?])
            };
            self.themes = list.iter().filter_map(one).collect();
        }
        choice("bar_size", &["small", "normal", "big"], &mut self.bar_size);
        let flag = |key: &str, field: &mut bool| *field = v[key].as_bool().unwrap_or(*field);
        flag("clear_cookies", &mut self.clear_cookies);
        flag("ask_download", &mut self.ask_download);
        flag("block_popups", &mut self.block_popups);
        flag("block_permissions", &mut self.block_permissions);
        flag("animations", &mut self.animations);
        flag("startup_sound", &mut self.startup_sound);
        flag("sounds", &mut self.sounds);
        flag("safe_browsing", &mut self.safe_browsing);
        flag("block_ads", &mut self.block_ads);
        flag("bar_top", &mut self.bar_top);
        flag("sharp", &mut self.sharp);
        flag("tab_mb", &mut self.tab_mb);
        flag("auto_restore", &mut self.auto_restore);
        if let Some(folder) = v["download_dir"].as_str() {
            self.download_dir = folder.into();
        }
        self.sleep_minutes = v["sleep_minutes"].as_u64().unwrap_or(self.sleep_minutes);
        self.zoom = v["zoom"].as_u64().unwrap_or(self.zoom).clamp(30, 300);
        // All of them at once: one that is not named goes back to its own key.
        if let Some(keys) = v["keys"].as_object() {
            self.keys = ACTIONS.map(|(name, own)| keys.get(name).and_then(Value::as_u64).map_or(own, |k| k as u32));
        }
    }
}

#[derive(Clone)]
pub struct Bookmark {
    pub name: String,
    pub url: String,
    pub folder: String,
    pub icon: String, // the site's favicon address, empty until known
}

pub struct Visit {
    pub time: u64,
    pub url: String,
    pub title: String,
}

pub struct Download {
    pub path: String,
    pub url: String,
}

pub struct Store {
    dir: PathBuf,
    pub settings: Settings,
    pub bookmarks: Vec<Bookmark>,
    history: Option<Vec<Visit>>, // read on first use
    tiles: Option<Vec<Bookmark>>, // the new tab page's own list; None = the first bookmarks
    pub background: String,      // new tab picture as a data address, empty = none
    seen: HashMap<String, String>, // site -> icon address, of the pages shown in this run
    groups_text: String,          // what groups.json holds, so it is written only when that changes
    tabs_text: String,            // the same for session.json
}

pub fn host(url: &str) -> &str {
    url.split('/').nth(2).unwrap_or("")
}

// Only a small JPEG made by the settings panel: it is written into the new tab page as is.
fn is_picture(data: &str) -> bool {
    data.len() < 1_500_000
        && data.strip_prefix("data:image/jpeg;base64,").is_some_and(|b| b.bytes().all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c)))
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// The site an icon belongs to.
fn site(url: &str) -> &str {
    host(url).trim_start_matches("www.")
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_default()).unwrap_or_default()
}

fn list_json(list: &[Bookmark]) -> Value {
    list.iter().map(|b| json!({ "name": b.name, "url": b.url, "folder": b.folder, "icon": b.icon })).collect()
}

fn parse_list(entries: &[Value]) -> Vec<Bookmark> {
    let s = |e: &Value, k: &str| e[k].as_str().unwrap_or("").to_string();
    entries.iter().map(|e| Bookmark { name: s(e, "name"), url: s(e, "url"), folder: s(e, "folder"), icon: s(e, "icon") }).collect()
}

/// A tab group as it is kept: a tab's `name` is its title, an empty address an empty tab.
pub struct SavedGroup {
    pub name: String,
    pub color: String,
    pub tabs: Vec<Bookmark>,
}

fn append(path: &Path, line: String) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

impl Store {
    pub fn open(dir: PathBuf) -> Store {
        let _ = std::fs::create_dir_all(&dir);
        let mut settings = Settings::default();
        settings.apply(&read_json(&dir.join("settings.json")));
        let list = |v: Value| v.as_array().map(|a| parse_list(a));
        let bookmarks = list(read_json(&dir.join("bookmarks.json"))).unwrap_or_default();
        let tiles = list(read_json(&dir.join("tiles.json")));
        let background = std::fs::read_to_string(dir.join("background.txt")).ok().filter(|d| is_picture(d)).unwrap_or_default();
        Store { dir, settings, bookmarks, history: None, tiles, background, seen: HashMap::new(), groups_text: String::new(), tabs_text: String::new() }
    }

    pub fn save_settings(&self) {
        let _ = std::fs::write(self.dir.join("settings.json"), self.settings.to_json().to_string());
    }

    pub fn bookmarks_json(&self) -> Value {
        list_json(&self.bookmarks)
    }

    /// What the new tab page shows.
    pub fn tiles(&self) -> &[Bookmark] {
        self.tiles.as_deref().unwrap_or(&self.bookmarks[..self.bookmarks.len().min(8)])
    }

    /// From the first change on, the page has a list of its own: removing a box keeps the bookmark.
    fn change_tiles(&mut self, change: impl FnOnce(&mut Vec<Bookmark>)) {
        let mut tiles = self.tiles().to_vec();
        change(&mut tiles);
        let _ = std::fs::write(self.dir.join("tiles.json"), list_json(&tiles).to_string());
        self.tiles = Some(tiles);
    }

    pub fn add_tile(&mut self, name: &str, url: &str) {
        let known = self.bookmarks.iter().chain(self.tiles()).find(|b| !b.icon.is_empty() && site(&b.url) == site(url)).map(|b| b.icon.clone());
        let icon = known.or_else(|| self.seen.get(site(url)).cloned()).unwrap_or_default();
        let name = if name.is_empty() { site(url) } else { name };
        let tile = Bookmark { name: name.into(), url: url.into(), folder: String::new(), icon };
        self.change_tiles(|t| {
            t.retain(|x| x.url != tile.url);
            t.push(tile);
        });
    }

    pub fn remove_tile(&mut self, url: &str) {
        self.change_tiles(|t| t.retain(|x| x.url != url));
    }

    pub fn groups(&self) -> Vec<SavedGroup> {
        let text = |g: &Value, k: &str| g[k].as_str().unwrap_or("").to_string();
        let saved = read_json(&self.dir.join("groups.json"));
        saved.as_array().into_iter().flatten().map(|g| SavedGroup { name: text(g, "name"), color: text(g, "color"), tabs: g["tabs"].as_array().map(|a| parse_list(a)).unwrap_or_default() }).collect()
    }

    pub fn save_groups(&mut self, groups: &[SavedGroup]) {
        let text = Value::from_iter(groups.iter().map(|g| json!({ "name": g.name, "color": g.color, "tabs": list_json(&g.tabs) }))).to_string();
        if text != self.groups_text && std::fs::write(self.dir.join("groups.json"), &text).is_ok() {
            self.groups_text = text;
        }
    }

    /// The tabs outside groups that were open last time.
    pub fn last_tabs(&self) -> Vec<Bookmark> {
        read_json(&self.dir.join("session.json")).as_array().map(|a| parse_list(a)).unwrap_or_default()
    }

    pub fn save_tabs(&mut self, tabs: &[Bookmark]) {
        let text = list_json(tabs).to_string();
        if text != self.tabs_text && std::fs::write(self.dir.join("session.json"), &text).is_ok() {
            self.tabs_text = text;
        }
    }

    pub fn edit_bookmark(&mut self, url: &str, name: &str, folder: &str) {
        if let Some(b) = self.bookmarks.iter_mut().find(|b| b.url == url) {
            b.name = if name.trim().is_empty() { url.into() } else { name.trim().into() };
            b.folder = folder.trim().into();
            self.save_bookmarks();
        }
    }

    /// Renaming onto an existing folder merges them; an empty new name moves them to the general group.
    pub fn rename_folder(&mut self, from: &str, to: &str) {
        if from.is_empty() {
            return;
        }
        self.bookmarks.iter_mut().filter(|b| b.folder == from).for_each(|b| b.folder = to.trim().into());
        self.save_bookmarks();
    }

    pub fn save_bookmarks(&self) {
        let _ = std::fs::write(self.dir.join("bookmarks.json"), self.bookmarks_json().to_string());
    }

    /// An empty or unusable picture removes the current one.
    pub fn set_background(&mut self, data: &str) {
        let path = self.dir.join("background.txt");
        if is_picture(data) {
            let _ = std::fs::write(path, data);
            self.background = data.into();
        } else {
            let _ = std::fs::remove_file(path);
            self.background.clear();
        }
    }

    /// Gives bookmarks of the visited page (or icon-less ones of its site) the icon. True if one changed.
    pub fn note_icon(&mut self, url: &str, icon: &str) -> bool {
        // Kept for this run only: a page saved or imported after it was visited gets its icon from here.
        self.seen.insert(site(url).into(), icon.into());
        let mut changed = false;
        for b in self.bookmarks.iter_mut() {
            if b.icon != icon && (b.url == url || (b.icon.is_empty() && site(&b.url) == site(url))) {
                b.icon = icon.into();
                changed = true;
            }
        }
        if changed {
            self.save_bookmarks();
        }
        let wants = |b: &Bookmark| b.icon != icon && (b.url == url || (b.icon.is_empty() && site(&b.url) == site(url)));
        if self.tiles.as_ref().is_some_and(|t| t.iter().any(wants)) {
            let mut tiles = self.tiles().to_vec();
            tiles.iter_mut().filter(|b| wants(b)).for_each(|b| b.icon = icon.into());
            self.change_tiles(|t| *t = tiles);
            changed = true;
        }
        changed
    }

    pub fn history(&mut self) -> &[Visit] {
        let path = self.dir.join("history.tsv");
        self.history.get_or_insert_with(|| {
            std::fs::read_to_string(path)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| {
                    let mut p = l.splitn(3, '\t');
                    Some(Visit { time: p.next()?.parse().ok()?, url: p.next()?.into(), title: p.next()?.into() })
                })
                .collect()
        })
    }

    /// Adds what is not there yet (web addresses only); gives how many bookmarks and pages were new.
    pub fn import(&mut self, bookmarks: Vec<Bookmark>, visits: Vec<Visit>) -> (usize, usize) {
        let web = |url: &str| url.starts_with("http://") || url.starts_with("https://");
        let mut known: HashSet<String> = self.bookmarks.iter().map(|b| b.url.clone()).collect();
        let before = self.bookmarks.len();
        for mut b in bookmarks {
            if web(&b.url) && known.insert(b.url.clone()) {
                if b.name.is_empty() {
                    b.name = b.url.clone();
                }
                if b.icon.is_empty() {
                    b.icon = self.seen.get(site(&b.url)).cloned().unwrap_or_default();
                }
                self.bookmarks.push(b);
            }
        }
        let marks = self.bookmarks.len() - before;
        if marks > 0 {
            self.save_bookmarks();
        }

        self.history();
        let mut all = self.history.take().unwrap_or_default();
        let had: HashSet<(u64, String)> = all.iter().map(|v| (v.time, v.url.clone())).collect();
        let count = all.len();
        for v in visits.into_iter().filter(|v| web(&v.url)) {
            let (url, title) = (clean(&v.url), clean(&v.title));
            if !had.contains(&(v.time, url.clone())) {
                all.push(Visit { time: v.time, title: if title.is_empty() { url.clone() } else { title }, url });
            }
        }
        let pages = all.len() - count;
        if pages > 0 {
            all.sort_by_key(|v| v.time); // the list is kept oldest first
            let text: String = all.iter().map(|v| format!("{}\t{}\t{}\n", v.time, v.url, v.title)).collect();
            // Written aside and swapped in, so a failure cannot lose what was there.
            let (aside, path) = (self.dir.join("history.new"), self.dir.join("history.tsv"));
            if std::fs::write(&aside, text).and_then(|()| std::fs::rename(&aside, path)).is_err() {
                return (marks, 0);
            }
        }
        (marks, pages)
    }

    pub fn add_visit(&mut self, url: &str, title: &str) {
        let v = Visit { time: now(), url: clean(url), title: clean(title) };
        append(&self.dir.join("history.tsv"), format!("{}\t{}\t{}\n", v.time, v.url, v.title));
        if let Some(h) = &mut self.history {
            h.push(v);
        }
    }

    /// Bookmarked and visited addresses containing `q`, most used first, then most recent.
    pub fn matches(&mut self, q: &str, limit: usize) -> Vec<String> {
        let q = q.to_lowercase();
        let hit = |url: &str, title: &str| url.to_lowercase().contains(&q) || title.to_lowercase().contains(&q);
        let mut found: HashMap<String, (u64, u64)> = HashMap::new();
        for b in self.bookmarks.iter().filter(|b| hit(&b.url, &b.name)) {
            found.entry(b.url.clone()).or_default().0 += 1000;
        }
        for v in self.history().iter().filter(|v| hit(&v.url, &v.title)) {
            let e = found.entry(v.url.clone()).or_default();
            e.0 += 1;
            e.1 = e.1.max(v.time);
        }
        let mut list: Vec<_> = found.into_iter().collect();
        list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        list.into_iter().take(limit).map(|(url, _)| url).collect()
    }

    pub fn downloads(&self) -> Vec<Download> {
        std::fs::read_to_string(self.dir.join("downloads.tsv"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('\t').map(|(path, url)| Download { path: path.into(), url: url.into() }))
            .collect()
    }

    pub fn add_download(&self, path: &str, url: &str) {
        append(&self.dir.join("downloads.tsv"), format!("{}\t{}\n", clean(path), clean(url)));
    }

    pub fn clear_history(&mut self) {
        let _ = std::fs::remove_file(self.dir.join("history.tsv"));
        self.history = None;
        let _ = std::fs::remove_file(self.dir.join("session.json"));
        self.tabs_text.clear();
    }

    /// The list only; downloaded files stay.
    pub fn clear_downloads(&self) {
        let _ = std::fs::remove_file(self.dir.join("downloads.tsv"));
    }

    /// Forgets single visits, each named by its time and address.
    pub fn remove_visits(&mut self, gone: &HashSet<(u64, String)>) {
        self.history();
        let Some(h) = &mut self.history else { return };
        h.retain(|v| !gone.contains(&(v.time, v.url.clone())));
        let text: String = h.iter().map(|v| format!("{}\t{}\t{}\n", v.time, v.url, v.title)).collect();
        let _ = std::fs::write(self.dir.join("history.tsv"), text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_tabs_come_back() {
        let dir = std::env::temp_dir().join(format!("wisp-tabs-{}", std::process::id()));
        let mut s = Store::open(dir.clone());
        assert!(s.last_tabs().is_empty());
        s.save_tabs(&[Bookmark { name: "T".into(), url: "https://a.example/".into(), folder: String::new(), icon: String::new() }]);
        assert_eq!(Store::open(dir.clone()).last_tabs()[0].url, "https://a.example/");
        s.clear_history();
        assert!(Store::open(dir.clone()).last_tabs().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn groups_come_back() {
        let dir = std::env::temp_dir().join(format!("wisp-groups-{}", std::process::id()));
        let mut s = Store::open(dir.clone());
        assert!(s.groups().is_empty());
        let tab = Bookmark { name: "T".into(), url: "https://a.example/".into(), folder: String::new(), icon: String::new() };
        s.save_groups(&[SavedGroup { name: "İş".into(), color: "#5fd97a".into(), tabs: vec![tab] }, SavedGroup { name: "Boş".into(), color: "#fff".into(), tabs: Vec::new() }]);
        let got = Store::open(dir.clone()).groups();
        assert_eq!((got.len(), got[0].name.as_str(), got[0].tabs[0].url.as_str(), got[1].tabs.len()), (2, "İş", "https://a.example/", 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn icons_and_bookmark_edits() {
        let dir = std::env::temp_dir().join(format!("wisp-marks-{}", std::process::id()));
        let mut s = Store::open(dir.clone());
        let mark = |u: &str, f: &str| Bookmark { name: "n".into(), url: u.into(), folder: f.into(), icon: String::new() };
        // Visited first, saved afterwards.
        s.note_icon("https://www.a.example/x", "https://a.example/i.png");
        assert_eq!(s.import(vec![mark("https://a.example/", "F"), mark("https://b.example/", "F")], Vec::new()).0, 2);
        assert_eq!(s.bookmarks[0].icon, "https://a.example/i.png");
        s.add_tile("", "https://a.example/other");
        assert_eq!(s.tiles().last().unwrap().icon, "https://a.example/i.png");
        s.edit_bookmark("https://b.example/", " Yeni ", "G");
        s.rename_folder("F", "H");
        s.rename_folder("", "kept");
        let again = Store::open(dir.clone());
        let got: Vec<_> = again.bookmarks.iter().map(|b| (b.name.as_str(), b.folder.as_str())).collect();
        assert_eq!(got, [("n", "H"), ("Yeni", "G")]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn new_tab_boxes_are_their_own_list() {
        let dir = std::env::temp_dir().join(format!("wisp-tiles-{}", std::process::id()));
        let mut s = Store::open(dir.clone());
        s.bookmarks.push(Bookmark { name: "A".into(), url: "https://a.example/".into(), folder: String::new(), icon: "i".into() });
        assert_eq!(s.tiles().len(), 1); // untouched: follows the bookmarks
        s.remove_tile("https://a.example/");
        assert_eq!((s.tiles().len(), s.bookmarks.len()), (0, 1));
        s.add_tile("", "https://www.a.example/x");
        s.add_tile("B", "https://b.example/");
        s.save_bookmarks();
        let again = Store::open(dir.clone());
        let names: Vec<_> = again.tiles().iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["a.example", "B"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn imports_only_what_is_new() {
        let dir = std::env::temp_dir().join(format!("wisp-import-{}", std::process::id()));
        let mut s = Store::open(dir.clone());
        s.add_visit("https://now.example/", "Now");
        let marks = || ["https://a.example/", "https://a.example/", "javascript:alert(1)"].map(|u| Bookmark { name: String::new(), url: u.into(), folder: "F".into(), icon: String::new() }).into();
        let visits = || vec![Visit { time: 100, url: "https://old.example/".into(), title: "Old\tone".into() }, Visit { time: 100, url: "chrome://x".into(), title: "x".into() }];
        assert_eq!(s.import(marks(), visits()), (1, 1));
        assert_eq!(s.import(marks(), visits()), (0, 0));
        let mut again = Store::open(dir.clone());
        let urls: Vec<_> = again.history().iter().map(|v| v.url.as_str()).collect();
        assert_eq!(urls, ["https://old.example/", "https://now.example/"]);
        assert_eq!((again.bookmarks.len(), again.bookmarks[0].name.as_str()), (1, "https://a.example/"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn saves_and_searches_history() {
        let dir = std::env::temp_dir().join(format!("weak-test-{}", std::process::id()));
        let mut s = Store::open(dir.clone());
        s.add_visit("https://a.com/", "Alpha");
        s.add_visit("https://b.com/", "Beta\twith tab");
        s.add_visit("https://b.com/", "Beta");
        let mut again = Store::open(dir.clone());
        assert_eq!(again.history().len(), 3);
        assert_eq!(again.matches("https", 5), ["https://b.com/", "https://a.com/"]);
        assert_eq!(again.matches("alpha", 5), ["https://a.com/"]);
        again.settings.apply(&json!({ "engine": "evil", "zoom": 9999 }));
        assert_eq!((again.settings.engine.as_str(), again.settings.zoom), ("duckduckgo", 300));
        again.settings.apply(&json!({ "bg_color": "red;}" }));
        assert_eq!(again.settings.bg_color, "#0b0b0b");
        again.set_background("data:image/jpeg;base64,QUJD+/=");
        assert!(!Store::open(dir.clone()).background.is_empty());
        again.set_background("data:image/jpeg;base64,\"><script>");
        assert!(again.background.is_empty());
        again.bookmarks.push(Bookmark { name: "A".into(), url: "https://a.com/x".into(), folder: String::new(), icon: String::new() });
        assert!(again.note_icon("https://a.com/", "https://a.com/f.ico"));
        assert!(!again.note_icon("https://b.com/", "https://b.com/f.ico"));
        assert_eq!(Store::open(dir.clone()).bookmarks[0].icon, "https://a.com/f.ico");
        let first = (again.history()[0].time, again.history()[0].url.clone());
        again.remove_visits(&HashSet::from([first]));
        assert!(Store::open(dir.clone()).history().iter().all(|v| v.url == "https://b.com/"));
        again.clear_history();
        assert!(again.history().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
