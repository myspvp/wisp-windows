//! The macOS / WebKit side of what platform.rs does on Windows. The functions have the same names and meaning.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::path::Path;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use block2::{DynBlock, RcBlock};
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertSecondButtonReturn, NSApplication, NSAutoresizingMaskOptions, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSView,
};
use objc2_foundation::{NSArray, NSComparisonResult, NSDate, NSError, NSHTTPCookie, NSPoint, NSRect, NSSet, NSString, ns_string};
use objc2_web_kit::*;
use serde_json::{Value, json};
use tao::dpi::LogicalPosition;
use tao::platform::macos::WindowBuilderExtMacOS;
use tao::window::{Window, WindowBuilder};
use wry::{PageLoadEvent, PermissionResponse, WebView, WebViewBuilder, WebViewBuilderExtMacos, WebViewExtMacOS};

/// Page background while nothing is painted yet, matching the toolbar.
pub const DARK: (u8, u8, u8, u8) = (11, 11, 11, 255);

/// Sites treat the bare WebKit name as an app's built-in viewer (Google refuses to sign in there).
const AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";

static BLOCK_PERMISSIONS: AtomicBool = AtomicBool::new(false);

type Call = Rc<dyn Fn()>;

thread_local! {
    static PAGE_CLICK: RefCell<Option<Call>> = const { RefCell::new(None) };
    static RULES: RefCell<Vec<Retained<WKContentRuleList>>> = const { RefCell::new(Vec::new()) };
    static OVERLAY: RefCell<Option<Retained<Overlay>>> = const { RefCell::new(None) };
    // Every page view, by address: what to do when it asks to be closed, and the view while it lives.
    static PAGES: RefCell<HashMap<usize, (Weak<WKWebView>, Call)>> = RefCell::new(HashMap::new());
    // One store for all private tabs, so a sign-in holds across them; it is never written to disk.
    static PRIVATE_STORE: RefCell<Option<Retained<WKWebsiteDataStore>>> = const { RefCell::new(None) };
}

fn main_thread() -> MainThreadMarker {
    MainThreadMarker::new().expect("interface thread")
}

fn wk(view: &WebView) -> Retained<WKWebView> {
    let page = view.webview();
    let page: &WKWebView = &page;
    page.retain()
}

// ---- window and views

pub fn window(builder: WindowBuilder) -> WindowBuilder {
    // The system keeps the three window buttons, rounded corners and edge resizing; our strip fills the title bar.
    builder
        .with_titlebar_transparent(true)
        .with_title_hidden(true)
        .with_fullsize_content_view(true)
        .with_traffic_light_inset(LogicalPosition::new(12.0, 12.0))
}

pub fn handle(_window: &Window) -> isize {
    0 // the message boxes here need no owner
}

/// The view of a new window must be made with the settings object WebKit hands out for it.
pub type Opener = Retained<WKWebViewConfiguration>;

pub fn prepare<'a>(builder: WebViewBuilder<'a>, private: bool, opener: Option<&Opener>, on_message: impl Fn(String) + 'static, on_load: impl Fn(String) + 'static) -> WebViewBuilder<'a> {
    let mtm = main_thread();
    let config = match opener {
        Some(config) => config.clone(),
        None => {
            let config = unsafe { WKWebViewConfiguration::new(mtm) };
            if private {
                let store = PRIVATE_STORE.with_borrow_mut(|s| s.get_or_insert_with(|| unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) }).clone());
                unsafe { config.setWebsiteDataStore(&store) };
            }
            crate::passwords::attach(&*unsafe { config.userContentController() }, mtm);
            config
        }
    };
    builder
        .with_webview_configuration(config)
        .with_user_agent(AGENT)
        // How the new tab page talks to the program: WebKit's own channel does not work from a data: page.
        .with_navigation_handler(move |url| match url.strip_prefix("wisp-msg:") {
            Some(text) => {
                if let Some(text) = crate::decode(text) {
                    on_message(text);
                }
                false
            }
            None => true,
        })
        // At the first bytes and again when done.
        .with_on_page_load_handler(move |_: PageLoadEvent, url| {
            if !url.is_empty() {
                on_load(url);
            }
        })
        .with_permission_handler(|_| if BLOCK_PERMISSIONS.load(Ordering::Relaxed) { PermissionResponse::Deny } else { PermissionResponse::Default })
}

pub fn prepare_ui(builder: WebViewBuilder) -> WebViewBuilder {
    // A clear background: the toolbar page lies over the web pages and they show wherever it draws nothing.
    builder.with_background_color((0, 0, 0, 0)).with_accept_first_mouse(true)
}

pub fn ui_html(html: String) -> String {
    // The window buttons and extensions are not ours here, and the strip leaves room for the system's buttons.
    html + "<style>html,body{background:transparent!important;font-family:-apple-system,sans-serif}#min,#max,#close,#ext{display:none}#name{padding-left:80px}</style>"
}

/// The view of a window a page asked for, made while WebKit waited.
pub struct Popup {
    id: u32,
    view: WebView,
}

// SAFETY: made by a callback on the interface thread and used by the event loop on that same thread.
unsafe impl Send for Popup {}

impl Popup {
    pub fn new(id: u32, view: WebView) -> Popup {
        Popup { id, view }
    }

    pub fn page(&self) -> Retained<WKWebView> {
        wk(&self.view)
    }

    pub fn finish(self, _page: &WebView, _url: &str, _make: impl FnOnce(&Opener) -> (u32, WebView)) -> (u32, WebView) {
        (self.id, self.view)
    }
}

/// Settings read while running.
#[derive(Clone, Default)]
pub struct Guard {
    pub block_popups: Rc<Cell<bool>>,
    pub block_permissions: Rc<Cell<bool>>,
    pub block_ads: Rc<Cell<bool>>,
}

/// Loads, titles and messages arrive through `prepare`, clicks through the overlay; only closing is left.
pub fn hook(
    view: &WebView,
    guard: &Guard,
    _private: bool,
    _on_url: impl Fn(String) + 'static,
    _on_popup: impl Fn(String, Popup) + 'static,
    _on_loaded: impl Fn() + 'static,
    _on_icon: impl Fn(String) + 'static,
    _on_focus: impl Fn() + 'static,
    _on_message: impl Fn(String) + 'static,
    on_close: impl Fn() + 'static,
) {
    let page = wk(view);
    PAGES.with_borrow_mut(|p| p.insert(Retained::as_ptr(&page) as usize, (Weak::from_retained(&page), Rc::new(on_close))));
    answer_scripts(&page);
    refresh(view, guard);
}

// wry's delegate leaves out window.close(), alert() and confirm(); WebKit then does nothing for them.
fn answer_scripts(page: &WKWebView) {
    static ADDED: Once = Once::new();
    let Some(delegate) = (unsafe { page.UIDelegate() }) else { return };
    ADDED.call_once(|| {
        let object: &AnyObject = (*delegate).as_ref();
        let class = object.class() as *const AnyClass as *mut AnyClass;
        let add = |name: Sel, imp: Imp, types: &std::ffi::CStr| {
            // SAFETY: each function has the arguments its type text names; an existing method is left as it is.
            unsafe { objc2::ffi::class_addMethod(class, name, imp, types.as_ptr() as *const c_char) };
        };
        type Close = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject);
        type Ask<F> = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, &NSString, &AnyObject, &DynBlock<F>);
        // SAFETY: the runtime's function pointer type has no arguments of its own; it is only stored.
        unsafe {
            add(sel!(webViewDidClose:), std::mem::transmute::<Close, Imp>(did_close), c"v@:@");
            add(
                sel!(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:),
                std::mem::transmute::<Ask<dyn Fn()>, Imp>(script_alert),
                c"v@:@@@@?",
            );
            add(
                sel!(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:),
                std::mem::transmute::<Ask<dyn Fn(Bool)>, Imp>(script_confirm),
                c"v@:@@@@?",
            );
        }
    });
    // Set again: WebKit notes which methods a delegate has at the moment it is set.
    unsafe {
        page.setUIDelegate(None);
        page.setUIDelegate(Some(&delegate));
    }
}

extern "C-unwind" fn did_close(_this: &AnyObject, _name: Sel, page: &AnyObject) {
    let close = PAGES.with_borrow(|p| p.get(&(page as *const AnyObject as usize)).map(|p| p.1.clone()));
    if let Some(close) = close {
        close();
    }
}

extern "C-unwind" fn script_alert(_this: &AnyObject, _name: Sel, _page: &AnyObject, message: &NSString, _frame: &AnyObject, done: &DynBlock<dyn Fn()>) {
    alert(0, &message.to_string());
    done.call(());
}

extern "C-unwind" fn script_confirm(_this: &AnyObject, _name: Sel, _page: &AnyObject, message: &NSString, _frame: &AnyObject, done: &DynBlock<dyn Fn(Bool)>) {
    done.call((Bool::new(confirm(0, &message.to_string())),));
}

/// Applies the settings that live in a view.
pub fn refresh(view: &WebView, guard: &Guard) {
    BLOCK_PERMISSIONS.store(guard.block_permissions.get(), Ordering::Relaxed);
    let page = wk(view);
    unsafe { page.configuration().preferences().setJavaScriptCanOpenWindowsAutomatically(!guard.block_popups.get()) };
    let controller = view.manager();
    unsafe { controller.removeAllContentRuleLists() };
    if guard.block_ads.get() {
        RULES.with_borrow(|lists| lists.iter().for_each(|list| unsafe { controller.addContentRuleList(list) }));
    }
}

/// WebKit's warning page for sites reported as fraudulent.
pub fn safe_browsing(view: &WebView, on: bool) {
    unsafe { wk(view).configuration().preferences().setFraudulentWebsiteWarningEnabled(on) };
}

pub fn background(_view: &WebView, _dark: bool) {} // WebKit paints a page's own background, white if it has none

pub fn mute(_view: &WebView, _muted: bool) {} // volume.js at zero silences the page

pub fn memory_low(_view: &WebView, _low: bool) {} // WebKit trims hidden pages itself

/// The address arrives from `on_page_load`; this tells whether a load has ended without ever showing.
pub fn stalled(view: &WebView) -> bool {
    !unsafe { wk(view).isLoading() }
}

/// WebKit reports no favicon: the page is asked which one it names.
pub fn icon(view: &WebView, done: impl Fn(String) + Send + 'static) {
    const JS: &str = "document.readyState === 'loading' || !location.protocol.startsWith('http') ? '' : (document.querySelector('link[rel~=\"icon\"]')?.href || location.origin + '/favicon.ico')";
    let _ = view.evaluate_script_with_callback(JS, move |answer| {
        if let Ok(address) = serde_json::from_str::<String>(&answer)
            && !address.is_empty()
        {
            done(address);
        }
    });
}

// ---- the toolbar page over the pages

define_class!(
    // Holds the toolbar page, which covers the whole window, and lets clicks outside its parts through to the page.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RefCell<Vec<[f64; 4]>>] // [x, y, width, height] in points from the top left
    struct Overlay;

    impl Overlay {
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            let parent = unsafe { self.superview() };
            let local = self.convertPoint_fromView(point, parent.as_deref());
            let (x, y) = (local.x, self.bounds().size.height - local.y);
            if self.ivars().borrow().iter().any(|&[left, top, w, h]| x >= left && x < left + w && y >= top && y < top + h) {
                return unsafe { msg_send![super(self), hitTest: point] };
            }
            let event = NSApplication::sharedApplication(self.mtm()).currentEvent();
            if event.is_some_and(|e| e.r#type() == NSEventType::LeftMouseDown) {
                PAGE_CLICK.with_borrow(|click| {
                    if let Some(click) = click {
                        click()
                    }
                });
            }
            None
        }
    }
);

unsafe extern "C-unwind" fn overlay_last(a: NonNull<NSView>, b: NonNull<NSView>, overlay: *mut c_void) -> NSComparisonResult {
    if a.as_ptr() as *mut c_void == overlay {
        NSComparisonResult::Descending
    } else if b.as_ptr() as *mut c_void == overlay {
        NSComparisonResult::Ascending
    } else {
        NSComparisonResult::Same
    }
}

/// Keeps the toolbar page on top and tells the overlay which parts of it take clicks. In pixels, as on Windows.
pub fn cut(ui: &WebView, width: i32, height: i32, top: i32, bar: i32, drop: Option<[i32; 4]>, _corner: i32) {
    let scale = ui.ns_window().backingScaleFactor();
    let points = |r: [i32; 4]| r.map(|v| v as f64 / scale);
    let mut parts = vec![points([0, 0, width, top]), points([0, height - bar, width, bar])];
    if let Some(open) = drop.filter(|d| d[3] > 0) {
        parts.push(points(open));
    }
    let overlay = OVERLAY.with_borrow_mut(|slot| {
        if slot.is_none() {
            let page = wk(ui);
            let parent = unsafe { page.superview() }?;
            let both = NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable;
            let this = Overlay::alloc(main_thread()).set_ivars(RefCell::new(Vec::new()));
            let frame: NSRect = parent.bounds();
            let overlay: Retained<Overlay> = unsafe { msg_send![super(this), initWithFrame: frame] };
            overlay.setAutoresizingMask(both);
            page.setAutoresizingMask(both);
            parent.addSubview(&overlay);
            overlay.addSubview(&page);
            *slot = Some(overlay);
        }
        slot.clone()
    });
    let Some(overlay) = overlay else { return };
    *overlay.ivars().borrow_mut() = parts;
    // Reordered in place: taking it out and putting it back would drop the typing focus.
    if let Some(parent) = unsafe { overlay.superview() } {
        let view: &NSView = &overlay;
        unsafe { parent.sortSubviewsUsingFunction_context(overlay_last, view as *const NSView as *mut c_void) };
    }
}

// ---- memory

/// One page process: the main frames (one per tab) it draws and its memory.
pub struct Renderer {
    pub frames: Vec<u32>,
    pub bytes: u64,
}

// shortcut: the process id of a view is not public API; if Apple removes it the tabs just show no size.
fn process(page: &WKWebView) -> u32 {
    let known: bool = unsafe { msg_send![page, respondsToSelector: sel!(_webProcessIdentifier)] };
    if !known {
        return 0;
    }
    let id: i32 = unsafe { msg_send![page, _webProcessIdentifier] };
    id.max(0) as u32
}

/// On this system a tab is known by the process that draws it.
pub fn frame_id(view: &WebView) -> u32 {
    process(&wk(view))
}

/// The footprint Activity Monitor shows.
fn footprint(pid: u32) -> u64 {
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
    }
    // rusage_info_v0: a 16 byte id, then ten numbers; the eighth of them is the footprint.
    let mut info = [0u64; 12];
    // SAFETY: the buffer has the size of the version asked for.
    if pid == 0 || unsafe { proc_pid_rusage(pid as i32, 0, info.as_mut_ptr()) } != 0 { 0 } else { info[9] }
}

/// Gives the page processes and the memory of the browser.
/// shortcut: WebKit's shared drawing and network processes cannot be told apart from other apps', so the total leaves them out.
pub fn weigh(ui: &WebView, done: impl FnOnce(Vec<Renderer>, u64) + 'static) {
    let mut tabs: HashMap<u32, usize> = HashMap::new();
    PAGES.with_borrow_mut(|pages| {
        pages.retain(|_, (page, _)| {
            let Some(page) = page.load() else { return false };
            *tabs.entry(process(&page)).or_default() += 1;
            true
        })
    });
    tabs.remove(&0);
    let renderers: Vec<_> = tabs.into_iter().map(|(pid, count)| Renderer { frames: vec![pid; count], bytes: footprint(pid) }).collect();
    let total = footprint(std::process::id()) + footprint(frame_id(ui)) + renderers.iter().map(|r| r.bytes).sum::<u64>();
    done(renderers, total);
}

// ---- extensions: Chrome's, which WebKit cannot load

pub struct Extension {
    pub id: String,
    pub on: bool,
}

impl Extension {
    pub fn enable(&self, _on: bool, _done: impl FnOnce() + 'static) {}

    pub fn remove(&self, _done: impl FnOnce() + 'static) {}
}

pub fn extensions(_view: &WebView, done: impl FnOnce(Vec<Extension>) + 'static) {
    done(Vec::new());
}

pub fn add_extension(_view: &WebView, _folder: &Path, done: impl FnOnce(Result<String, String>) + 'static) {
    done(Err("Mac'te eklenti yok".into()));
}

// ---- what sites left

/// A block may run only once in practice but has to be callable as often as WebKit likes.
fn once<T>(f: impl FnOnce(T) + 'static) -> impl Fn(T) + 'static {
    let f = Cell::new(Some(f));
    move |value| {
        if let Some(f) = f.take() {
            f(value)
        }
    }
}

fn kinds(names: &[&NSString]) -> Retained<NSSet<NSString>> {
    NSSet::from_slice(names)
}

fn remove_kinds(store: &WKWebsiteDataStore, kinds: &NSSet<NSString>) {
    let done = RcBlock::new(|| {});
    unsafe { store.removeDataOfTypes_modifiedSince_completionHandler(kinds, &NSDate::dateWithTimeIntervalSince1970(0.0), &done) };
}

/// Clears the named kinds for every site at once. History and downloads are our own files.
pub fn clear_browsing_data(view: &WebView, what: &[&str]) {
    if what.contains(&"passwords") {
        crate::passwords::forget_all();
    }
    let store = unsafe { wk(view).configuration().websiteDataStore() };
    let mut names: Vec<&NSString> = Vec::new();
    unsafe {
        for name in what {
            match *name {
                "cookies" => names.push(WKWebsiteDataTypeCookies),
                "data" => names.extend([
                    WKWebsiteDataTypeLocalStorage,
                    WKWebsiteDataTypeSessionStorage,
                    WKWebsiteDataTypeIndexedDBDatabases,
                    WKWebsiteDataTypeWebSQLDatabases,
                    WKWebsiteDataTypeServiceWorkerRegistrations,
                ]),
                "cache" => names.extend([
                    WKWebsiteDataTypeDiskCache,
                    WKWebsiteDataTypeMemoryCache,
                    WKWebsiteDataTypeFetchCache,
                    WKWebsiteDataTypeOfflineWebApplicationCache,
                ]),
                _ => {}
            }
        }
    }
    if !names.is_empty() {
        remove_kinds(&store, &kinds(&names));
    }
}

/// The three things the program asks the Windows engine for by their DevTools names, answered in the same shape.
pub fn devtools(view: &WebView, method: &str, params: &Value, done: impl FnOnce(String) + 'static) {
    let store = unsafe { wk(view).configuration().websiteDataStore() };
    let param = |k: &str| params[k].as_str().unwrap_or("").to_string();
    match method {
        "Network.getAllCookies" => {
            let answer = once(move |list: NonNull<NSArray<NSHTTPCookie>>| {
                // SAFETY: WebKit passes a live list.
                let cookies: Vec<Value> =
                    unsafe { list.as_ref() }.iter().map(|c| json!({ "name": c.name().to_string(), "domain": c.domain().to_string(), "path": c.path().to_string() })).collect();
                done(json!({ "cookies": cookies }).to_string());
            });
            unsafe { store.httpCookieStore().getAllCookies(&RcBlock::new(answer)) };
        }
        "Network.deleteCookies" => {
            let (name, domain, path) = (param("name"), param("domain"), param("path"));
            let cookies = unsafe { store.httpCookieStore() };
            let jar = cookies.clone();
            let answer = once(move |list: NonNull<NSArray<NSHTTPCookie>>| {
                // SAFETY: WebKit passes a live list.
                for c in unsafe { list.as_ref() }.iter() {
                    if c.name().to_string() == name && c.domain().to_string() == domain && c.path().to_string() == path {
                        unsafe { jar.deleteCookie_completionHandler(&c, None) };
                    }
                }
                done(String::new());
            });
            unsafe { cookies.getAllCookies(&RcBlock::new(answer)) };
        }
        "Storage.clearDataForOrigin" => {
            let host = crate::adblock::host_of(&param("origin")).to_string();
            let all = unsafe {
                kinds(&[
                    WKWebsiteDataTypeLocalStorage,
                    WKWebsiteDataTypeSessionStorage,
                    WKWebsiteDataTypeIndexedDBDatabases,
                    WKWebsiteDataTypeWebSQLDatabases,
                    WKWebsiteDataTypeServiceWorkerRegistrations,
                    WKWebsiteDataTypeDiskCache,
                    WKWebsiteDataTypeFetchCache,
                ])
            };
            let (jar, wanted) = (store.clone(), all.clone());
            let answer = once(move |records: NonNull<NSArray<WKWebsiteDataRecord>>| {
                // SAFETY: WebKit passes a live list.
                let mine: Vec<Retained<WKWebsiteDataRecord>> = unsafe { records.as_ref() }
                    .iter()
                    .filter(|r| {
                        // A record is named by its site ("example.com"), which also covers its subdomains.
                        let site = unsafe { r.displayName() }.to_string();
                        host == site || host.ends_with(&format!(".{site}"))
                    })
                    .collect();
                unsafe { jar.removeDataOfTypes_forDataRecords_completionHandler(&wanted, &NSArray::from_retained_slice(&mine), &RcBlock::new(|| {})) };
                done(String::new());
            });
            unsafe { store.fetchDataRecordsOfTypes_completionHandler(&all, &RcBlock::new(answer)) };
        }
        _ => done(String::new()),
    }
}

/// WebKit keeps no list of per-site permissions an app can read.
pub fn permissions(_view: &WebView, done: impl FnOnce(Vec<(i32, String, i32)>) + 'static) {
    done(Vec::new());
}

pub fn reset_permission(_view: &WebView, _kind: i32, _origin: &str) {}

// ---- start

/// Work done once at start: the menu, without which copy and paste keys do nothing, and the ad rules.
pub fn setup(on_page_click: impl Fn() + 'static, on_rules_ready: impl Fn() + 'static) {
    PAGE_CLICK.with_borrow_mut(|c| *c = Some(Rc::new(on_page_click)));
    menu();
    compile_rules(0, Rc::new(on_rules_ready));
}

/// Compiled once and kept by the system; `ready` runs after each part is loaded.
fn compile_rules(part: usize, ready: Call) {
    let Some(store) = (unsafe { WKContentRuleListStore::defaultStore(main_thread()) }) else { return };
    let Some(rules) = crate::adblock::webkit_rules(part) else { return };
    let name = NSString::from_str(&format!("wisp-ads-{}-{part}", crate::adblock::stamp()));
    let keep = move |list: *mut WKContentRuleList| {
        // SAFETY: a list WebKit passes is live; retaining keeps it.
        let Some(list) = (unsafe { Retained::retain(list) }) else { return false };
        RULES.with_borrow_mut(|r| r.push(list));
        ready();
        compile_rules(part + 1, ready.clone());
        true
    };
    let keep = Rc::new(keep);
    let (compiled, compiler, wanted) = (keep.clone(), store.clone(), name.clone());
    let found = RcBlock::new(move |list: *mut WKContentRuleList, _: *mut NSError| {
        if !keep(list) {
            let compiled = compiled.clone();
            let done = RcBlock::new(move |list: *mut WKContentRuleList, _: *mut NSError| {
                compiled(list);
            });
            unsafe { compiler.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(Some(&wanted), Some(&NSString::from_str(&rules)), Some(&done)) };
        }
    });
    unsafe { store.lookUpContentRuleListForIdentifier_completionHandler(Some(&name), Some(&found)) };
}

fn menu() {
    let mtm = main_thread();
    let bar = NSMenu::new(mtm);
    let add = |title: &str, items: &[(&str, Option<Sel>, &str)]| {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        for &(title, action, key) in items {
            if title.is_empty() {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
                continue;
            }
            // SAFETY: the actions are the system's own, answered by the focused view or the app.
            let item = unsafe { menu.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), action, &NSString::from_str(key)) };
            if key == "f" {
                item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Control);
            }
        }
        let holder = NSMenuItem::new(mtm);
        holder.setSubmenu(Some(&menu));
        bar.addItem(&holder);
    };
    add("Wisp", &[("Wisp'i Gizle", Some(sel!(hide:)), "h"), ("", None, ""), ("Wisp'ten Çık", Some(sel!(terminate:)), "q")]);
    add(
        "Düzen",
        &[
            ("Geri Al", Some(sel!(undo:)), "z"),
            ("Yinele", Some(sel!(redo:)), "Z"),
            ("", None, ""),
            ("Kes", Some(sel!(cut:)), "x"),
            ("Kopyala", Some(sel!(copy:)), "c"),
            ("Yapıştır", Some(sel!(paste:)), "v"),
            ("Tümünü Seç", Some(sel!(selectAll:)), "a"),
        ],
    );
    add("Pencere", &[("Küçült", Some(sel!(performMiniaturize:)), "m"), ("Tam Ekran", Some(sel!(toggleFullScreen:)), "f")]);
    NSApplication::sharedApplication(mtm).setMainMenu(Some(&bar));
}

/// Native yes/no box; "No" is the default button.
pub fn confirm(_window: isize, text: &str) -> bool {
    let alert = NSAlert::new(main_thread());
    alert.setMessageText(ns_string!("Wisp"));
    alert.setInformativeText(&NSString::from_str(text));
    alert.addButtonWithTitle(ns_string!("Hayır"));
    alert.addButtonWithTitle(ns_string!("Evet"));
    alert.runModal() == NSAlertSecondButtonReturn
}

pub fn alert(_window: isize, text: &str) {
    let alert = NSAlert::new(main_thread());
    alert.setMessageText(ns_string!("Wisp"));
    alert.setInformativeText(&NSString::from_str(text));
    alert.addButtonWithTitle(ns_string!("Tamam"));
    alert.runModal();
}
