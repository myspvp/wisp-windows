//! How the rest of Windows reaches the program: links opened outside, the default-browser entries and Ctrl keys.

use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::io::FromRawHandle;
use std::path::Path;
use std::sync::RwLock;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use windows::Win32::Foundation::{ERROR_PIPE_BUSY, ERROR_SUCCESS, HANDLE};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL};
use windows::core::{HSTRING, w};

use crate::store::ACTIONS;

/// Names this copy's pipe and saved passwords after its data folder, so a copy run on another folder shares neither.
pub fn id(dir: &Path) -> String {
    // FNV-1a: the name must stay the same from one version to the next.
    let hash = dir.to_string_lossy().to_lowercase().bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("{hash:016x}")
}

fn file_address(path: &Path) -> String {
    let mut out = String::from("file:///");
    for c in path.to_string_lossy().chars() {
        match c {
            '\\' => out.push('/'),
            '%' => out.push_str("%25"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            ' ' => out.push_str("%20"),
            c => out.push(c),
        }
    }
    out
}

/// What may be asked to open from outside: a web address or a saved page. Anything else is ignored.
pub fn link(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let page = lower.ends_with(".htm") || lower.ends_with(".html");
    if lower.starts_with("http://") || lower.starts_with("https://") || (page && lower.starts_with("file:///")) {
        Some(text.into())
    } else if page && !text.starts_with('-') && Path::new(text).is_file() {
        std::path::absolute(text).ok().map(|p| file_address(&p))
    } else {
        None
    }
}

fn pipe(id: &str) -> String {
    format!(r"\\.\pipe\wisp-{id}")
}

/// Hands `url` to the copy already open. False if there is none.
pub fn forward(id: &str, url: &str) -> bool {
    for _ in 0..20 {
        match std::fs::OpenOptions::new().write(true).open(pipe(id)) {
            Ok(mut open) => {
                // We were started by the user's click: pass the right to come to the front on.
                let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
                return open.write_all(url.as_bytes()).is_ok();
            }
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return false,
        }
    }
    false
}

/// Waits for links from later copies. Does nothing if an open copy is already waiting.
pub fn listen(id: &str, on_link: impl Fn(String) + Send + 'static) {
    // The default rights of a pipe let only this user (and administrators) write to it.
    let mode = PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let handle = unsafe { CreateNamedPipeW(&HSTRING::from(pipe(id)), PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE, mode, 1, 0, 8192, 0, None) };
    if handle.is_invalid() {
        return;
    }
    let raw = handle.0 as usize;
    std::thread::spawn(move || {
        let handle = HANDLE(raw as _);
        // SAFETY: the pipe stays open as long as the program runs, so it is never closed through this.
        let file = ManuallyDrop::new(unsafe { std::fs::File::from_raw_handle(raw as _) });
        loop {
            // Fails harmlessly when the other side connected before we got here.
            let _ = unsafe { ConnectNamedPipe(handle, None) };
            let mut text = String::new();
            let _ = (&*file).take(8192).read_to_string(&mut text);
            let _ = unsafe { DisconnectNamedPipe(handle) };
            if let Some(url) = link(&text) {
                on_link(url);
            }
        }
    });
}

/// (key under the user's part of the registry, value name, value); an empty name is the key's own value.
fn entries(exe: &str) -> Vec<(String, &'static str, String)> {
    const CLIENT: &str = r"Software\Clients\StartMenuInternet\Wisp";
    const PAGE: &str = r"Software\Classes\WispHTML";
    let (icon, open) = (format!("{exe},0"), format!("\"{exe}\" \"%1\""));
    let mut out = vec![
        (PAGE.into(), "", "Wisp HTML Belgesi".into()),
        (format!(r"{PAGE}\DefaultIcon"), "", icon.clone()),
        (format!(r"{PAGE}\shell\open\command"), "", open),
        (CLIENT.into(), "", "Wisp".into()),
        (format!(r"{CLIENT}\DefaultIcon"), "", icon.clone()),
        (format!(r"{CLIENT}\shell\open\command"), "", format!("\"{exe}\"")),
        (format!(r"{CLIENT}\Capabilities"), "ApplicationName", "Wisp".into()),
        (format!(r"{CLIENT}\Capabilities"), "ApplicationDescription", "Az bellek kullanan web tarayıcısı".into()),
        (format!(r"{CLIENT}\Capabilities"), "ApplicationIcon", icon),
        (format!(r"{CLIENT}\Capabilities\StartMenu"), "StartMenuInternet", "Wisp".into()),
        (r"Software\RegisteredApplications".into(), "Wisp", format!(r"{CLIENT}\Capabilities")),
    ];
    for scheme in ["http", "https"] {
        out.push((format!(r"{CLIENT}\Capabilities\URLAssociations"), scheme, "WispHTML".into()));
    }
    for kind in [".htm", ".html"] {
        out.push((format!(r"{CLIENT}\Capabilities\FileAssociations"), kind, "WispHTML".into()));
    }
    out
}

/// Tells Windows this is a browser and opens its page for choosing one: Windows lets only the user choose.
pub fn register_browser() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let written = entries(&exe.to_string_lossy()).iter().all(|(key, name, value)| {
        let value = HSTRING::from(value);
        let bytes = (value.len() as u32 + 1) * 2;
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(*name), REG_SZ.0, Some(value.as_ptr().cast()), bytes) == ERROR_SUCCESS }
    });
    if written {
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
            ShellExecuteW(None, w!("open"), w!("ms-settings:defaultapps?registeredAppUser=Wisp"), None, None, SW_SHOWNORMAL);
        }
    }
    written
}

/// The shortcuts in force (store::ACTIONS order), and whether the settings page is waiting to hear a new one.
pub static KEYS: RwLock<[u32; ACTIONS.len()]> = RwLock::new([0; ACTIONS.len()]);
pub static RECORDING: AtomicBool = AtomicBool::new(false);

/// The command a key pressed with Ctrl stands for.
pub fn shortcut(key: u32, shift: bool, keys: &[u32; ACTIONS.len()]) -> Option<&'static str> {
    let code = key + if shift { 256 } else { 0 };
    if let Some(at) = keys.iter().position(|&k| k == code) {
        return Some(ACTIONS[at].0);
    }
    // Always there, as in other browsers: Page Up and Down walk the tabs, a number picks one.
    Some(match key {
        33 if !shift => "prev",
        34 if !shift => "next",
        0x31..=0x39 if !shift => ["1", "2", "3", "4", "5", "6", "7", "8", "9"][(key - 0x31) as usize],
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_from_outside() {
        assert_eq!(link("https://a.com/x y").as_deref(), Some("https://a.com/x y"));
        assert_eq!(link("file:///C:/a.html").as_deref(), Some("file:///C:/a.html"));
        for no in ["", "--flag", "javascript:alert(1)", "file:///C:/a.exe", r"C:\Windows\win.ini", r"C:\no-such-file.html"] {
            assert_eq!(link(no), None, "{no}");
        }
        assert_eq!(file_address(Path::new(r"C:\a b\#1.html")), "file:///C:/a%20b/%231.html");
    }

    #[test]
    fn ctrl_keys() {
        let own = ACTIONS.map(|a| a.1);
        let shortcut = |key, shift| super::shortcut(key, shift, &own);
        assert_eq!(shortcut('T' as u32, false), Some("new"));
        assert_eq!(shortcut('T' as u32, true), Some("reopen"));
        assert_eq!(shortcut('3' as u32, false), Some("3"));
        assert_eq!(shortcut(9, true), Some("prev"));
        let mut moved = own;
        moved[0] = 'E' as u32;
        assert_eq!(super::shortcut('E' as u32, false, &moved), Some("new"));
        assert_eq!(super::shortcut('T' as u32, false, &moved), None);
        assert_eq!(shortcut('C' as u32, false), None);
        assert_eq!(shortcut(0x74, false), None); // F5 has the code of 't'
    }

    #[test]
    fn browser_entries() {
        let all = entries(r"C:\w\wisp.exe");
        assert!(all.iter().any(|(k, _, v)| k.ends_with(r"WispHTML\shell\open\command") && v == "\"C:\\w\\wisp.exe\" \"%1\""));
        assert!(all.iter().any(|(k, n, _)| k == r"Software\RegisteredApplications" && *n == "Wisp"));
    }
}
