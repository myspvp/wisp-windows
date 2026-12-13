//! Windows / WebView2 calls that wry does not expose.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_MENU, VK_SHIFT};
use serde_json::Value;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
use windows::Win32::UI::Shell::{FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog, IShellLinkW, SIGDN_FILESYSPATH, ShellLink};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, BytesReceivedChangedEventHandler, DownloadStartingEventHandler, StateChangedEventHandler,
    BrowserExtensionEnableCompletedHandler, BrowserExtensionRemoveCompletedHandler,
    ProfileAddBrowserExtensionCompletedHandler, ProfileGetBrowserExtensionsCompletedHandler,
    CallDevToolsProtocolMethodCompletedHandler, GetNonDefaultPermissionSettingsCompletedHandler,
    SetPermissionStateCompletedHandler,
    ClearBrowsingDataCompletedHandler, ContainsFullScreenElementChangedEventHandler, ContentLoadingEventHandler, FaviconChangedEventHandler, FocusChangedEventHandler,
    GetProcessExtendedInfosCompletedHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler, SourceChangedEventHandler, WebMessageReceivedEventHandler, WebResourceRequestedEventHandler, WindowCloseRequestedEventHandler, take_pwstr,
};
use windows_core::{HSTRING, Interface, PWSTR, w};
use tao::dpi::PhysicalSize;
use tao::platform::windows::{IconExtWindows, WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Icon, Window, WindowBuilder};
use wry::{MemoryUsageLevel, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

/// Page background while nothing is painted yet, matching the toolbar.
pub const DARK: (u8, u8, u8, u8) = (11, 11, 11, 255);

fn paint(controller: &ICoreWebView2Controller2, (r, g, b, a): (u8, u8, u8, u8)) {
    unsafe {
        let _ = controller.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: a, R: r, G: g, B: b });
    }
}

pub fn background(view: &WebView, dark: bool) {
    if let Ok(c) = view.controller().cast::<ICoreWebView2Controller2>() {
        paint(&c, if dark { DARK } else { (255, 255, 255, 255) });
    }
}

/// Engine features switched off. The library underneath would also switch off SmartScreen; this list leaves it on.
/// Every view of one profile must be started with the same text.
const BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI --autoplay-policy=no-user-gesture-required";

pub fn window(builder: WindowBuilder) -> WindowBuilder {
    builder
        .with_window_icon(Icon::from_resource(1, Some(PhysicalSize::new(32, 32))).ok())
        .with_taskbar_icon(Icon::from_resource(1, Some(PhysicalSize::new(48, 48))).ok())
        .with_decorations(false) // the toolbar page draws the title strip; the side and bottom edges still resize
}

/// What the message boxes are owned by.
pub fn handle(window: &Window) -> isize {
    window.hwnd() as isize
}

/// What the view of a window a page asked for must share with that page's view.
pub type Opener = ICoreWebView2Environment;

/// Engine settings of a page view. Messages and loads come from `hook` here, so the two callbacks are not needed.
pub fn prepare<'a>(builder: WebViewBuilder<'a>, _private: bool, opener: Option<&Opener>, _on_message: impl Fn(String) + 'static, _on_load: impl Fn(String) + 'static) -> WebViewBuilder<'a> {
    let builder = prepare_ui(builder);
    match opener {
        Some(environment) => builder.with_environment(environment.clone()),
        None => builder,
    }
}

pub fn prepare_ui(builder: WebViewBuilder) -> WebViewBuilder {
    builder
        .with_browser_extensions_enabled(true) // every view of one profile must agree on this
        .with_additional_browser_args(BROWSER_ARGS)
        .with_background_color(DARK)
}

pub fn ui_html(html: String) -> String {
    html
}

/// Work done once at start. Clicks on a page reach us through `hook`, and there are no lists to wait for.
pub fn setup(_on_page_click: impl Fn() + 'static, _on_rules_ready: impl Fn() + 'static) {
    start_menu_shortcut();
}

/// Background tabs keep running but give back memory.
pub fn memory_low(view: &WebView, low: bool) {
    let _ = view.set_memory_usage_level(if low { MemoryUsageLevel::Low } else { MemoryUsageLevel::Normal });
}

thread_local! {
    // Downloads waiting for their answer (COM objects stay on this thread).
    static WAITING: RefCell<std::collections::HashMap<u32, (ICoreWebView2DownloadStartingEventArgs, ICoreWebView2Deferral)>> = Default::default();
}

/// Each download of the view is held until `answer_download`; `asked` gets its number, address and the engine's
/// own path for it, `moved` the bytes received and in total while it comes in, and None when it is over.
pub fn on_download(view: &WebView, asked: impl Fn(u32, String, std::path::PathBuf) + 'static, moved: impl Fn(u32, Option<(i64, i64)>) + Clone + 'static) {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let Ok(core) = view.webview().cast::<ICoreWebView2_4>() else { return };
    let handler = DownloadStartingEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        unsafe {
            let operation = args.DownloadOperation()?;
            let (mut uri, mut path) = (PWSTR::null(), PWSTR::null());
            operation.Uri(&mut uri)?;
            args.ResultFilePath(&mut path)?;
            let tell = moved.clone();
            let report = move |operation: Option<ICoreWebView2DownloadOperation>| {
                let Some(operation) = operation else { return Ok(()) };
                let (mut state, mut got, mut total) = (Default::default(), 0i64, 0i64);
                operation.State(&mut state)?;
                operation.BytesReceived(&mut got)?;
                operation.TotalBytesToReceive(&mut total)?;
                tell(number, (state == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS).then_some((got, total)));
                Ok(())
            };
            let (bytes, state) = (report.clone(), report);
            operation.add_BytesReceivedChanged(&BytesReceivedChangedEventHandler::create(Box::new(move |o, _| bytes(o))), &mut 0)?;
            operation.add_StateChanged(&StateChangedEventHandler::create(Box::new(move |o, _| state(o))), &mut 0)?;
            let deferral = args.GetDeferral()?;
            WAITING.with_borrow_mut(|w| w.insert(number, (args.clone(), deferral)));
            asked(number, take_pwstr(uri), take_pwstr(path).into());
        }
        Ok(())
    }));
    let _ = unsafe { core.add_DownloadStarting(&handler, &mut 0) };
}

/// Lets a held download go to `to`, or drops it. The engine's own download box stays shut.
pub fn answer_download(number: u32, to: Option<&Path>) {
    let Some((args, deferral)) = WAITING.with_borrow_mut(|w| w.remove(&number)) else { return };
    unsafe {
        let _ = match to {
            Some(path) => args.SetResultFilePath(&HSTRING::from(path.as_os_str())).and_then(|_| args.SetHandled(true)),
            None => args.SetCancel(true),
        };
        let _ = deferral.Complete();
    }
}

/// Microsoft SmartScreen: the warning page for dangerous sites and downloads.
pub fn safe_browsing(view: &WebView, on: bool) {
    if let Ok(settings) = unsafe { view.webview().Settings() }.and_then(|s| s.cast::<ICoreWebView2Settings8>()) {
        let _ = unsafe { settings.SetIsReputationCheckingRequired(on) };
    }
}

/// Answers requests to listed ad servers with an empty refusal.
fn block_ads(view: &WebView, on: Rc<Cell<bool>>) {
    let core = view.webview();
    let Ok(environment) = core.cast::<ICoreWebView2_2>().and_then(|c| unsafe { c.Environment() }) else { return };
    let mut token = 0i64;
    // The address of the page being shown: its own server is never blocked.
    let page = Rc::new(RefCell::new(String::new()));
    let going = page.clone();
    unsafe {
        let _ = core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let mut uri = PWSTR::null();
                    args.Uri(&mut uri)?;
                    *going.borrow_mut() = take_pwstr(uri);
                }
                Ok(())
            })),
            &mut token,
        );
        // Frames from other sites and workers are only reported when asked for by name.
        let all = w!("*");
        let _ = match core.cast::<ICoreWebView2_22>() {
            Ok(c) => c.AddWebResourceRequestedFilterWithRequestSourceKinds(all, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL),
            Err(_) => core.AddWebResourceRequestedFilter(all, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL),
        };
        let _ = core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args.filter(|_| on.get()) else { return Ok(()) };
                let mut uri = PWSTR::null();
                args.Request()?.Uri(&mut uri)?;
                if crate::adblock::blocked(&take_pwstr(uri), &page.borrow()) {
                    args.SetResponse(&environment.CreateWebResourceResponse(None, 403, w!("Blocked"), w!(""))?)?;
                }
                Ok(())
            })),
            &mut token,
        );
    }
}

/// Settings the page event handlers read while running.
#[derive(Clone, Default)]
pub struct Guard {
    pub block_popups: Rc<Cell<bool>>,
    pub block_permissions: Rc<Cell<bool>>,
    pub block_ads: Rc<Cell<bool>>,
}

/// A window a page asked for. The page waits until a view is put in it, so the two stay connected
/// ("Sign in with Google" answers through that connection). Dropped without a view, nothing opens.
pub struct Popup {
    args: ICoreWebView2NewWindowRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

// SAFETY: made by a callback on the interface thread and used by the event loop on that same thread.
unsafe impl Send for Popup {}

impl Popup {
    /// Puts the view `make` builds into the waiting window; loads `url` in it if the engine would not take it.
    pub fn finish(self, page: &WebView, url: &str, make: impl FnOnce(&Opener) -> (u32, WebView)) -> (u32, WebView) {
        let (id, view) = make(&page.environment());
        if !self.put(&view) {
            let _ = view.load_url(url);
        }
        (id, view) // dropping `self` lets the waiting page go on
    }

    /// False if the engine would not take the view.
    fn put(&self, view: &WebView) -> bool {
        unsafe { self.args.SetNewWindow(&view.webview()) }.is_ok()
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        let _ = unsafe { self.deferral.Complete() };
    }
}

/// `on_change` hears when something on the page, a video usually, takes the whole screen or gives it back.
pub fn on_fullscreen(view: &WebView, on_change: impl Fn(bool) + 'static) {
    let mut token = 0i64;
    let handler = ContainsFullScreenElementChangedEventHandler::create(Box::new(move |sender, _| {
        if let Some(page) = sender {
            let mut full = Default::default();
            unsafe { page.ContainsFullScreenElement(&mut full)? };
            on_change(full.as_bool());
        }
        Ok(())
    }));
    let _ = unsafe { view.webview().add_ContainsFullScreenElementChanged(&handler, &mut token) };
}

/// `on_url` gets every address change (also in-page ones), `on_popup` the window a page wants opened and its address,
/// `on_loaded` when a page starts to have content, `on_icon` the favicon address, `on_focus` when the page is clicked.
pub fn hook(
    view: &WebView,
    guard: &Guard,
    private: bool,
    on_url: impl Fn(String) + 'static,
    on_popup: impl Fn(String, Popup) + 'static,
    on_loaded: impl Fn() + 'static,
    on_icon: impl Fn(String) + 'static,
    on_focus: impl Fn() + 'static,
    on_message: impl Fn(String) + 'static,
    on_close: impl Fn() + 'static,
) {
    block_ads(view, guard.block_ads.clone());
    let core = view.webview();
    let mut token = 0i64;
    let guard_popups = guard.block_popups.clone();
    let guard_perms = guard.block_permissions.clone();
    // Dark between pages so loading does not flash white; white again once loaded, for pages that set no background.
    if let Ok(controller) = view.controller().cast::<ICoreWebView2Controller2>() {
        let (starting, done) = (controller.clone(), controller);
        unsafe {
            let _ = core.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, _| {
                    paint(&starting, DARK);
                    Ok(())
                })),
                &mut token,
            );
            let _ = core.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |sender, _| {
                    if let Some(s) = sender {
                        let mut uri = PWSTR::null();
                        s.Source(&mut uri)?;
                        if take_pwstr(uri).starts_with("http") {
                            paint(&done, (255, 255, 255, 255));
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );
        }
    }
    unsafe {
        // What a page posts; only the new tab page knows the key that makes the program act on it.
        let _ = core.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let mut text = PWSTR::null();
                    if args.TryGetWebMessageAsString(&mut text).is_ok() {
                        on_message(take_pwstr(text));
                    }
                }
                Ok(())
            })),
            &mut token,
        );
        // Early enough that a slow page is not held back; anything unpainted is still dark.
        let _ = core.add_ContentLoading(
            &ContentLoadingEventHandler::create(Box::new(move |_, _| {
                on_loaded();
                Ok(())
            })),
            &mut token,
        );
        let _ = view.controller().add_GotFocus(
            &FocusChangedEventHandler::create(Box::new(move |_, _| {
                on_focus();
                Ok(())
            })),
            &mut token,
        );
        if let Ok(icons) = core.cast::<ICoreWebView2_15>() {
            let _ = icons.add_FaviconChanged(
                &FaviconChangedEventHandler::create(Box::new(move |sender, _| {
                    if let Some(s) = sender {
                        let mut uri = PWSTR::null();
                        s.cast::<ICoreWebView2_15>()?.FaviconUri(&mut uri)?;
                        let uri = take_pwstr(uri);
                        if !uri.is_empty() {
                            on_icon(uri);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );
        }
        let _ = core.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |sender, _| {
                if let Some(s) = sender {
                    let mut uri = PWSTR::null();
                    s.Source(&mut uri)?;
                    on_url(take_pwstr(uri));
                }
                Ok(())
            })),
            &mut token,
        );
        let _ = core.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                if let Some(a) = args {
                    a.SetHandled(true)?; // never a separate window
                    let mut by_user = false.into();
                    a.IsUserInitiated(&mut by_user)?;
                    if by_user.as_bool() || !guard_popups.get() {
                        let mut uri = PWSTR::null();
                        a.Uri(&mut uri)?;
                        on_popup(take_pwstr(uri), Popup { deferral: a.GetDeferral()?, args: a });
                    }
                }
                Ok(())
            })),
            &mut token,
        );
        // window.close(), as a sign-in window does when it is done.
        let _ = core.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                on_close();
                Ok(())
            })),
            &mut token,
        );
        let _ = core.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                if let Some(a) = args.filter(|_| guard_perms.get()) {
                    a.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                    // The blanket block leaves no per-site mark behind.
                    if let Ok(a) = a.cast::<ICoreWebView2PermissionRequestedEventArgs3>() {
                        a.SetSavesInProfile(false)?;
                    }
                }
                Ok(())
            })),
            &mut token,
        );
    }
    // Passwords are ours to keep (vault.rs), so the engine asks no more; what it saved before it still fills.
    // The rest of autofill stays on, private tabs never saving.
    if !private {
        unsafe {
            if let Ok(s) = core.Settings().and_then(|s| s.cast::<ICoreWebView2Settings4>()) {
                let _ = s.SetIsPasswordAutosaveEnabled(false);
                let _ = s.SetIsGeneralAutofillEnabled(true);
            }
        }
    }
}

/// `on_key` hears the Ctrl shortcuts pressed while this view has the keyboard; the page and engine do not.
pub fn shortcuts(view: &WebView, on_key: impl Fn(&'static str) + 'static) {
    let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
        let Some(a) = args else { return Ok(()) };
        let (mut kind, mut key) = (Default::default(), 0);
        unsafe {
            a.KeyEventKind(&mut kind)?;
            a.VirtualKey(&mut key)?;
            let held = |k: VIRTUAL_KEY| GetKeyState(k.0 as i32) < 0;
            // Alt is left out: AltGr, which types characters on a Turkish keyboard, is Ctrl+Alt.
            if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                && held(VK_CONTROL)
                && !held(VK_MENU)
                && !crate::desktop::RECORDING.load(std::sync::atomic::Ordering::Relaxed)
                && let Some(command) = crate::desktop::shortcut(key, held(VK_SHIFT), &crate::desktop::KEYS.read().unwrap())
            {
                a.SetHandled(true)?;
                on_key(command);
            }
        }
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { view.controller().add_AcceleratorKeyPressed(&handler, &mut token) };
}

/// `ask` gets what the password script of a page posts, with the page's address as the engine knows it.
pub fn on_keys(view: &WebView, ask: impl Fn(String, String) + 'static) {
    let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            let (mut text, mut from) = (PWSTR::null(), PWSTR::null());
            if unsafe { args.TryGetWebMessageAsString(&mut text) }.is_ok() {
                let text = take_pwstr(text);
                if text.starts_with("{\"wispKeys\"") {
                    unsafe { args.Source(&mut from)? };
                    ask(take_pwstr(from), text);
                }
            }
        }
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { view.webview().add_WebMessageReceived(&handler, &mut token) };
}

/// A message for the page's own scripts.
pub fn post(view: &WebView, text: &str) {
    let _ = unsafe { view.webview().PostWebMessageAsString(&HSTRING::from(text)) };
}

pub fn mute(view: &WebView, muted: bool) {
    if let Ok(core) = view.webview().cast::<ICoreWebView2_8>() {
        let _ = unsafe { core.SetIsMuted(muted) };
    }
}

/// Keeps the toolbar webview on top, cut to the title strip, the bottom bar and the open box so the page shows
/// everywhere else. All in pixels; `drop` is [x, y, width, height].
pub fn cut(ui: &WebView, width: i32, height: i32, top: i32, bar: i32, drop: Option<[i32; 4]>, corner: i32) {
    let mut hwnd = Default::default();
    if unsafe { ui.controller().ParentWindow(&mut hwnd) }.is_err() {
        return;
    }
    let hwnd = hwnd.0 as isize;
    unsafe {
        let region = CreateRectRgn(0, 0, width, top);
        let bottom = CreateRectRgn(0, height - bar, width, height);
        CombineRgn(region, region, bottom, 2);
        DeleteObject(bottom);
        if let Some([x, y, w, h]) = drop.filter(|d| d[3] > 0) {
            let part = CreateRoundRectRgn(x, y, x + w + 1, y + h + 1, corner, corner);
            CombineRgn(region, region, part, 2);
            DeleteObject(part);
        }
        SetWindowRgn(hwnd, region, 1); // the window owns the region now
        SetWindowPos(hwnd, 0, 0, 0, 0, 0, 0x13); // to the top; keep size, place and focus
    }
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateRectRgn(left: i32, top: i32, right: i32, bottom: i32) -> isize;
    fn CreateRoundRectRgn(left: i32, top: i32, right: i32, bottom: i32, width: i32, height: i32) -> isize;
    fn CombineRgn(target: isize, a: isize, b: isize, mode: i32) -> i32;
    fn DeleteObject(object: isize) -> i32;
}

/// One page process: the main frames (one per tab) it draws and its memory.
pub struct Renderer {
    pub frames: Vec<u32>,
    pub bytes: u64,
}

/// The id `Renderer::frames` knows a tab's page by.
pub fn frame_id(view: &WebView) -> u32 {
    let mut id = 0;
    if let Ok(core) = view.webview().cast::<ICoreWebView2_20>() {
        let _ = unsafe { core.FrameId(&mut id) };
    }
    id
}

/// Gives the page processes and the memory of the whole browser (engine and this program), as Task Manager counts it.
pub fn weigh(view: &WebView, done: impl FnOnce(Vec<Renderer>, u64) + 'static) {
    let environment = view
        .webview()
        .cast::<ICoreWebView2_2>()
        .and_then(|w| unsafe { w.Environment() })
        .and_then(|e| e.cast::<ICoreWebView2Environment13>());
    let Ok(environment) = environment else { return };
    let handler = GetProcessExtendedInfosCompletedHandler::create(Box::new(move |_, list| {
        let Some(list) = list else { return Ok(()) };
        let mut renderers = Vec::new();
        let mut total = private_bytes(unsafe { GetCurrentProcessId() });
        let mut count = 0;
        unsafe { list.Count(&mut count)? };
        for i in 0..count {
            unsafe {
                let entry = list.GetValueAtIndex(i)?;
                let info = entry.ProcessInfo()?;
                let (mut pid, mut kind) = (0, COREWEBVIEW2_PROCESS_KIND::default());
                info.ProcessId(&mut pid)?;
                info.Kind(&mut kind)?;
                let bytes = private_bytes(pid as u32);
                total += bytes;
                if kind == COREWEBVIEW2_PROCESS_KIND_RENDERER {
                    let frames = main_frames(&entry.AssociatedFrameInfos()?)?;
                    renderers.push(Renderer { frames, bytes });
                }
            }
        }
        done(renderers, total);
        Ok(())
    }));
    let _ = unsafe { environment.GetProcessExtendedInfos(&handler) };
}

// The tab frames that the listed frames belong to, each once.
fn main_frames(list: &ICoreWebView2FrameInfoCollection) -> windows_core::Result<Vec<u32>> {
    let mut found = Vec::new();
    unsafe {
        let each = list.GetIterator()?;
        let mut more = Default::default();
        each.HasCurrent(&mut more)?;
        while more.as_bool() {
            let mut frame: ICoreWebView2FrameInfo2 = each.GetCurrent()?.cast()?;
            while let Ok(parent) = frame.ParentFrameInfo().and_then(|p| p.cast()) {
                frame = parent;
            }
            let mut id = 0;
            frame.FrameId(&mut id)?;
            if !found.contains(&id) {
                found.push(id);
            }
            each.MoveNext(&mut more)?;
        }
    }
    Ok(found)
}

/// PROCESS_MEMORY_COUNTERS_EX2; the private working set is the number Task Manager shows.
#[repr(C)]
#[derive(Default)]
struct MemoryCounters {
    size: u32,
    page_faults: u32,
    other: [usize; 9],
    private_working_set: usize,
    shared_commit: u64,
}

fn private_bytes(pid: u32) -> u64 {
    const QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    let mut counters = MemoryCounters { size: size_of::<MemoryCounters>() as u32, ..Default::default() };
    unsafe {
        let process = OpenProcess(QUERY_LIMITED_INFORMATION, 0, pid);
        if process == 0 {
            return 0;
        }
        let ok = K32GetProcessMemoryInfo(process, &mut counters, counters.size);
        CloseHandle(process);
        if ok == 0 { 0 } else { counters.private_working_set as u64 }
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> u32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn CloseHandle(handle: isize) -> i32;
    fn K32GetProcessMemoryInfo(process: isize, counters: *mut MemoryCounters, size: u32) -> i32;
}

fn profile<T: Interface>(view: &WebView) -> Option<T> {
    let view = view.webview().cast::<ICoreWebView2_13>().ok()?;
    unsafe { view.Profile() }.and_then(|p| p.cast()).ok()
}

/// Puts the program into the Start menu, so Windows search finds it wherever its file is.
fn start_menu_shortcut() {
    let (Some(roaming), Ok(exe)) = (std::env::var_os("APPDATA"), std::env::current_exe()) else { return };
    let link = Path::new(&roaming).join(r"Microsoft\Windows\Start Menu\Programs\Wisp.lnk");
    unsafe {
        let Ok(shortcut) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return };
        let _ = shortcut.SetPath(&HSTRING::from(exe.as_path()));
        if let Ok(file) = shortcut.cast::<IPersistFile>() {
            let _ = file.Save(&HSTRING::from(link.as_path()), true);
        }
    }
}

/// Loads an unpacked extension into the profile; `done` gets its id in the engine.
pub fn add_extension(view: &WebView, folder: &Path, done: impl FnOnce(Result<String, String>) + 'static) {
    let Some(p) = profile::<ICoreWebView2Profile7>(view) else { return done(Err("Motor eklenti desteklemiyor".into())) };
    let handler = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(move |result, added| {
        done(match (result, added) {
            (Ok(()), Some(e)) => Ok(ext_id(&e)),
            (result, _) => Err(result.err().map(|e| e.message()).unwrap_or_default()),
        });
        Ok(())
    }));
    let _ = unsafe { p.AddBrowserExtension(&HSTRING::from(folder), &handler) };
}

fn ext_id(e: &ICoreWebView2BrowserExtension) -> String {
    let mut id = PWSTR::null();
    let _ = unsafe { e.Id(&mut id) };
    take_pwstr(id)
}

pub struct Extension {
    pub id: String,
    pub on: bool,
    raw: ICoreWebView2BrowserExtension,
}

impl Extension {
    pub fn enable(&self, on: bool, done: impl FnOnce() + 'static) {
        let handler = BrowserExtensionEnableCompletedHandler::create(Box::new(move |_| {
            done();
            Ok(())
        }));
        let _ = unsafe { self.raw.Enable(on, &handler) };
    }

    pub fn remove(&self, done: impl FnOnce() + 'static) {
        let handler = BrowserExtensionRemoveCompletedHandler::create(Box::new(move |_| {
            done();
            Ok(())
        }));
        let _ = unsafe { self.raw.Remove(&handler) };
    }
}

/// Everything the profile has loaded, the engine's own built-in ones included.
pub fn extensions(view: &WebView, done: impl FnOnce(Vec<Extension>) + 'static) {
    let Some(p) = profile::<ICoreWebView2Profile7>(view) else { return done(Vec::new()) };
    let handler = ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |_, list| {
        let mut found = Vec::new();
        if let Some(list) = list {
            unsafe {
                let mut count = 0;
                list.Count(&mut count)?;
                for i in 0..count {
                    let raw = list.GetValueAtIndex(i)?;
                    let mut on = Default::default();
                    raw.IsEnabled(&mut on)?;
                    found.push(Extension { id: ext_id(&raw), on: on.as_bool(), raw });
                }
            }
        }
        done(found);
        Ok(())
    }));
    let _ = unsafe { p.GetBrowserExtensions(&handler) };
}

/// Clears the named kinds for every site at once: history, cookies, data, cache, passwords.
pub fn clear_browsing_data(view: &WebView, what: &[&str]) {
    let kinds = what.iter().fold(0, |all, name| {
        all | match *name {
            "history" => COREWEBVIEW2_BROWSING_DATA_KINDS_BROWSING_HISTORY.0 | COREWEBVIEW2_BROWSING_DATA_KINDS_DOWNLOAD_HISTORY.0,
            "cookies" => COREWEBVIEW2_BROWSING_DATA_KINDS_COOKIES.0,
            "data" => COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_DOM_STORAGE.0,
            "cache" => COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE.0,
            "passwords" => COREWEBVIEW2_BROWSING_DATA_KINDS_PASSWORD_AUTOSAVE.0,
            _ => 0,
        }
    });
    if let Some(p) = profile::<ICoreWebView2Profile2>(view).filter(|_| kinds != 0) {
        let done = ClearBrowsingDataCompletedHandler::create(Box::new(|_| Ok(())));
        let _ = unsafe { p.ClearBrowsingData(COREWEBVIEW2_BROWSING_DATA_KINDS(kinds), &done) };
    }
}

/// One DevTools command on the profile; `done` gets the JSON answer, empty if it failed.
pub fn devtools(view: &WebView, method: &str, params: &Value, done: impl FnOnce(String) + 'static) {
    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, answer| {
        done(if result.is_ok() { answer } else { String::new() });
        Ok(())
    }));
    let _ = unsafe { view.webview().CallDevToolsProtocolMethod(&HSTRING::from(method), &HSTRING::from(params.to_string()), &handler) };
}

/// The permissions sites hold or were refused: (kind, origin, state).
pub fn permissions(view: &WebView, done: impl FnOnce(Vec<(i32, String, i32)>) + 'static) {
    let Some(p) = profile::<ICoreWebView2Profile4>(view) else { return };
    let handler = GetNonDefaultPermissionSettingsCompletedHandler::create(Box::new(move |_, list| {
        let mut found = Vec::new();
        if let Some(list) = list {
            unsafe {
                let mut count = 0;
                list.Count(&mut count)?;
                for i in 0..count {
                    let entry = list.GetValueAtIndex(i)?;
                    let (mut kind, mut state, mut origin) = (Default::default(), Default::default(), PWSTR::null());
                    let kind_of: &mut COREWEBVIEW2_PERMISSION_KIND = &mut kind;
                    let state_of: &mut COREWEBVIEW2_PERMISSION_STATE = &mut state;
                    entry.PermissionKind(kind_of)?;
                    entry.PermissionState(state_of)?;
                    entry.PermissionOrigin(&mut origin)?;
                    found.push((kind.0, take_pwstr(origin), state.0));
                }
            }
        }
        done(found);
        Ok(())
    }));
    let _ = unsafe { p.GetNonDefaultPermissionSettings(&handler) };
}

/// Back to "ask next time".
pub fn reset_permission(view: &WebView, kind: i32, origin: &str) {
    let Some(p) = profile::<ICoreWebView2Profile4>(view) else { return };
    let done = SetPermissionStateCompletedHandler::create(Box::new(|_| Ok(())));
    let _ = unsafe {
        p.SetPermissionState(COREWEBVIEW2_PERMISSION_KIND(kind), &HSTRING::from(origin), COREWEBVIEW2_PERMISSION_STATE_DEFAULT, &done)
    };
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowRgn(hwnd: isize, region: isize, redraw: i32) -> i32;
    fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, width: i32, height: i32, flags: u32) -> i32;
    fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
}

/// Native yes/no box; "No" is the default button.
pub fn confirm(hwnd: isize, text: &str) -> bool {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    const YESNO_WARNING_DEFAULT_NO: u32 = 0x4 | 0x30 | 0x100;
    unsafe { MessageBoxW(hwnd, wide(text).as_ptr(), wide("Wisp").as_ptr(), YESNO_WARNING_DEFAULT_NO) == 6 }
}

pub fn alert(hwnd: isize, text: &str) {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    unsafe { MessageBoxW(hwnd, wide(text).as_ptr(), wide("Wisp").as_ptr(), 0x10) };
}

/// Windows' own "save as" window, offering `name`; None when it is closed without a choice.
pub fn save_file(owner: isize, name: &str) -> Option<std::path::PathBuf> {
    unsafe {
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dialog.SetFileName(&HSTRING::from(name)).ok()?;
        dialog.SetDefaultExtension(&HSTRING::from("csv")).ok()?;
        dialog.Show(Some(windows::Win32::Foundation::HWND(owner as *mut _))).ok()?;
        let path = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = path.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(path.0 as *const _));
        text.map(std::path::PathBuf::from)
    }
}

/// Windows' own "pick a folder" window; None when it is closed without a choice.
pub fn pick_folder(owner: isize) -> Option<std::path::PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dialog.SetOptions(dialog.GetOptions().ok()? | FOS_PICKFOLDERS).ok()?;
        dialog.Show(Some(windows::Win32::Foundation::HWND(owner as *mut _))).ok()?;
        let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(name.0 as *const _));
        path.map(std::path::PathBuf::from)
    }
}

/// `on` hears when the page starts and stops playing sound.
pub fn on_zoom(view: &WebView, on: impl Fn(u64) + 'static) {
    let handler = webview2_com::ZoomFactorChangedEventHandler::create(Box::new(move |sender, _| {
        if let Some(s) = sender {
            let mut factor = 1.0;
            unsafe { s.ZoomFactor(&mut factor)? };
            on((factor * 100.0).round() as u64);
        }
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { view.controller().add_ZoomFactorChanged(&handler, &mut token) };
}

pub fn on_audio(view: &WebView, on: impl Fn(bool) + 'static) {
    let Ok(core) = view.webview().cast::<ICoreWebView2_8>() else { return };
    let handler = webview2_com::IsDocumentPlayingAudioChangedEventHandler::create(Box::new(move |sender, _| {
        if let Some(s) = sender {
            let mut playing = false.into();
            unsafe { s.cast::<ICoreWebView2_8>()?.IsDocumentPlayingAudio(&mut playing)? };
            on(playing.as_bool());
        }
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { core.add_IsDocumentPlayingAudioChanged(&handler, &mut token) };
}
