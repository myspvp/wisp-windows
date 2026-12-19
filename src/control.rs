//! Remote control for test tools. Started the way a headless Chrome is (`--headless --remote-debugging-port
//! --user-data-dir`), the program is only an engine in an off-screen window on that folder: no toolbar, no
//! records, no passwords, no updates. The user's own Wisp is never the one being driven.

use std::path::{Path, PathBuf};
use std::{fs, thread, time::Duration};
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::platform::windows::WindowBuilderExtWindows;
use tao::window::WindowBuilder;
use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows};

/// The profile folder asked for, if these are the arguments of a headless start. Never one of our own.
fn profile(args: &[String], own: &Path) -> Option<PathBuf> {
    let has = |name: &str| args.iter().any(|a| a.starts_with(name));
    if !has("--headless") || !has("--remote-debugging-port=") {
        return None;
    }
    let dir = PathBuf::from(args.iter().find_map(|a| a.strip_prefix("--user-data-dir="))?);
    let lower = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
    (dir.is_absolute() && !lower(&dir).starts_with(&lower(own)) && !lower(&dir).contains("..")).then_some(dir)
}

/// Runs until the caller kills the process, if it was started to be controlled; returns at once otherwise.
pub fn run(own: &Path) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(dir) = profile(&args, own) else { return };
    let size = args
        .iter()
        .find_map(|a| a.strip_prefix("--window-size=")?.split_once(','))
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .unwrap_or((1280.0, 720.0));
    let flags: Vec<&str> = args.iter().map(String::as_str).filter(|a| a.starts_with("--") && !a.starts_with("--headless") && !a.starts_with("--user-data-dir")).collect();

    // The engine writes the port one folder down; callers look for it in the folder they named.
    let (from, to) = (dir.join("EBWebView").join("DevToolsActivePort"), dir.join("DevToolsActivePort"));
    let _ = fs::remove_file(&from);
    thread::spawn(move || {
        for _ in 0..600 {
            if fs::read_to_string(&from).is_ok_and(|s| s.lines().count() >= 2) {
                let _ = fs::copy(&from, &to);
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    });

    let events = EventLoop::new();
    // Off screen rather than hidden: a hidden page draws no frames.
    let window = WindowBuilder::new()
        .with_title("Wisp")
        .with_decorations(false)
        .with_focused(false)
        .with_skip_taskbar(true)
        .with_inner_size(LogicalSize::<f64>::new(size.0, size.1))
        .with_position(PhysicalPosition::new(-32000, -32000))
        .build(&events)
        .expect("window");
    let mut ctx = WebContext::new(Some(dir));
    let _page = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_url("about:blank")
        .with_focused(false)
        .with_additional_browser_args(flags.join(" "))
        .build(&window)
        .expect("webview");
    events.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        if let Event::WindowEvent { event: WindowEvent::CloseRequested, .. } = event {
            *flow = ControlFlow::Exit;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_headless_start_on_another_folder() {
        let own = Path::new(r"C:\Users\a\AppData\Local\WeakBrowser");
        let start = |dir: &str| vec!["--headless=new".into(), "--remote-debugging-port=0".into(), format!("--user-data-dir={dir}")];
        assert!(profile(&start(r"C:\Temp\x"), own).is_some());
        assert!(profile(&start(r"c:/users/a/appdata/local/weakbrowser/webview"), own).is_none());
        assert!(profile(&start(r"C:\Temp\..\x"), own).is_none());
        assert!(profile(&["https://example.com".to_string()], own).is_none());
        assert!(profile(&start(r"C:\Temp\x")[1..], own).is_none());
    }
}
