#![windows_subsystem = "windows"]

mod adblock;
#[cfg(windows)]
mod control;
#[cfg(windows)]
mod desktop;
mod ext;
mod import;
mod look;
#[cfg_attr(target_os = "macos", path = "mac.rs")]
mod platform;
#[cfg(target_os = "macos")]
mod passwords;
mod scan;
mod sound;
mod store;
mod update;
#[cfg(windows)]
mod vault;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::collections::hash_map::RandomState;
use std::fmt::Write;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{ResizeDirection, Window, WindowBuilder};
#[cfg(windows)]
use tao::window::Fullscreen;
use wry::{Rect, WebContext, WebView, WebViewBuilder};

use platform::Guard;
use sound::Sound;
use store::{Bookmark, SavedGroup, Settings, Store, host};

// The tool bar, from the settings and read wherever a view is placed: its height with its margin (same as
// BAR in ui.html), which side it is on, and whether corners are sharp.
static BAR_H: AtomicU32 = AtomicU32::new(100);
/// The owner's own page is open: it takes the bar's place too.
static PANEL: AtomicBool = AtomicBool::new(false);
/// The open box is a circle: the private and owner's modes grow out of their button and shrink back into it.
static ROUND: AtomicBool = AtomicBool::new(false);
static BAR_ON_TOP: AtomicBool = AtomicBool::new(false);
static SHARP: AtomicBool = AtomicBool::new(false);
const TOP_H: f64 = 36.0; // our title strip, same as TOP in ui.html
const WEIGH_EVERY: Duration = Duration::from_secs(3);

enum Msg {
    #[cfg(windows)]
    Audio(u32, bool), // the page of a tab started or stopped playing sound
    Ui(String),
    Url(u32, String),
    Title(u32, String),
    Popup(u32, String, platform::Popup),
    Closed(u32), // the page closed its own window
    Loaded(u32),
    Icon(u32, String),
    PageFocused,
    #[cfg(windows)]
    Fullscreen(u32, bool), // a video asked for the whole screen, or left it
    Weights(Vec<platform::Renderer>, u64),
    #[cfg(not(windows))]
    Downloaded(String, String),
    Script(String), // for the toolbar page, from a callback that cannot reach it
    Page(String),   // posted by a web page; acted on only with the new tab page's key
    Unpacked { id: String, name: String, icon: String, page: Result<String, String> },
    Scanned { sha256: Option<String>, sites: Vec<String> },
    #[cfg(windows)]
    Link(String), // asked to open from outside
    #[cfg(windows)]
    Panel(String), // the address of the owner's own page
    #[cfg(windows)]
    Command(&'static str), // a Ctrl shortcut
    #[cfg(windows)]
    Zoomed(u32, u64), // Ctrl and the wheel, in the page of this tab
    #[cfg(windows)]
    Keys(u32, String, String), // the password script of a tab: the page's address, what it asked
    #[cfg(windows)]
    Download(Pending), // a download is held until the person answers
    #[cfg(windows)]
    Progress(u32, Option<(i64, i64)>), // bytes of a download so far and in total; None when it is over
    #[cfg(windows)]
    Verified(vault::Check, String, String, String), // the PIN question was answered: for what, site, user name
}

/// A button the owner of this computer added for themselves: %USERPROFILE%\.wisp\personal.json names it and
/// the command that prints the address it opens. Without that file there is no button.
#[cfg(windows)]
fn personal() -> Option<&'static (String, Vec<String>)> {
    static OWN: OnceLock<Option<(String, Vec<String>)>> = OnceLock::new();
    OWN.get_or_init(|| {
        let file = PathBuf::from(std::env::var_os("USERPROFILE")?).join(".wisp/personal.json");
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()?;
        let run = v["run"].as_array()?.iter().map(|a| a.as_str().map(String::from)).collect::<Option<Vec<_>>>()?;
        Some((v["title"].as_str()?.into(), run)).filter(|(_, run)| !run.is_empty())
    })
    .as_ref()
}

fn personal_title() -> Option<&'static str> {
    #[cfg(windows)]
    return personal().map(|(title, _)| title.as_str());
    #[cfg(not(windows))]
    None
}

/// Runs that command off the window's thread; only an address on this computer is opened.
#[cfg(windows)]
fn open_personal(proxy: EventLoopProxy<Msg>) {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    let Some((_, run)) = personal() else { return };
    std::thread::spawn(move || {
        let Ok(out) = std::process::Command::new(&run[0]).args(&run[1..]).creation_flags(NO_WINDOW).output() else { return };
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(url) = text.lines().map(str::trim).rfind(|l| l.starts_with("http://127.0.0.1:")) {
            let _ = proxy.send_event(Msg::Panel(url.into()));
        }
    });
}

/// Marks a pinned tab in session.json.
const PINNED: &str = "pin";

/// How long one PIN answer keeps the password list open.
#[cfg(windows)]
const PW_OPEN: Duration = Duration::from_secs(5 * 60);

struct Tab {
    id: u32,
    url: String,
    title: String,
    icon: String,
    volume: u8, // 0..=100, not saved
    unmuted: u8, // the volume the speaker on the tab brings back
    audible: bool, // the page is playing sound
    pinned: bool, // small, first in the strip, cannot be closed, comes back by itself
    recorded: String, // last address written to history
    private: bool,
    opener: Option<u32>, // the tab whose page opened this one
    group: Option<u32>,
    view: Option<WebView>,
    // A new view draws outside the window first and moves in once painted; until then the old page stays.
    loaded: bool,
    ready_at: Option<Instant>,
    last_active: Instant,
}

impl Tab {
    fn new(id: u32, url: String, private: bool) -> Tab {
        Tab { id, url, title: String::new(), icon: String::new(), volume: 100, unmuted: 100, audible: false, pinned: false, recorded: String::new(), private, opener: None, group: None, view: None, loaded: false, ready_at: None, last_active: Instant::now() }
    }
}

struct Group {
    id: u32,
    name: String,
    color: String,
    private: bool, // made in private mode: shown only there, never written down
}

/// What every content webview needs. A copy is handed to whatever has to make views later.
#[derive(Clone)]
struct Engine {
    window: Rc<Window>,
    proxy: EventLoopProxy<Msg>,
    ctx: Rc<RefCell<WebContext>>,
    guard: Guard,
    ask_download: Rc<Cell<bool>>,
    download_dir: Rc<RefCell<PathBuf>>,
    safe_browsing: Rc<Cell<bool>>,
}

/// Tabs and groups are numbered from one row.
fn new_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// True for the addresses a page may open a window at.
fn may_open(url: &str) -> bool {
    url.is_empty() || ["http", "chrome-extension://", "about:", "blob:"].iter().any(|p| url.starts_with(p))
}

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

fn search_prefix(engine: &str) -> &'static str {
    match engine {
        "google" => "https://www.google.com/search?q=",
        "bing" => "https://www.bing.com/search?q=",
        _ => "https://duckduckgo.com/?q=",
    }
}

fn normalize(text: &str, engine: &str) -> String {
    let t = text.trim();
    if t.starts_with("http://") || t.starts_with("https://") {
        t.to_string()
    } else if t.contains('.') && !t.contains(' ') {
        format!("https://{t}")
    } else {
        format!("{}{}", search_prefix(engine), encode(t))
    }
}

// The address bar shows the searched words instead of the results URL.
fn search_query(url: &str) -> Option<String> {
    // Results pages may put other parameters before q=.
    let params = ["duckduckgo", "google", "bing"].iter().find_map(|e| url.strip_prefix(search_prefix(e).strip_suffix("q=")?))?;
    decode(params.split('&').find_map(|p| p.strip_prefix("q="))?)
}

/// The text of an address part: %XX and + taken back.
fn decode(part: &str) -> Option<String> {
    let b = part.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// The engine reports the new tab page's address as empty once it has loaded.
fn is_new_tab(url: &str) -> bool {
    url.is_empty() || url.starts_with("data:")
}

/// Secret of this run, written into the new tab page: a web page cannot read it, so cannot change the boxes.
fn page_key() -> &'static str {
    static KEY: OnceLock<String> = OnceLock::new();
    KEY.get_or_init(|| (0..2).map(|_| format!("{:016x}", RandomState::new().build_hasher().finish())).collect())
}

// New tab page: clock, date and the first bookmarks. The address bar shows nothing for it.
fn new_tab_url(store: &Store, private: bool) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let tiles: String = store
        .tiles()
        .iter()
        .map(|b| {
            let icon = if b.icon.is_empty() { String::new() } else { format!("<img src=\"{}\" alt=\"\" onerror=\"this.remove()\">", esc(&b.icon)) };
            format!("<a href=\"{0}\" data-url=\"{0}\">{icon}<span>{1}</span><b class=x title=Kaldır>×</b></a>", esc(&b.url), esc(&b.name))
        })
        .collect();
    let label = if private { concat!("<div class=p>", include_str!("incognito.svg"), "Gizli Mod</div>") } else { "" };
    let parts = look_of(store, private);
    let text = |k: &str| parts[k].as_str().unwrap_or_default().to_string();
    let mut picture = String::new();
    if !private && !store.background.is_empty() {
        // Shadow keeps the date readable on a bright picture.
        let _ = write!(picture, "<style>html{{background:url({}) center/cover no-repeat}}body{{background:transparent;text-shadow:0 1px 8px #000}}#date{{color:#e2e2ec}}</style>", store.background);
    }
    let html = include_str!("newtab.html")
        .replace("{{THEMES}}", include_str!("theme.css"))
        .replace("{{THEME}}", &text("theme"))
        .replace("{{CLASS}}", &text("cls"))
        .replace("{{VARS}}", &text("vars"))
        .replace("{{CSS}}", &text("css"))
        .replace("{{WALL}}", &text("wall"))
        .replace("{{COLOUR}}", &text("colour"))
        .replace("{{KEY}}", page_key()).replace("{{LABEL}}", label).replace("{{TILES}}", &tiles) + &picture;
    format!("data:text/html;charset=utf-8,{}", encode(&html))
}

/// Everything about a new tab page that the looks settings change, so an open page can be repainted in place.
fn look_of(store: &Store, private: bool) -> serde_json::Value {
    let s = &store.settings;
    let shown = s.shown();
    let part = |k: &str| shown[k].as_str().unwrap_or_default().to_string();
    let mut theme = s.theme.as_str();
    let mut css = String::new();
    // A private tab stays black, and the user's own theme has its own background.
    if !private && theme != "custom" && s.bg_color != store::BG {
        // A colour the user chose stays, with the text that can be read on it.
        let _ = write!(css, "html,body{{background:{}}}", s.bg_color);
        let light = luminance(&s.bg_color) > 128;
        if light != (theme == "light") {
            theme = if light { "light" } else { "black" };
        }
    }
    if !private && !store.background.is_empty() {
        theme = "black";
    }
    if !s.animations {
        css.push_str("*{transition:none!important}");
    }
    let classes = [(s.sharp, "sharp"), (private, "private"), (shown["bright"] == true, "bright")];
    let mut vars = format!("--cbg:{};--cbar:{};--ctext:{}", part("bg"), part("bar"), part("text"));
    if !s.accent.is_empty() {
        let _ = write!(vars, ";--accent:{}", part("accent"));
    }
    let colour = if private { "#ffffff".into() } else { part("wall") };
    json!({
        "theme": theme, "cls": classes.iter().filter(|c| c.0).map(|c| c.1).collect::<Vec<_>>().join(" "), "vars": vars, "css": css,
        "wall": if s.wall == "off" { "" } else { &s.wall }, "colour": colour,
    })
}

/// How light a #rrggbb colour looks, 0 to 255.
fn luminance(color: &str) -> u32 {
    let part = |i: usize| u32::from_str_radix(color.get(i..i + 2).unwrap_or("0"), 16).unwrap_or(0);
    (part(1) * 299 + part(3) * 587 + part(5) * 114) / 1000
}

/// What our bars take from the top and from the bottom of the window: nothing while a video fills the screen.
fn edges(window: &Window) -> (f64, f64) {
    let bar = BAR_H.load(Ordering::Relaxed) as f64;
    // Windows only: the Mac window can be full screen with its bars on.
    if cfg!(windows) && window.fullscreen().is_some() {
        (0.0, 0.0)
    } else if PANEL.load(Ordering::Relaxed) {
        (TOP_H, 0.0)
    } else if BAR_ON_TOP.load(Ordering::Relaxed) {
        (TOP_H + bar, 0.0)
    } else {
        (TOP_H, bar)
    }
}

fn content_bounds(window: &Window) -> Rect {
    let s = window.inner_size().to_logical::<f64>(window.scale_factor());
    let (top, bar) = edges(window);
    Rect {
        position: LogicalPosition::new(0.0, top).into(),
        size: LogicalSize::new(s.width, (s.height - top - bar).max(1.0)).into(),
    }
}

/// Same size as the page area but outside the window, so it can paint unseen.
fn parked_bounds(window: &Window) -> Rect {
    let s = window.inner_size().to_logical::<f64>(window.scale_factor());
    let (top, bar) = edges(window);
    Rect {
        position: LogicalPosition::new(s.width + 100.0, top).into(),
        size: LogicalSize::new(s.width, (s.height - top - bar).max(1.0)).into(),
    }
}

/// Where `name` can be saved in `folder` without overwriting what is there.
fn free_name(folder: &Path, name: &str) -> PathBuf {
    let (stem, end) = match name.rsplit_once('.') {
        Some((stem, end)) if !stem.is_empty() => (stem, format!(".{end}")),
        _ => (name, String::new()),
    };
    let mut at = folder.join(name);
    let mut n = 1;
    while at.exists() {
        at = folder.join(format!("{stem} ({n}){end}"));
        n += 1;
    }
    at
}

/// `url` is loaded, unless the view is for a window `opener` asked for: the engine loads that one itself.
fn make_view(e: &Engine, id: u32, url: &str, private: bool, zoom: u64, opener: Option<&platform::Opener>) -> WebView {
    let title = e.proxy.clone();
    #[cfg(not(windows))]
    let (done, ask, hwnd, folder) = (e.proxy.clone(), e.ask_download.clone(), platform::handle(&e.window), e.download_dir.clone());
    let (message, load) = (e.proxy.clone(), e.proxy.clone());
    let bounds = content_bounds(&e.window);
    let mut ctx = e.ctx.borrow_mut();
    let builder = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_initialization_script(include_str!("ddg.js"))
        .with_initialization_script_for_main_only(include_str!("resume.js"), true)
        .with_initialization_script_for_main_only(include_str!("volume.js"), false)
        .with_incognito(private)
        .with_visible(false)
        .with_bounds(bounds)
        .with_document_title_changed_handler(move |t| {
            let _ = title.send_event(Msg::Title(id, t));
        })
;
    // Recorded here, not on completion: a small file can finish while the question is still open. Windows asks in
    // Wisp's own box instead (below).
    #[cfg(not(windows))]
    let builder = builder.with_download_started_handler(move |url, path| {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let short: String = url.chars().take(200).collect();
            let allow = !ask.get() || platform::confirm(hwnd, &format!("\"{name}\" indirilsin mi?\n\n{short}"));
            // A folder that is gone (unplugged disk) falls back to the engine's own.
            if allow && folder.borrow().is_dir() {
                *path = free_name(&folder.borrow(), &name);
            }
            if allow && !private {
                let _ = done.send_event(Msg::Downloaded(path.to_string_lossy().into_owned(), url));
            }
            allow
        });
    #[cfg(windows)]
    let builder = if private {
        builder
    } else {
        builder.with_initialization_script_for_main_only(include_str!("keys_win.js").replace("/*KEYS*/", include_str!("keys.js")), true)
    };
    // Ctrl with the wheel, + and - zoom, as in other browsers.
    #[cfg(windows)]
    let builder = builder.with_hotkeys_zoom(true);
    let mut builder = platform::prepare(
        builder,
        private,
        opener,
        move |body| {
            let _ = message.send_event(Msg::Page(body));
        },
        move |u| {
            let _ = load.send_event(Msg::Url(id, u));
            let _ = load.send_event(Msg::Loaded(id));
        },
    );
    if opener.is_none() {
        builder = builder.with_url(url);
    }
    #[cfg(target_os = "macos")]
    {
        builder = popups(builder, e, id, private);
    }
    let view = builder.build_as_child(&e.window).expect("webview");
    let (pu, pp, pl) = (e.proxy.clone(), e.proxy.clone(), e.proxy.clone());
    let (pi, pf, pm, pc) = (e.proxy.clone(), e.proxy.clone(), e.proxy.clone(), e.proxy.clone());
    platform::hook(
        &view,
        &e.guard,
        private,
        move |u| {
            let _ = pu.send_event(Msg::Url(id, u));
        },
        move |u, popup| {
            let _ = pp.send_event(Msg::Popup(id, u, popup));
        },
        move || {
            let _ = pl.send_event(Msg::Loaded(id));
        },
        move |icon| {
            let _ = pi.send_event(Msg::Icon(id, icon));
        },
        move || {
            let _ = pf.send_event(Msg::PageFocused);
        },
        move |body| {
            let _ = pm.send_event(Msg::Page(body));
        },
        move || {
            let _ = pc.send_event(Msg::Closed(id));
        },
    );
    #[cfg(windows)]
    {
        let full = e.proxy.clone();
        let audio = e.proxy.clone();
        let zoomed = e.proxy.clone();
        platform::on_zoom(&view, move |percent| {
            let _ = zoomed.send_event(Msg::Zoomed(id, percent));
        });
        platform::on_audio(&view, move |on| {
            let _ = audio.send_event(Msg::Audio(id, on));
        });
        platform::on_fullscreen(&view, move |on| {
            let _ = full.send_event(Msg::Fullscreen(id, on));
        });
        let (asked, moved) = (e.proxy.clone(), e.proxy.clone());
        platform::on_download(
            &view,
            move |number, url, path| {
                let _ = asked.send_event(Msg::Download(Pending { number, url, path, private }));
            },
            move |number, bytes| {
                let _ = moved.send_event(Msg::Progress(number, bytes));
            },
        );
        let key = e.proxy.clone();
        platform::shortcuts(&view, move |command| {
            let _ = key.send_event(Msg::Command(command));
        });
        if !private {
            let ask = e.proxy.clone();
            platform::on_keys(&view, move |address, body| {
                let _ = ask.send_event(Msg::Keys(id, address, body));
            });
        }
    }
    platform::safe_browsing(&view, e.safe_browsing.get());
    let _ = view.zoom(zoom as f64 / 100.0);
    // Created hidden (it would flash at a default position), then shown outside the window.
    let _ = view.set_bounds(parked_bounds(&e.window));
    let _ = view.set_visible(true);
    view
}

/// WebKit wants the view of a new window at once, so it is made here and handed to the tabs afterwards.
#[cfg(target_os = "macos")]
fn popups<'a>(builder: WebViewBuilder<'a>, e: &Engine, from: u32, private: bool) -> WebViewBuilder<'a> {
    let e = e.clone();
    builder.with_new_window_req_handler(move |url, features| {
        if !may_open(&url) {
            return wry::NewWindowResponse::Deny;
        }
        let id = new_id();
        let view = make_view(&e, id, "", private, 100, Some(&features.opener.target_configuration));
        let popup = platform::Popup::new(id, view);
        let page = popup.page();
        let _ = e.proxy.send_event(Msg::Popup(from, url, popup));
        wry::NewWindowResponse::Create { webview: page }
    })
}

/// Cuts the toolbar page down to the title strip, the bottom bar and `drop`, the [x, y, width, height] of the open box.
fn shape(window: &Window, ui: &WebView, drop: Option<[f64; 4]>) {
    let scale = window.scale_factor();
    let size = window.inner_size();
    let px = |v: f64| (v * scale).round() as i32;
    let (top, bar) = edges(window);
    let drop = drop.filter(|_| top > 0.0); // a video over the whole screen hides an open box too
    let mut corner = if SHARP.load(Ordering::Relaxed) { 6.0 } else { 28.0 };
    // A rectangle rounded by its own width is a circle.
    // shortcut: macOS cuts no corners, so it grows as a square there; a real circle needs a mask layer in mac.rs.
    if let Some(d) = drop.filter(|_| ROUND.load(Ordering::Relaxed)) {
        corner = d[2];
    }
    platform::cut(ui, size.width as i32, size.height as i32, px(top), px(bar), drop.map(|r| r.map(px)), px(corner));
}

/// The toolbar page covers the whole window and is cut to what it shows; pages sit between strip and bar.
fn layout(window: &Window, ui: &WebView, tabs: &[Tab], drop: Option<[f64; 4]>) {
    let s = window.inner_size().to_logical::<f64>(window.scale_factor());
    let _ = ui.set_bounds(Rect { position: LogicalPosition::new(0.0, 0.0).into(), size: LogicalSize::new(s.width, s.height).into() });
    for t in tabs {
        if let Some(v) = &t.view {
            let _ = v.set_bounds(if t.loaded { content_bounds(window) } else { parked_bounds(window) });
        }
    }
    shape(window, ui, drop);
}

/// The page scales its own sound (volume.js); zero also mutes the engine, which nothing can get past.
fn apply_volume(t: &Tab) {
    if let Some(v) = &t.view {
        platform::mute(v, t.volume == 0);
        let _ = v.evaluate_script(&format!("window.__weakVolume && __weakVolume({})", t.volume));
    }
}

struct App {
    asks: Vec<Pending>, // downloads waiting for a yes or no
    #[cfg_attr(not(windows), allow(dead_code))]
    coming: std::collections::BTreeMap<u32, (i64, i64)>, // accepted ones still coming in
    #[cfg_attr(not(windows), allow(dead_code))]
    shown_progress: String,
    engine: Engine,
    store: Store,
    tabs: Vec<Tab>,
    groups: Vec<Group>,
    last: Vec<Bookmark>, // last time's tabs, until the offer to bring them back is answered
    active: u32,
    unlocked: Option<Instant>, // until when the password list is open
    private: bool, // private mode: only private tabs and groups are shown
    other: u32,    // the tab shown when the mode was last left
    drop: Option<[f64; 4]>, // the open box next to a bar
    // When to give the shown page its white default back (it is dark while the page redraws).
    whiten_at: Option<Instant>,
    panel: Option<WebView>, // the owner's own page, a mode like the private one; dropped when left
    opening: bool,
    closed: Vec<String>,   // addresses of closed tabs, for reopening; never written down
    start: Option<String>, // the link the program was started with
    #[cfg(windows)]
    owner: String, // names our saved passwords (desktop::id)
    // Until then a page taking the focus is our own reload, not a click that should close the open panel.
    own_focus: Instant,
    ext_dir: PathBuf,
}

impl App {
    fn switch(&mut self, id: u32) {
        #[cfg(windows)]
        if id != self.active && self.engine.window.fullscreen().is_some() {
            if let Some(v) = self.current().and_then(|t| t.view.as_ref()) {
                let _ = v.evaluate_script("document.exitFullscreen()");
            }
            self.engine.window.set_fullscreen(None);
        }
        let zoom = self.store.settings.zoom;
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == self.active) {
            t.last_active = Instant::now();
        }
        self.panel = None;
        self.active = id;
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            if t.view.is_none() {
                if is_new_tab(&t.url) {
                    t.url = new_tab_url(&self.store, t.private);
                }
                t.loaded = false;
                t.ready_at = None;
                t.view = Some(make_view(&self.engine, t.id, &t.url, t.private, zoom, None));
            }
        }
        self.show_active();
    }

    /// Shows the active tab's page and hides the rest. While it is still loading the old page stays.
    fn show_active(&mut self) {
        let Some(t) = self.tabs.iter().find(|t| t.id == self.active && t.loaded) else { return };
        if let Some(v) = &t.view {
            let _ = v.set_bounds(content_bounds(&self.engine.window));
            // A background page may have dropped its picture: redraw on dark, not white.
            platform::background(v, true);
            self.whiten_at = Some(Instant::now() + Duration::from_millis(400));
            let _ = v.set_visible(true);
            platform::memory_low(v, false);
        }
        for v in self.tabs.iter().filter(|t| t.id != self.active).filter_map(|t| t.view.as_ref()) {
            let _ = v.set_visible(false);
            platform::memory_low(v, true);
        }
    }


    fn open_tab(&mut self, url: Option<String>) {
        let url = url.unwrap_or_else(|| new_tab_url(&self.store, self.private));
        let id = new_id();
        self.tabs.push(Tab::new(id, url, self.private));
        self.switch(id);
    }

    /// The groups of last time, with their tabs asleep until clicked.
    fn restore_groups(&mut self) {
        for saved in self.store.groups() {
            let group = new_id();
            for t in saved.tabs {
                let id = new_id();
                let url = if t.url.is_empty() { new_tab_url(&self.store, false) } else { t.url.clone() };
                self.tabs.push(Tab { title: t.name, icon: t.icon, recorded: t.url, group: Some(group), ..Tab::new(id, url, false) });
            }
            self.groups.push(Group { id: group, name: saved.name, color: saved.color, private: false });
        }
    }

    /// Writes the groups and their tabs down, private ones left out.
    fn keep_groups(&mut self) {
        let saved: Vec<_> = self
            .groups
            .iter()
            .filter(|g| !g.private)
            .map(|g| {
                let tabs = self.tabs.iter().filter(|t| t.group == Some(g.id)).map(|t| {
                    let url = if is_new_tab(&t.url) { String::new() } else { t.url.clone() };
                    Bookmark { name: t.title.clone(), url, folder: String::new(), icon: t.icon.clone() }
                });
                SavedGroup { name: g.name.clone(), color: g.color.clone(), tabs: tabs.collect() }
            })
            .collect();
        self.store.save_groups(&saved);
    }

    /// Writes down the open tabs outside groups, private ones left out.
    fn keep_tabs(&mut self) {
        let mut open: Vec<_> = self
            .tabs
            .iter()
            .filter(|t| !t.private && t.group.is_none() && !is_new_tab(&t.url))
            .map(|t| Bookmark { name: t.title.clone(), url: t.url.clone(), folder: if t.pinned { PINNED.into() } else { String::new() }, icon: t.icon.clone() })
            .collect();
        // Opened and closed again without answering: last time's tabs are offered once more.
        if open.iter().all(|b| b.folder == PINNED) {
            open.extend(self.last.iter().cloned());
        }
        self.store.save_tabs(&open);
    }

    /// Last time's pinned tabs are there at once; the rest wait to be asked for.
    fn restore_pinned(&mut self) {
        let (pinned, rest): (Vec<_>, Vec<_>) = self.store.last_tabs().into_iter().partition(|b| b.folder == PINNED);
        for t in pinned {
            self.tabs.push(Tab { title: t.name, icon: t.icon, recorded: t.url.clone(), pinned: true, ..Tab::new(new_id(), t.url, false) });
        }
        self.last = rest;
    }

    #[cfg(windows)]
    fn pinned(&self, id: u32) -> bool {
        self.tabs.iter().any(|t| t.id == id && t.pinned)
    }

    /// Brings last time's tabs back, asleep but for the one shown.
    fn restore_tabs(&mut self) {
        let blank = self.current().filter(|t| is_new_tab(&t.url) && t.group.is_none()).map(|t| t.id);
        let mut first = None;
        for t in std::mem::take(&mut self.last) {
            let id = new_id();
            first.get_or_insert(id);
            self.tabs.push(Tab { title: t.name, icon: t.icon, recorded: t.url.clone(), ..Tab::new(id, t.url, false) });
        }
        if let Some(first) = first {
            self.switch(first);
            self.tabs.retain(|t| Some(t.id) != blank);
        }
    }

    /// Puts a tab before the tab `before` (0: at the end), in the group `group` (0: in none).
    fn move_tab(&mut self, id: u32, before: u32, group: u32) {
        let Some(from) = self.tabs.iter().position(|t| t.id == id) else { return };
        if before == id {
            return;
        }
        let mut tab = self.tabs.remove(from);
        tab.group = self.groups.iter().find(|g| g.id == group && g.private == tab.private).map(|g| g.id);
        let to = self.tabs.iter().position(|t| t.id == before).unwrap_or(self.tabs.len());
        tab.pinned &= tab.group.is_none();
        self.tabs.insert(to, tab);
        self.tabs.sort_by_key(|t| !t.pinned); // stable: pinned ones stay in front, the order within each kept
    }

    /// Private mode opens like a fresh browser; leaving it goes back to where the ordinary tabs were.
    /// The private tabs stay until the program is closed.
    fn set_private(&mut self, on: bool) {
        if on == self.private {
            return;
        }
        self.private = on;
        self.chime(if on { Sound::Private } else { Sound::Public });
        let back = std::mem::replace(&mut self.other, self.active);
        let mine = |t: &&Tab| t.private == on;
        let target = self.tabs.iter().find(|t| t.id == back && mine(t)).or_else(|| self.tabs.iter().rfind(|t| mine(t) && t.group.is_none()));
        match target.map(|t| t.id) {
            Some(id) => self.switch(id),
            None => self.open_tab(None),
        }
    }

    fn chime(&self, sound: Sound) {
        if self.store.settings.sounds {
            sound::play(sound);
        }
    }

    /// A tab for a window the page in tab `from` asked for.
    fn open_popup(&mut self, from: u32, url: String, popup: platform::Popup) {
        let Some(opener) = self.tabs.iter().find(|t| t.id == from) else { return };
        let Some(page) = &opener.view else { return };
        if opener.private != self.private {
            return; // a page of the mode that is not on screen
        }
        let (private, zoom) = (opener.private, self.store.settings.zoom);
        let engine = &self.engine;
        let (id, view) = popup.finish(page, &url, |with| {
            let id = new_id();
            (id, make_view(engine, id, "", private, zoom, Some(with)))
        });
        let _ = view.zoom(zoom as f64 / 100.0);
        let url = if url.is_empty() { "about:blank".into() } else { url };
        self.tabs.push(Tab { opener: Some(from), view: Some(view), loaded: true, ..Tab::new(id, url, private) });
        self.switch(id);
    }

    /// Closes a tab and, if it was the shown one, shows `then`, or a neighbour of its group, or the last loose tab.
    /// There is always a tab: closing the only one leaves an empty one.
    fn close(&mut self, id: u32, then: Option<u32>) {
        // The closed page stays on screen until the next one is shown, so there is no gap.
        let closed = self.tabs.iter().position(|t| t.id == id).map(|i| self.tabs.remove(i));
        if let Some(c) = closed.as_ref().filter(|c| !c.private && !is_new_tab(&c.url)) {
            self.closed.push(c.url.clone());
            let extra = self.closed.len().saturating_sub(25);
            self.closed.drain(..extra);
        }
        if id == self.active {
            let private = self.private;
            let shown = || self.tabs.iter().filter(move |t| t.private == private);
            let group = closed.as_ref().and_then(|c| c.group);
            let next = then
                .and_then(|w| shown().find(|t| t.id == w))
                .or_else(|| group.and_then(|g| shown().rfind(|t| t.group == Some(g))))
                .or_else(|| shown().rfind(|t| t.group.is_none()));
            match next.map(|t| t.id) {
                Some(next) => self.switch(next),
                None => self.open_tab(None),
            }
        }
        drop(closed);
    }

    /// Redraws the open new tab pages, so a new background or box shows at once.
    /// New tab pages take the new looks where they are: loading them again would blink their icons away.
    fn repaint_new_tabs(&mut self) {
        for t in self.tabs.iter_mut().filter(|t| is_new_tab(&t.url)) {
            t.url = new_tab_url(&self.store, t.private);
            if let Some(v) = &t.view {
                let _ = v.evaluate_script(&format!("window.repaint && repaint({})", look_of(&self.store, t.private)));
            }
        }
    }

    fn refresh_new_tab(&mut self) {
        for t in self.tabs.iter_mut().filter(|t| is_new_tab(&t.url)) {
            t.url = new_tab_url(&self.store, t.private);
            if let Some(v) = &t.view {
                self.own_focus = Instant::now() + Duration::from_millis(800);
                let _ = v.load_url(&t.url);
            }
        }
    }

    fn apply_settings(&mut self) {
        let s: &Settings = &self.store.settings;
        BAR_H.store(match s.bar_size.as_str() {
            "small" => 88,
            "big" => 112,
            _ => 100,
        }, Ordering::Relaxed);
        BAR_ON_TOP.store(s.bar_top, Ordering::Relaxed);
        #[cfg(windows)]
        {
            *desktop::KEYS.write().unwrap() = s.keys;
        }
        SHARP.store(s.sharp, Ordering::Relaxed);
        self.engine.guard.block_popups.set(s.block_popups);
        self.engine.guard.block_permissions.set(s.block_permissions);
        self.engine.ask_download.set(s.ask_download);
        *self.engine.download_dir.borrow_mut() = PathBuf::from(&s.download_dir);
        self.engine.guard.block_ads.set(s.block_ads);
        self.engine.safe_browsing.set(s.safe_browsing);
        for v in self.tabs.iter().filter_map(|t| t.view.as_ref()) {
            platform::safe_browsing(v, s.safe_browsing);
            #[cfg(target_os = "macos")]
            platform::refresh(v, &self.engine.guard);
            let _ = v.zoom(s.zoom as f64 / 100.0);
        }
    }

    fn current(&self) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == self.active)
    }

    fn record(&mut self, id: u32) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id)
            && !t.private
            && t.url.starts_with("http")
            && t.recorded != t.url
            && !t.title.is_empty()
        {
            t.recorded = t.url.clone();
            self.store.add_visit(&t.url, &t.title);
        }
    }

    fn state(&self) -> serde_json::Value {
        let list: Vec<_> = self
            .tabs
            .iter()
            .filter(|t| t.private == self.private)
            .map(|t| json!({ "id": t.id, "title": t.title, "icon": t.icon, "sleeping": t.view.is_none(), "pinned": t.pinned, "loud": t.audible && t.view.is_some(), "muted": t.volume == 0, "private": t.private, "group": t.group.unwrap_or(0) }))
            .collect();
        let groups: Vec<_> = self.groups.iter().filter(|g| g.private == self.private).map(|g| json!({ "id": g.id, "name": g.name, "color": g.color })).collect();
        let real = self.current().map(|t| t.url.clone()).unwrap_or_default();
        let blank = is_new_tab(&real);
        let shown = if blank { String::new() } else { search_query(&real).unwrap_or_else(|| real.clone()) };
        json!({
            "tabs": list, "groups": groups, "active": self.active, "url": shown, "private": self.private, "personal": personal_title(), "panel": self.panel.is_some(), "restore": if self.private { 0 } else { self.last.len() },
            "volume": self.current().map_or(100, |t| t.volume),
            "ask": self.asks.first().map(|a| json!({ "id": a.number, "name": a.name(), "host": adblock::host_of(&a.url) })),
            "saveable": !self.private && !blank,
            "bm": self.store.bookmarks.iter().find(|b| b.url == real).map(|b| json!({ "name": b.name, "folder": b.folder })),
            "bookmarks": self.store.bookmarks_json(),
            "settings": self.store.settings.to_json(),
        })
    }

    /// Megabytes per awake tab. A process drawing several tabs is split between them.
    fn weights(&self, renderers: &[platform::Renderer], total: u64) -> serde_json::Value {
        let tabs: serde_json::Map<String, serde_json::Value> = self
            .tabs
            .iter()
            .filter_map(|t| {
                let frame = platform::frame_id(t.view.as_ref()?);
                let bytes: u64 = renderers.iter().filter(|r| r.frames.contains(&frame)).map(|r| r.bytes / r.frames.len() as u64).sum();
                (bytes > 0).then(|| (t.id.to_string(), json!(bytes >> 20)))
            })
            .collect();
        json!({ "tabs": tabs, "total": total >> 20 })
    }

    /// The downloads list drawn by the toolbar webview, newest first.
    fn downloads(&self) -> serde_json::Value {
        let items: Vec<serde_json::Value> = self
            .store
            .downloads()
            .iter()
            .rev()
            .filter(|d| std::path::Path::new(&d.path).exists()) // unfinished or deleted files are not listed
            .map(|d| json!({ "title": PathBuf::from(&d.path).file_name().map(|n| n.to_string_lossy().into_owned()), "path": d.path, "url": d.url }))
            .collect();
        json!(items)
    }

    /// The saved sites, and while the list is open the user names too; never the passwords.
    #[cfg(windows)]
    fn send_passwords(&self, ui: &WebView) {
        let open = self.unlocked.is_some();
        let all: Vec<_> = vault::list(&self.owner).into_iter().map(|(site, user)| (site, if open { user } else { String::new() })).collect();
        let _ = ui.evaluate_script(&format!("showPasswords({}, {open})", json!(all)));
    }

    #[cfg(windows)]
    fn verified(&mut self, ui: &WebView, check: vault::Check, what: &str, site: &str, user: &str) {
        let hwnd = platform::handle(&self.engine.window);
        // No PIN set up: the Windows account's own password is asked for, and only an account without one is let by.
        let check = if check == vault::Check::Unavailable { vault::account_password(hwnd) } else { check };
        let allowed = check == vault::Check::Yes
            || (check == vault::Check::Unavailable && platform::confirm(hwnd, "Bu bilgisayarda Windows PIN'i ya da şifresi yok.\n\nŞifre yine de açılsın mı?"));
        if !allowed {
            return;
        }
        match what {
            "pw_open" => {
                self.unlocked = Some(Instant::now() + PW_OPEN);
                self.send_passwords(ui);
                let _ = ui.evaluate_script(&format!("showSite({})", json!(site)));
                return;
            }
            "pw_export" => return self.export_passwords(ui),
            _ => {}
        }
        let Some(password) = vault::password(&self.owner, site, user) else { return };
        let script = if what == "pw_copy" {
            format!("passwordCopied({})", vault::copy(hwnd, &password))
        } else {
            format!("showPassword({})", json!({ "site": site, "user": user, "password": password, "edit": what == "pw_edit" }))
        };
        let _ = ui.evaluate_script(&script);
    }

    /// Writes every saved password to a file the user names, in the columns other browsers read.
    #[cfg(windows)]
    fn export_passwords(&mut self, ui: &WebView) {
        let rows: Vec<_> = vault::list(&self.owner).into_iter().filter_map(|(site, user)| vault::password(&self.owner, &site, &user).map(|p| (site, user, p))).collect();
        let said = if rows.is_empty() {
            "Kayıtlı şifre yok".into()
        } else {
            let Some(file) = platform::save_file(platform::handle(&self.engine.window), "Wisp Şifreleri.csv") else { return };
            match std::fs::write(file, import::to_csv(&rows)) {
                Ok(()) => format!("Dışa aktarıldı: {} şifre. Dosyada şifreler açık yazılı, işin bitince sil", rows.len()),
                Err(_) => "Dosya yazılamadı".into(),
            }
        };
        let _ = ui.evaluate_script(&format!("importDone({})", json!(said)));
    }

    /// What the password script of the page in tab `id` asked.
    #[cfg(windows)]
    fn keys(&mut self, id: u32, address: &str, body: &str) {
        let parse = |t: &str| serde_json::from_str::<serde_json::Value>(t).unwrap_or_default();
        let message = parse(body);
        let asked = parse(message["text"].as_str().unwrap_or(""));
        let Some(view) = self.tabs.iter().find(|t| t.id == id && !t.private).and_then(|t| t.view.as_ref()) else { return };
        // The site is the one the engine says the message came from, never the page's own words.
        let (Some(number), Some(site), Some(user)) = (message["wispKeys"].as_u64(), vault::site(address), asked["user"].as_str()) else { return };
        // A change-password form has no name box: with one entry for the site, it is that one's new password.
        let only = user.is_empty().then(|| vault::list(&self.owner).into_iter().filter(|(s, _)| *s == site).collect::<Vec<_>>()).filter(|l| l.len() == 1);
        let user = only.as_ref().filter(|_| asked["k"] == "save").map_or(user, |l| l[0].1.as_str());
        // Saving: a name left empty is only the nameless entry.
        let saved = || vault::list(&self.owner).into_iter().find(|(s, u)| *s == site && u == user);
        match asked["k"].as_str() {
            Some("want") => {
                let mut names: Vec<String> = vault::list(&self.owner).into_iter().filter(|(s, u)| *s == site && (user.is_empty() || u == user)).map(|(_, u)| u).collect();
                if names.len() > 1 {
                    names.retain(|u| !u.is_empty());
                }
                // More than one and none named: the page lists them for the person to choose, no password yet.
                let found = match names.as_slice() {
                    [] => None,
                    [u] => vault::password(&self.owner, &site, u).map(|p| json!({ "user": u, "password": p }).to_string()),
                    many => Some(json!({ "users": many }).to_string()),
                };
                // The page may have moved on meanwhile: only the site that asked gets the answer.
                if view.url().ok().and_then(|now| vault::site(&now)).as_ref() == Some(&site) {
                    platform::post(view, &json!({ "id": number, "found": found }).to_string());
                }
            }
            Some("save") => {
                let Some(password) = asked["password"].as_str().filter(|p| !p.is_empty()) else { return };
                let known = saved();
                if known.is_some() && vault::password(&self.owner, &site, user).as_deref() == Some(password) {
                    return;
                }
                let what = if known.is_some() { "güncellensin" } else { "kaydedilsin" };
                let host = site.split_once("://").map_or(site.as_str(), |(_, h)| h);
                let hwnd = platform::handle(&self.engine.window);
                if platform::confirm(hwnd, &format!("{host} için şifre {what} mi?\n\n{user}")) && !vault::save(&self.owner, &site, user, password) {
                    platform::alert(hwnd, "Şifre kaydedilemedi.");
                }
            }
            _ => {}
        }
    }

    /// The person's answer for a held download.
    #[cfg(windows)]
    fn answer_download(&mut self, ui: &WebView, number: u32, yes: bool) {
        let Some(at) = self.asks.iter().position(|a| a.number == number) else { return };
        let ask = self.asks.remove(at);
        let folder = self.engine.download_dir.borrow().clone();
        // A folder that is gone (unplugged disk) falls back to the engine's own.
        let path = if folder.is_dir() { free_name(&folder, &ask.name()) } else { ask.path.clone() };
        platform::answer_download(number, yes.then_some(path.as_path()));
        if yes {
            if !ask.private {
                self.store.add_download(&path.to_string_lossy(), &ask.url);
            }
            self.coming.insert(number, (0, 0));
            self.show_progress(ui);
        }
    }

    /// "İndiriliyor %45" in the title strip while accepted downloads come in.
    #[cfg(windows)]
    fn show_progress(&mut self, ui: &WebView) {
        let text = progress_text(&self.coming.values().copied().collect::<Vec<_>>());
        if text != self.shown_progress {
            let _ = ui.evaluate_script(&format!("downloading({})", json!(text)));
            self.shown_progress = text;
        }
    }

    /// What a Ctrl shortcut does (desktop::shortcut names them).
    #[cfg(windows)]
    fn command(&mut self, ui: &WebView, name: &str) {
        // The tabs side by side with the shown one: the strip's own, or its group's.
        let group = self.current().and_then(|t| t.group);
        let row: Vec<u32> = self.tabs.iter().filter(|t| t.private == self.private && t.group == group).map(|t| t.id).collect();
        let at = row.iter().position(|&id| id == self.active).unwrap_or(0);
        let mut ask_bar = "";
        match name {
            "new" => {
                self.chime(Sound::Tab);
                self.open_tab(None);
                ask_bar = "new";
            }
            "reopen" => {
                if let Some(url) = self.closed.pop() {
                    self.open_tab(Some(url));
                }
            }
            "close" if !self.pinned(self.active) => {
                self.chime(Sound::Close);
                self.close(self.active, None);
            }
            // Through the bar, which covers the window first; a full screen video has none.
            "private" if self.engine.window.fullscreen().is_some() => self.set_private(!self.private),
            "next" | "prev" if row.len() > 1 => {
                let step = if name == "next" { 1 } else { row.len() - 1 };
                self.switch(row[(at + step) % row.len()]);
            }
            "private" | "address" | "bookmark" | "history" | "downloads" => ask_bar = name,
            digit => {
                // 9 is the last one, as in other browsers.
                if let Ok(n @ 1..=9) = digit.parse::<usize>()
                    && let Some(&id) = if n == 9 { row.last() } else { row.get(n - 1) }
                {
                    self.switch(id);
                }
            }
        }
        // A video over the whole screen has no bars to open anything on.
        if !ask_bar.is_empty() && self.engine.window.fullscreen().is_none() {
            self.own_focus = Instant::now() + Duration::from_millis(800);
            let _ = ui.focus();
            let _ = ui.evaluate_script(&format!("shortcut('{ask_bar}')"));
        }
    }

    /// What İzler shows. Cookies and permissions come back later, each on its own.
    fn send_traces(&mut self, ui: &WebView) {
        let visits: Vec<_> = self.store.history().iter().rev().map(|v| json!([v.time, v.url, v.title])).collect();
        let _ = ui.evaluate_script(&format!("traces('visits', {})", json!(visits)));
        let proxy = self.engine.proxy.clone();
        platform::devtools(ui, "Network.getAllCookies", &json!({}), move |answer| {
            let all: serde_json::Value = serde_json::from_str(&answer).unwrap_or_default();
            let _ = proxy.send_event(Msg::Script(format!("traces('cookies', {})", all["cookies"])));
        });
        let proxy = self.engine.proxy.clone();
        platform::permissions(ui, move |list| {
            let _ = proxy.send_event(Msg::Script(format!("traces('perms', {})", json!(list))));
        });
    }

    /// WebKit does not report address changes inside a page, nor a load that failed: both are looked up.
    #[cfg(target_os = "macos")]
    fn sync_pages(&mut self) {
        for t in &mut self.tabs {
            let Some(v) = &t.view else { continue };
            if let Ok(u) = v.url()
                && u.starts_with("http")
                && u != t.url
            {
                let _ = self.engine.proxy.send_event(Msg::Url(t.id, u));
            }
            if !t.loaded && t.ready_at.is_none() && platform::stalled(v) {
                t.ready_at = Some(Instant::now());
            }
        }
    }

    fn imported(&mut self, marks: Vec<Bookmark>, visits: Vec<store::Visit>) -> String {
        let (marks, pages) = self.store.import(marks, visits);
        if marks > 0 {
            self.refresh_new_tab();
        }
        match (marks, pages) {
            (0, 0) => "Yeni bir şey bulunamadı".into(),
            _ => format!("Aktarıldı: {marks} yer imi, {pages} sayfa"),
        }
    }

    /// Returns true when the browser should close.
    fn ui_message(&mut self, ui: &WebView, v: &serde_json::Value) -> bool {
        let id = v["id"].as_u64().unwrap_or(0) as u32;
        let text = |k: &str| v[k].as_str().unwrap_or("").trim().to_string();
        let number = |k: &str| v[k].as_u64().unwrap_or(0) as u32;
        match v["cmd"].as_str().unwrap_or("") {
            "ad_ready" => self.apply_settings(),
            "ready" if self.current().is_none() => {
                if self.store.settings.startup_sound {
                    sound::play(Sound::Start);
                }
                if self.store.settings.auto_restore {
                    self.restore_tabs();
                }
                let first = self.start.take();
                if first.is_some() || !self.tabs.iter().any(|t| t.group.is_none() && !t.pinned) {
                    self.open_tab(first);
                }
            }
            #[cfg(windows)]
            "download" => self.answer_download(ui, v["id"].as_u64().unwrap_or(0) as u32, v["yes"] == true),
            "restore" if !self.private => {
                if v["yes"] == true {
                    self.restore_tabs();
                } else {
                    self.last.clear();
                }
            }
            "new" => {
                self.chime(Sound::Tab);
                self.open_tab(None);
            }
            "switch" if self.tabs.iter().any(|t| t.id == id && t.private == self.private) => self.switch(id),
            "private" => self.set_private(!self.private),
            #[cfg(windows)]
            "personal" => {
                // It sounds like the private mode it behaves like.
                if self.panel.take().is_some() {
                    self.chime(Sound::Public);
                    self.show_active();
                } else {
                    self.chime(Sound::Private);
                    open_personal(self.engine.proxy.clone());
                }
            }
            "move" => self.move_tab(id, number("before"), number("group")),
            "group_new" => {
                self.chime(Sound::Saved);
                let (id, private) = (new_id(), self.private);
                self.groups.push(Group { id, name: group_name(&text("name")), color: text("color"), private });
            }
            "group_edit" => {
                if let Some(g) = self.groups.iter_mut().find(|g| g.id == number("group")) {
                    (g.name, g.color) = (group_name(&text("name")), text("color"));
                }
            }
            // The tabs are not closed, only taken out.
            "group_del" => {
                let group = number("group");
                self.tabs.iter_mut().filter(|t| t.group == Some(group)).for_each(|t| t.group = None);
                self.groups.retain(|g| g.id != group);
            }
            "close" if self.tabs.iter().any(|t| t.id == id && !t.pinned) => {
                self.chime(Sound::Close);
                self.close(id, None);
            }
            "pin" => {
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id && !t.private) {
                    t.pinned = !t.pinned;
                    t.group = None;
                    self.tabs.sort_by_key(|t| !t.pinned);
                }
            }
            "mute" => {
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                    if t.volume == 0 {
                        t.volume = t.unmuted;
                    } else {
                        t.unmuted = std::mem::replace(&mut t.volume, 0);
                    }
                    apply_volume(t);
                }
            }
            "go" => {
                let url = normalize(&text("text"), &self.store.settings.engine);
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == self.active) {
                    t.url = url.clone();
                    if let Some(w) = &t.view {
                        let _ = w.load_url(&url);
                    }
                }
            }
            "drop" => {
                ROUND.store(v["round"].as_bool().unwrap_or(false), Ordering::Relaxed);
                let n = |k: &str| v[k].as_f64().unwrap_or(0.0);
                self.drop = v["open"].as_bool().unwrap_or(false).then(|| [n("x"), n("y"), n("w"), n("h")]);
                shape(&self.engine.window, ui, self.drop);
            }
            "bm_save" => {
                self.chime(Sound::Saved);
                if let Some(t) = self.current().filter(|t| !t.private && !is_new_tab(&t.url)) {
                    let (url, name) = (t.url.clone(), text("name"));
                    let mut b = Bookmark { name: if name.is_empty() { url.clone() } else { name }, url, folder: text("folder"), icon: t.icon.clone() };
                    match self.store.bookmarks.iter_mut().find(|x| x.url == b.url) {
                        Some(x) => {
                            if b.icon.is_empty() {
                                b.icon = std::mem::take(&mut x.icon);
                            }
                            *x = b;
                        }
                        None => self.store.bookmarks.push(b),
                    }
                    self.store.save_bookmarks();
                }
            }
            "bm_del" => {
                let url = match v["url"].as_str() {
                    Some(u) => u.to_string(),
                    None => self.current().map(|t| t.url.clone()).unwrap_or_default(),
                };
                self.store.bookmarks.retain(|x| x.url != url);
                self.store.save_bookmarks();
            }
            "bm_edit" => self.store.edit_bookmark(&text("url"), &text("name"), &text("folder")),
            "bm_folder" => self.store.rename_folder(&text("from"), &text("to")),
            "suggest" => {
                let q = text("q");
                // [searched words or null, address]; a few extra because repeats of one search collapse.
                let found: Vec<_> = self.store.matches(&q, 20).into_iter().map(|u| json!([search_query(&u), u])).collect();
                let _ = ui.evaluate_script(&format!("showSuggest({})", json!({ "q": q, "urls": found })));
            }
            "downloads" => {
                let _ = ui.evaluate_script(&format!("showDownloads({})", self.downloads()));
            }
            "win_close" => return true,
            "win_min" => self.engine.window.set_minimized(true),
            "win_max" => self.engine.window.set_maximized(!self.engine.window.is_maximized()),
            "win_drag" => {
                let _ = self.engine.window.drag_window();
            }
            "win_top" => {
                if !self.engine.window.is_maximized() {
                    let _ = self.engine.window.drag_resize_window(ResizeDirection::North);
                }
            }
            "volume" => {
                let value = v["value"].as_u64().unwrap_or(100).min(100) as u8;
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == self.active) {
                    t.volume = value;
                    apply_volume(t);
                }
            }
            #[cfg(windows)]
            "download_dir" => {
                let picked = if v["reset"] == true { Some(PathBuf::new()) } else { platform::pick_folder(platform::handle(&self.engine.window)) };
                if let Some(folder) = picked {
                    self.store.settings.download_dir = folder.to_string_lossy().into_owned();
                    self.store.save_settings();
                    self.apply_settings();
                    let _ = ui.evaluate_script(&format!("downloadDir({})", json!(self.store.settings.download_dir)));
                }
            }
            "settings" => {
                self.store.settings.apply(&v["values"]);
                self.store.save_settings();
                self.apply_settings();
                let has = |k: &str| !v["values"][k].is_null();
                if has("bar_top") || has("bar_size") || has("sharp") {
                    layout(&self.engine.window, ui, &self.tabs, self.drop);
                }
                if ["bg_color", "theme", "theme_bg", "theme_bar", "theme_text", "wall", "rain_color", "accent", "sharp", "animations"].into_iter().any(has) {
                    self.repaint_new_tabs();
                }
            }
            "background" => {
                self.store.set_background(&text("data"));
                self.refresh_new_tab();
            }
            #[cfg(windows)]
            "keys_record" => desktop::RECORDING.store(v["on"].as_bool().unwrap_or(false), Ordering::Relaxed),
            "zoom" => {
                let step = v["step"].as_i64().unwrap_or(0);
                let zoom = if step == 0 { 100 } else { self.store.settings.zoom as i64 + step };
                self.store.settings.apply(&json!({ "zoom": zoom.max(30) }));
                self.store.save_settings();
                self.apply_settings();
            }
            "show_file" => {
                // Only shows the file in its folder; downloaded files are never run from here.
                let path = text("path");
                if self.store.downloads().iter().any(|d| d.path == path) {
                    // By full path: a bare name would be looked for next to the program first.
                    #[cfg(windows)]
                    {
                        let explorer = Path::new(&std::env::var_os("SystemRoot").unwrap_or_default()).join("explorer.exe");
                        let _ = std::process::Command::new(explorer).arg(format!("/select,{path}")).spawn();
                    }
                    #[cfg(target_os = "macos")]
                    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
                }
            }
            "traces" => self.send_traces(ui),
            #[cfg(windows)]
            "default_browser" => {
                if !desktop::register_browser() {
                    platform::alert(platform::handle(&self.engine.window), "Wisp varsayılan tarayıcı listesine eklenemedi.");
                }
            }
            #[cfg(windows)]
            "pw_list" => self.send_passwords(ui),
            #[cfg(windows)]
            cmd @ ("pw_open" | "pw_export") => {
                // A site opens for a while on one answer; taking the passwords out asks every time.
                let why = if cmd == "pw_open" { "Şifreleri açmak için doğrula" } else { "Şifreleri dışa aktarmak için doğrula" };
                let (proxy, what, site) = (self.engine.proxy.clone(), cmd.to_string(), text("site"));
                vault::verify(platform::handle(&self.engine.window), why, move |check| {
                    let _ = proxy.send_event(Msg::Verified(check, what, site, String::new()));
                });
            }
            #[cfg(windows)]
            what @ ("pw_show" | "pw_copy" | "pw_edit") if self.unlocked.is_some() => {
                self.verified(ui, vault::Check::Yes, what, &text("site"), v["user"].as_str().unwrap_or(""));
            }
            #[cfg(windows)]
            "pw_save" if self.unlocked.is_some() => {
                let raw = |k: &str| v[k].as_str().unwrap_or("");
                let (site, old, user, password) = (raw("site"), raw("old"), raw("user"), raw("password"));
                let known = vault::list(&self.owner).iter().any(|(s, u)| s == site && u == old);
                if known && !password.is_empty() && vault::save(&self.owner, site, user, password) && user != old {
                    vault::delete(&self.owner, site, old);
                }
                self.send_passwords(ui);
            }
            #[cfg(windows)]
            "pw_del" if self.unlocked.is_some() => {
                let (site, user) = (text("site"), v["user"].as_str().unwrap_or(""));
                if platform::confirm(platform::handle(&self.engine.window), &format!("{site} için kayıtlı şifre silinsin mi?\n\n{user}")) {
                    vault::delete(&self.owner, &site, user);
                }
                self.send_passwords(ui);
            }
            // One thing a site left, or all of them: the toolbar page names what goes.
            "forget" => {
                let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
                let visits: HashSet<_> = list("visits").iter().filter_map(|p| Some((p[0].as_u64()?, p[1].as_str()?.to_string()))).collect();
                if !visits.is_empty() {
                    self.store.remove_visits(&visits);
                }
                for c in list("cookies") {
                    let mut params = json!({ "name": c["name"], "domain": c["domain"], "path": c["path"] });
                    if !c["partitionKey"].is_null() {
                        params["partitionKey"] = c["partitionKey"].clone();
                    }
                    platform::devtools(ui, "Network.deleteCookies", &params, |_| {});
                }
                for origin in list("origins") {
                    // Not "all": that would take the cookies with it.
                    let kinds = "local_storage,indexeddb,cache_storage,service_workers,file_systems,shared_storage,storage_buckets";
                    platform::devtools(ui, "Storage.clearDataForOrigin", &json!({ "origin": origin, "storageTypes": kinds }), |_| {});
                }
                for p in list("perms") {
                    platform::reset_permission(ui, p[0].as_i64().unwrap_or(0) as i32, p[1].as_str().unwrap_or(""));
                }
                self.send_traces(ui);
                // The engine resets permissions on its own time: read the list once more when it is done.
                let proxy = self.engine.proxy.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(500));
                    let _ = proxy.send_event(Msg::Ui(r#"{"cmd":"traces"}"#.into()));
                });
            }
            "ext_search" => {
                let (asked, query, proxy) = (text("q"), encode(&text("q")), self.engine.proxy.clone());
                std::thread::spawn(move || {
                    let found = ext::search(&query);
                    let _ = proxy.send_event(Msg::Script(format!("showStore({})", json!({ "q": asked, "items": found }))));
                });
            }
            "ext_add" => {
                let (id, name, icon) = (text("id"), text("name"), text("icon"));
                if ext::is_id(&id) {
                    let (dir, proxy) = (self.ext_dir.clone(), self.engine.proxy.clone());
                    std::thread::spawn(move || {
                        let page = ext::install(&dir, &id);
                        let _ = proxy.send_event(Msg::Unpacked { id, name, icon, page });
                    });
                } else {
                    let _ = ui.evaluate_script(&format!("extDone({})", json!(id)));
                }
            }
            "ext_list" => {
                let (dir, proxy) = (self.ext_dir.clone(), self.engine.proxy.clone());
                platform::extensions(ui, move |loaded| {
                    let shown: Vec<_> = ext::load(&dir)
                        .into_iter()
                        .filter_map(|mut x| {
                            x["on"] = json!(loaded.iter().find(|e| x["ext"] == e.id.as_str())?.on);
                            Some(x)
                        })
                        .collect();
                    let _ = proxy.send_event(Msg::Script(format!("showInstalled({})", json!(shown))));
                });
            }
            cmd @ ("ext_toggle" | "ext_remove") => {
                let (which, on, remove) = (text("ext"), v["on"].as_bool().unwrap_or(false), cmd == "ext_remove");
                let (dir, proxy) = (self.ext_dir.clone(), self.engine.proxy.clone());
                platform::extensions(ui, move |loaded| {
                    let mut list = ext::load(&dir);
                    // Only what was added here: the engine's built-in extensions are left alone.
                    let Some(at) = list.iter().position(|x| x["ext"] == which.as_str()) else { return };
                    let Some(e) = loaded.iter().find(|e| e.id == which) else { return };
                    let changed = move || {
                        let _ = proxy.send_event(Msg::Script("extChanged()".into()));
                    };
                    if remove {
                        if let Some(id) = list.remove(at)["store"].as_str().filter(|id| ext::is_id(id)) {
                            let folder = dir.join(id);
                            e.remove(move || {
                                let _ = std::fs::remove_dir_all(folder);
                                changed();
                            });
                            ext::save(&dir, &list);
                        }
                    } else {
                        e.enable(on, changed);
                    }
                });
            }
            "ext_open" => {
                let which = text("ext");
                if let Some(x) = ext::load(&self.ext_dir).iter().find(|x| x["ext"] == which.as_str()) {
                    let page = x["page"].as_str().unwrap_or_default();
                    if !page.is_empty() {
                        // Extensions do not run on private pages, so their settings open outside private mode.
                        self.set_private(false);
                        self.open_tab(Some(format!("chrome-extension://{which}/{page}")));
                    }
                }
            }
            "import_list" => {
                let found = import::installed(&local_data());
                let _ = ui.evaluate_script(&format!("showImporters({})", json!(found)));
            }
            "import" => {
                let from = text("from");
                let said = match import::read(&local_data(), &from, &self.ext_dir.with_file_name("")) {
                    Ok((marks, visits)) => self.imported(marks, visits),
                    Err(why) => why,
                };
                let _ = ui.evaluate_script(&format!("importDone({})", json!(said)));
            }
            #[cfg(windows)]
            "import_passwords" => {
                let (mut added, mut skipped) = (0, 0);
                let known = vault::list(&self.owner);
                let found = import::passwords(v["csv"].as_str().unwrap_or(""));
                for (url, user, password) in &found {
                    // A password already here is never overwritten: the file may be the older one.
                    match vault::site(url) {
                        Some(site) if !known.iter().any(|(s, u)| *s == site && u == user) && vault::save(&self.owner, &site, user, password) => added += 1,
                        _ => skipped += 1,
                    }
                }
                let said = match (found.len(), skipped) {
                    (0, _) => "Dosyada şifre bulunamadı".into(),
                    (_, 0) => format!("Aktarıldı: {added} şifre. Dosyayı şimdi sil, şifreler açık yazılı"),
                    _ => format!("Aktarıldı: {added} şifre, {skipped} atlandı. Dosyayı şimdi sil, şifreler açık yazılı"),
                };
                let _ = ui.evaluate_script(&format!("importDone({})", json!(said)));
            }
            "import_file" => {
                let s = |e: &serde_json::Value, k: &str| e[k].as_str().unwrap_or("").to_string();
                let marks = v["items"].as_array().into_iter().flatten().map(|e| Bookmark { name: s(e, "name"), url: s(e, "url"), folder: s(e, "folder"), icon: String::new() }).collect();
                let said = self.imported(marks, Vec::new());
                let _ = ui.evaluate_script(&format!("importDone({})", json!(said)));
            }
            // Both only take files that are on the download list.
            "open_file" => {
                let path = text("path");
                if self.store.downloads().iter().any(|d| d.path == path) && viewable(&path) {
                    #[cfg(windows)]
                    self.open_tab(Some(file_address(&path)));
                    // shortcut: WebKit will not load a file address into a tab, so the Mac's own viewer opens it.
                    #[cfg(target_os = "macos")]
                    let _ = std::process::Command::new("open").arg(&path).spawn();
                }
            }
            "scan" => {
                let path = text("path");
                let sites: Vec<String> = v["sites"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect();
                if self.store.downloads().iter().any(|d| d.path == path) {
                    let proxy = self.engine.proxy.clone();
                    std::thread::spawn(move || {
                        let sha256 = scan::sha256(Path::new(&path));
                        let _ = proxy.send_event(Msg::Scanned { sha256, sites });
                    });
                }
            }
            "clear_data" => {
                let what: Vec<&str> = v["what"].as_array().into_iter().flatten().filter_map(|w| w.as_str()).collect();
                if what.contains(&"history") {
                    self.store.clear_history();
                }
                if what.contains(&"downloads") {
                    self.store.clear_downloads();
                }
                platform::clear_browsing_data(ui, &what);
                if what.contains(&"history") {
                    self.closed.clear();
                }
                #[cfg(windows)]
                if what.contains(&"passwords") {
                    for (site, user) in vault::list(&self.owner) {
                        vault::delete(&self.owner, &site, &user);
                    }
                }
                self.send_traces(ui);
            }
            cmd @ ("back" | "fwd" | "reload") => {
                let js = match cmd {
                    "back" => "history.back()",
                    "fwd" => "history.forward()",
                    _ => "location.reload()",
                };
                if let Some(w) = self.current().and_then(|t| t.view.as_ref()) {
                    let _ = w.evaluate_script(js);
                }
            }
            _ => {}
        }
        false
    }
}

// Kinds the engine shows by itself and that run no script of their own.
fn viewable(path: &str) -> bool {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    ["pdf", "png", "jpg", "jpeg", "gif", "webp", "bmp", "txt", "mp4", "webm", "mp3", "ogg", "wav"].contains(&ext.as_str())
}

#[cfg(windows)]
fn file_address(path: &str) -> String {
    let parts: Vec<_> = path.split(['\\', '/']).map(encode).collect();
    format!("file:///{}", parts.join("/").replacen("%3A", ":", 1))
}

fn group_name(name: &str) -> String {
    if name.is_empty() { "Grup".into() } else { name.into() }
}

fn remember(dir: &Path, added: serde_json::Value) {
    let mut list = ext::load(dir);
    list.retain(|x| x["store"] != added["store"]);
    list.push(added);
    ext::save(dir, &list);
}

/// The user's local application data folder.
fn local_data() -> PathBuf {
    let found = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support"))
    };
    found.unwrap_or_else(|| PathBuf::from("."))
}

/// A download held until the person answers.
struct Pending {
    number: u32,
    url: String,
    path: PathBuf, // the engine's own choice
    #[cfg_attr(not(windows), allow(dead_code))]
    private: bool,
}

impl Pending {
    fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

/// All downloads as one: the share received, or the size so far when a total is not told.
#[cfg(any(windows, test))]
fn progress_text(coming: &[(i64, i64)]) -> String {
    if coming.is_empty() {
        return String::new();
    }
    let got: i64 = coming.iter().map(|c| c.0).sum();
    let how = if coming.iter().all(|c| c.1 > 0) {
        format!("%{}", got.saturating_mul(100) / coming.iter().map(|c| c.1).sum::<i64>())
    } else {
        format!("{} MB", got / 1_048_576)
    };
    let many = if coming.len() > 1 { format!(" ({} dosya)", coming.len()) } else { String::new() };
    format!("İndiriliyor {how}{many}")
}

fn main() {
    // The same for the libraries loaded while running (build.rs covers those loaded at start).
    #[cfg(windows)]
    {
        use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
        let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    }
    // On Windows still the old name, so saved records stay.
    let dir = local_data().join(if cfg!(windows) { "WeakBrowser" } else { "Wisp" });
    #[cfg(windows)]
    control::run(&dir); // started by a test tool: nothing below happens
    // A link for a copy already open goes to it, and this one is done.
    #[cfg(windows)]
    let (owner, start) = {
        let owner = desktop::id(&dir);
        let start = std::env::args_os().skip(1).filter_map(|a| a.into_string().ok()).find_map(|a| desktop::link(&a));
        if start.as_deref().is_some_and(|url| desktop::forward(&owner, url)) {
            return;
        }
        (owner, start)
    };
    #[cfg(not(windows))]
    let start = None;
    let store = Store::open(dir.clone());
    let mut ctx = WebContext::new(Some(dir.join("webview")));

    let event_loop = EventLoopBuilder::<Msg>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let window = platform::window(WindowBuilder::new())
        .with_title("Wisp")
        .with_background_color(platform::DARK) // seen for a moment whenever no page covers the window
        .with_inner_size(LogicalSize::new(1200.0, 800.0))
        .build(&event_loop)
        .expect("window");
    // Left to itself Windows cascades new windows off to a side.
    if let Some(screen) = window.current_monitor() {
        let (at, all, own) = (screen.position(), screen.size(), window.outer_size());
        let middle = |from: i32, room: u32, len: u32| from + (room as i32 - len as i32).max(0) / 2;
        window.set_outer_position(tao::dpi::PhysicalPosition::new(middle(at.x, all.width, own.width), middle(at.y, all.height, own.height)));
    }

    ext::quit_with_the_window(&dir.join("extensions")); // before the engine reads them

    let size = window.inner_size().to_logical::<f64>(window.scale_factor());
    // Reopened right after closing, the old WebView2 processes can still be shutting down: wait for them.
    let mut tries = 0;
    let ui = loop {
        let ui_proxy = proxy.clone();
        let loaded = Cell::new(false);
        let built = platform::prepare_ui(WebViewBuilder::new_with_web_context(&mut ctx))
            // The toolbar may command the program, so it shows its own page only: a link or a file dropped on it,
            // or anything else, must not take its place.
            .with_navigation_handler(move |url| url == "about:blank" || !loaded.replace(true))
            .with_html(platform::ui_html(include_str!("ui.html").replace("{{INCOGNITO}}", include_str!("incognito.svg")).replace("{{THEMES}}", include_str!("theme.css"))))
            .with_bounds(Rect {
                position: LogicalPosition::new(0.0, 0.0).into(),
                size: LogicalSize::new(size.width, size.height).into(),
            })
            .with_ipc_handler(move |req| {
                let _ = ui_proxy.send_event(Msg::Ui(req.into_body()));
            })
            .build_as_child(&window);
        match built {
            Ok(ui) => break ui,
            Err(_) if tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(500));
            }
            Err(e) => {
                platform::alert(platform::handle(&window), &format!("Tarayıcı açılamadı:\n{e}"));
                return;
            }
        }
    };

    // One view with the check on keeps it on for the whole profile: the toolbar page, which is our own, never asks.
    platform::safe_browsing(&ui, false);
    let (click, ready) = (proxy.clone(), proxy.clone());
    platform::setup(
        move || {
            let _ = click.send_event(Msg::PageFocused);
        },
        move || {
            let _ = ready.send_event(Msg::Ui(r#"{"cmd":"ad_ready"}"#.into()));
        },
    );
    update::start();
    #[cfg(windows)]
    {
        let (link, key) = (proxy.clone(), proxy.clone());
        desktop::listen(&owner, move |url| {
            let _ = link.send_event(Msg::Link(url));
        });
        platform::shortcuts(&ui, move |command| {
            let _ = key.send_event(Msg::Command(command));
        });
    }
    // Done at start, not at exit, so it cannot be cut off by the process closing.
    if store.settings.clear_cookies {
        platform::clear_browsing_data(&ui, &["cookies"]);
    }

    let engine = Engine { window: Rc::new(window), proxy, ctx: Rc::new(RefCell::new(ctx)), guard: Guard::default(), ask_download: Default::default(), download_dir: Default::default(), safe_browsing: Default::default() };
    // The opening screen is the toolbar page shown over the whole window until the first page is there.
    let mut app = App { engine, store, tabs: Vec::new(), groups: Vec::new(), last: Vec::new(), unlocked: None, asks: Vec::new(), coming: Default::default(), shown_progress: String::new(), active: 0, private: false, other: 0, drop: Some([0.0, 0.0, size.width, size.height]), whiten_at: None, panel: None, opening: true, closed: Vec::new(), start, own_focus: Instant::now(), ext_dir: dir.join("extensions"), #[cfg(windows)] owner };
    app.apply_settings();
    app.restore_groups();
    app.restore_pinned();
    let mut weigh_at = Instant::now() + WEIGH_EVERY;
    layout(&app.engine.window, &ui, &app.tabs, app.drop);

    event_loop.run(move |event, _, flow| {
        let now = Instant::now();
        let mut arrived = false;
        for t in app.tabs.iter_mut().filter(|t| t.ready_at.is_some_and(|at| now >= at)) {
            t.ready_at = None;
            t.loaded = true;
            arrived = true;
        }
        if arrived {
            app.show_active();
        }
        if app.whiten_at.is_some_and(|at| Instant::now() >= at) {
            app.whiten_at = None;
            if let Some(v) = app.current().filter(|t| t.url.starts_with("http")).and_then(|t| t.view.as_ref()) {
                platform::background(v, false);
            }
        }

        if Instant::now() >= weigh_at {
            weigh_at = Instant::now() + WEIGH_EVERY;
            #[cfg(target_os = "macos")]
            app.sync_pages();
            if !app.engine.window.is_minimized() {
                let proxy = app.engine.proxy.clone();
                platform::weigh(&ui, move |renderers, total| {
                    let _ = proxy.send_event(Msg::Weights(renderers, total));
                });
            }
        }

        if app.unlocked.is_some_and(|at| Instant::now() >= at) {
            app.unlocked = None;
            let _ = ui.evaluate_script("passwordsLocked()");
        }

        // Sleeping tabs: drop the webview of tabs idle too long, keep url and title.
        let limit = app.store.settings.sleep_minutes * 60;
        let mut changed = false;
        // The page that opened the window on screen stays awake: that window may still answer it.
        let waiting = app.current().and_then(|t| t.opener);
        for t in app.tabs.iter_mut().filter(|t| t.id != app.active && !t.private && !t.audible && Some(t.id) != waiting) {
            if limit > 0 && t.view.is_some() && t.last_active.elapsed() > Duration::from_secs(limit) {
                t.view = None;
                changed = true;
            }
        }

        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *flow = ControlFlow::Exit,
            Event::WindowEvent { event: WindowEvent::Resized(_), .. } => {
                layout(&app.engine.window, &ui, &app.tabs, app.drop);
                if let Some(p) = &app.panel {
                    let _ = p.set_bounds(content_bounds(&app.engine.window));
                }
            }
            Event::UserEvent(Msg::Url(id, u)) => {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == id) {
                    // In-page moves keep the icon; another site gets its own.
                    if host(&u) != host(&t.url) {
                        t.icon.clear();
                    }
                    t.url = u;
                    changed = true;
                }
            }
            #[cfg(windows)]
            Event::UserEvent(Msg::Audio(id, on)) => {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == id) {
                    t.audible = on;
                    t.last_active = Instant::now();
                    changed = true;
                }
            }
            Event::UserEvent(Msg::Title(id, title)) => {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == id) {
                    t.title = if title.starts_with("data:") { String::new() } else { title };
                    changed = true;
                }
                app.record(id);
                #[cfg(target_os = "macos")]
                app.sync_pages();
            }
            Event::UserEvent(Msg::Popup(from, url, popup)) => {
                if may_open(&url) {
                    app.open_popup(from, url, popup);
                    changed = true;
                }
            }
            Event::UserEvent(Msg::Closed(id)) => {
                // Back to the page that opened it.
                let opener = app.tabs.iter().find(|t| t.id == id).and_then(|t| t.opener);
                app.close(id, opener);
                changed = true;
            }
            Event::UserEvent(Msg::Loaded(id)) => {
                if std::mem::take(&mut app.opening) {
                    let _ = ui.evaluate_script("openingDone()");
                }
                #[cfg(target_os = "macos")]
                if let Some(v) = app.tabs.iter().find(|t| t.id == id).and_then(|t| t.view.as_ref()) {
                    let proxy = app.engine.proxy.clone();
                    platform::icon(v, move |icon| {
                        let _ = proxy.send_event(Msg::Icon(id, icon));
                    });
                }
                // Every new document starts at full volume.
                if let Some(t) = app.tabs.iter().find(|t| t.id == id && t.volume != 100) {
                    apply_volume(t);
                }
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == id && !t.loaded && t.ready_at.is_none()) {
                    // Content has arrived; give it a few frames to be painted.
                    t.ready_at = Some(Instant::now() + Duration::from_millis(120));
                }
            }
            Event::UserEvent(Msg::Icon(id, icon)) => {
                if let Some(t) = app.tabs.iter_mut().find(|t| t.id == id) {
                    t.icon = icon;
                    if !t.private && app.store.note_icon(&t.url, &t.icon) {
                        changed = true;
                    }
                }
            }
            Event::UserEvent(Msg::Weights(renderers, total)) => {
                let _ = ui.evaluate_script(&format!("setWeights({})", app.weights(&renderers, total)));
            }
            #[cfg(windows)]
            Event::UserEvent(Msg::Fullscreen(id, on)) => {
                if id == app.active {
                    app.engine.window.set_fullscreen(on.then_some(Fullscreen::Borderless(None)));
                    layout(&app.engine.window, &ui, &app.tabs, app.drop);
                }
            }
            #[cfg(windows)]
            Event::UserEvent(Msg::Link(url)) => {
                app.set_private(false);
                app.open_tab(Some(url));
                app.engine.window.set_minimized(false);
                app.engine.window.set_focus();
                changed = true;
            }
            #[cfg(windows)]
            Event::UserEvent(Msg::Panel(url)) => {
                for v in app.tabs.iter().filter_map(|t| t.view.as_ref()) {
                    let _ = v.set_visible(false);
                }
                app.panel = Some(make_view(&app.engine, new_id(), &url, false, app.store.settings.zoom, None));
                changed = true;
            }
            // Only the shown page's word counts: the others are following it.
            #[cfg(windows)]
            Event::UserEvent(Msg::Zoomed(id, percent)) if id == app.active && percent != app.store.settings.zoom => {
                app.store.settings.apply(&json!({ "zoom": percent }));
                app.store.save_settings();
                for t in app.tabs.iter().filter(|t| t.id != id) {
                    if let Some(v) = &t.view {
                        let _ = v.zoom(app.store.settings.zoom as f64 / 100.0);
                    }
                }
                changed = true;
            }
            #[cfg(windows)]
            Event::UserEvent(Msg::Command(name)) => {
                app.command(&ui, name);
                changed = true;
            }
            #[cfg(windows)]
            Event::UserEvent(Msg::Keys(id, address, body)) => app.keys(id, &address, &body),
            #[cfg(windows)]
            Event::UserEvent(Msg::Download(pending)) => {
                let number = pending.number;
                app.asks.push(pending);
                if !app.engine.ask_download.get() {
                    app.answer_download(&ui, number, true);
                }
                changed = true;
            }
            #[cfg(windows)]
            Event::UserEvent(Msg::Progress(number, bytes)) => {
                if app.coming.contains_key(&number) {
                    match bytes {
                        Some(bytes) => app.coming.insert(number, bytes),
                        None => app.coming.remove(&number),
                    };
                    app.show_progress(&ui);
                }
            }
            #[cfg(windows)]
            Event::UserEvent(Msg::Verified(check, what, site, user)) => app.verified(&ui, check, &what, &site, &user),
            Event::UserEvent(Msg::PageFocused) => {
                if app.drop.is_some() && Instant::now() >= app.own_focus {
                    let _ = ui.evaluate_script("closeDrop()");
                }
            }
            #[cfg(not(windows))]
            Event::UserEvent(Msg::Downloaded(path, url)) => app.store.add_download(&path, &url),
            Event::UserEvent(Msg::Script(js)) => {
                let _ = ui.evaluate_script(&js);
            }
            Event::UserEvent(Msg::Unpacked { id, name, icon, page }) => match page {
                Ok(page) => {
                    let (dir, proxy) = (app.ext_dir.clone(), app.engine.proxy.clone());
                    let folder = dir.join(&id);
                    platform::add_extension(&ui, &folder, move |added| {
                        let script = match added {
                            Ok(engine) => {
                                remember(&dir, json!({ "ext": engine, "store": id, "name": name, "icon": icon, "page": page }));
                                "extChanged()".to_string()
                            }
                            Err(e) => {
                                let _ = std::fs::remove_dir_all(dir.join(&id));
                                format!("extFailed({}, {})", json!(id), json!(e))
                            }
                        };
                        let _ = proxy.send_event(Msg::Script(script));
                    });
                }
                Err(e) => {
                    let _ = ui.evaluate_script(&format!("extFailed({}, {})", json!(id), json!(e)));
                }
            },
            Event::UserEvent(Msg::Page(body)) => {
                let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                let text = |k: &str| v[k].as_str().unwrap_or("").trim().to_string();
                if v["key"] == page_key() {
                    match v["cmd"].as_str().unwrap_or("") {
                        "tile_add" if !text("url").is_empty() => app.store.add_tile(&text("name"), &normalize(&text("url"), &app.store.settings.engine)),
                        "tile_del" => app.store.remove_tile(&text("url")),
                        _ => {}
                    }
                    app.refresh_new_tab();
                }
            }
            Event::UserEvent(Msg::Scanned { sha256, sites }) => match sha256 {
                // Opened last to first, so the first site is the one in front.
                Some(sha256) => {
                    for url in sites.iter().rev().filter_map(|s| scan::page(s, &sha256)) {
                        app.open_tab(Some(url));
                        changed = true;
                    }
                }
                None => platform::alert(platform::handle(&app.engine.window), "Dosya okunamadı."),
            },
            Event::UserEvent(Msg::Ui(body)) => {
                let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                if app.ui_message(&ui, &v) {
                    *flow = ControlFlow::Exit;
                }
                // A new page view lands on top; keep the opening screen above the first one.
                if app.opening {
                    shape(&app.engine.window, &ui, app.drop);
                }
                // Suggestions and panels answer on their own; redrawing on every keystroke is wasted work.
                changed = !matches!(v["cmd"].as_str(), Some("suggest" | "downloads" | "drop" | "keys_record" | "traces" | "pw_list" | "pw_open" | "pw_export" | "import_passwords" | "pw_show" | "pw_copy" | "pw_edit" | "pw_save" | "pw_del" | "default_browser" | "import_list" | "ext_search" | "ext_add" | "ext_list" | "ext_toggle" | "ext_remove"));
            }
            _ => {}
        }

        if *flow != ControlFlow::Exit {
            let next = app.tabs.iter().filter_map(|t| t.ready_at).chain(app.whiten_at).chain(app.unlocked).chain([weigh_at]).min();
            *flow = ControlFlow::WaitUntil(next.unwrap_or(weigh_at));
        }

        // The owner's page was opened or left: the bar goes or comes back.
        let on = app.panel.is_some();
        if on != PANEL.swap(on, Ordering::Relaxed) {
            layout(&app.engine.window, &ui, &app.tabs, app.drop);
            if let Some(p) = &app.panel {
                let _ = p.set_bounds(content_bounds(&app.engine.window));
            }
            changed = true;
        }
        if changed {
            app.keep_groups();
            app.keep_tabs();
            let _ = ui.evaluate_script(&format!("setState({})", app.state()));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{normalize, search_query};

    #[test]
    fn download_progress_text() {
        use super::progress_text;
        assert_eq!(progress_text(&[]), "");
        assert_eq!(progress_text(&[(45, 100)]), "İndiriliyor %45");
        assert_eq!(progress_text(&[(50, 100), (0, 100)]), "İndiriliyor %25 (2 dosya)");
        assert_eq!(progress_text(&[(3 * 1_048_576, 0)]), "İndiriliyor 3 MB");
    }

    #[test]
    fn downloads_do_not_overwrite() {
        let dir = std::env::temp_dir().join(format!("wisp-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(super::free_name(&dir, "a.txt"), dir.join("a.txt"));
        std::fs::write(dir.join("a.txt"), "").unwrap();
        std::fs::write(dir.join("a (1).txt"), "").unwrap();
        assert_eq!(super::free_name(&dir, "a.txt"), dir.join("a (2).txt"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn shows_query_not_url() {
        assert_eq!(search_query("https://www.google.com/search?q=rust%20%26+kod&sei=x").as_deref(), Some("rust & kod"));
        assert_eq!(search_query("https://www.bing.com/search?q=a").as_deref(), Some("a"));
        assert_eq!(search_query("https://www.google.com/search?sca_esv=1&q=yotube").as_deref(), Some("yotube"));
        assert_eq!(search_query("https://duckduckgo.com/?t=h_&q=rust+kod&ia=web").as_deref(), Some("rust kod"));
        assert_eq!(search_query("https://example.com/"), None);
    }

    #[test]
    fn normalizes_input() {
        assert_eq!(normalize("example.com", "google"), "https://example.com");
        assert_eq!(normalize("https://a.b/x", "google"), "https://a.b/x");
        assert_eq!(normalize("rust & kod", "google"), "https://www.google.com/search?q=rust%20%26%20kod");
        assert_eq!(normalize("x", "duckduckgo"), "https://duckduckgo.com/?q=x");
        assert_eq!(normalize("x", "bing"), "https://www.bing.com/search?q=x");
    }
}
