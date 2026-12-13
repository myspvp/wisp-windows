# Wisp for Windows

A small web browser written in Rust that tries to stay light on memory. Tabs and the address bar sit at the bottom (or at the top, if you prefer), and every tab shows how much memory it is using. The interface is in Turkish.

There is also a [macOS version](https://github.com/myspvp/wisp-macos), not yet tested on a real Mac.

## Download

[**Download `wisp.exe`**](https://github.com/myspvp/wisp-windows/releases/latest/download/wisp.exe) and run it. There is no installer.

- Windows 10 or 11 with the Microsoft Edge WebView2 runtime (already present on Windows 11 and most Windows 10 machines).
- The file is not code-signed, so Windows may say it "protected your PC". Choose **More info**, then **Run anyway**.
- Put it in a folder you can write to (not Program Files), otherwise it cannot update itself.
- Updates are downloaded at start, checked against the author's signature and used from the next start.

## Features

**Tabs**
- Memory use on every tab (green, yellow, red) and a total for the whole browser.
- Idle tabs go to sleep after 5 minutes (adjustable) and wake up when clicked.
- Drag to reorder. Tab groups with a name and a colour: drag tabs in, click the group to open its list, drag them out again. Groups are kept between sessions.
- Private mode with its own set of tabs, switched on and off from the title strip.
- A separate volume level for each tab, and a speaker button to mute the one that is playing.
- Pinned tabs, and last time's tabs can be brought back (asked, or by itself).
- A playing video moves into a small window when you switch tabs.

**Everyday use**
- Can be your default browser: a link clicked in another program opens as a new tab in the open window.
- Keyboard shortcuts: Ctrl+T, Ctrl+W, Ctrl+Shift+T, Ctrl+Tab, Ctrl+1 to 9, Ctrl+L, Ctrl+D, Ctrl+H, Ctrl+J and Ctrl+Shift+N (private mode).
- A password manager: Wisp asks before saving, fills sign-in forms and lists what is saved. Passwords are kept in Windows Credential Manager, and opening the list asks for your Windows PIN, fingerprint or account password (on a computer with none of them, it asks you to confirm) and locks again after 5 minutes. Passwords can be imported from and exported to a CSV file. Private tabs never save.
- Bookmarks with folders, history, and a new tab page with your own site shortcuts.
- Import of bookmarks and history from Brave, Chrome or Edge.
- Extensions from the Chrome Web Store.
- A YouTube video opens at the minute you left it.
- Choose the download folder; a download never overwrites a file.
- DuckDuckGo by default; Google and Bing are options.
- Zoom, opening animation and sound (can be turned off).

**Make it yours**
- Four themes (black, dark grey, night blue, light) and an accent colour.
- Toolbar at the bottom or top, in three sizes, with round or sharp corners; memory numbers on tabs can be hidden.
- Your own colour or picture behind the new tab page.

**Safety and privacy**
- Ad and tracker blocker (about 87,000 domains from [StevenBlack/hosts](https://github.com/StevenBlack/hosts)).
- Pop-up blocking, and Microsoft SmartScreen warnings for dangerous sites.
- Look up a downloaded file on VirusTotal, Hybrid Analysis, MetaDefender or Kaspersky. Only its SHA-256 fingerprint is used; the file is never uploaded.
- See and delete what sites have left behind: history, cookies, stored data and permissions.
- History, bookmarks and settings stay on your computer. Wisp has no telemetry of its own. The Edge engine underneath is Microsoft's, and SmartScreen (which can be turned off) sends addresses to Microsoft to check them.

## Memory compared with Brave

Measured once, on 12 December 2026, on one Windows 11 computer, with the same video open in both browsers. Each had two page processes and two extension processes. The figure is the private working set of all of the browser's processes (the number Task Manager shows), averaged over five readings.

| | Wisp | Brave | Difference |
|---|---|---|---|
| Video playing | 858 MB | 1,213 MB | 29% less |
| Video paused | 711 MB | 1,147 MB | 38% less |

CPU use was about the same (around 1% while playing).

This is a single real-world reading, not a controlled benchmark: the two browsers' extensions were not necessarily the same ones. An empty new tab used about 110 MB in total in a separate test on the same computer.

## How it works

Wisp does not have a rendering engine of its own. Pages are drawn by the Microsoft Edge WebView2 engine (the same Chromium family as Chrome and Brave), so a single heavy page costs about as much as anywhere else. The saving comes from what is around it:

- The window and toolbar are a small Rust program ([tao](https://github.com/tauri-apps/tao) and [wry](https://github.com/tauri-apps/wry)) with one plain HTML page for the interface.
- Background tabs are told to give memory back, and idle ones are closed down completely until you return.
- Ads that are never loaded take no memory.

## Build from source

You need [Rust](https://rustup.rs) (stable).

```powershell
cargo build --release
```

The program is written to `target\release\wisp.exe`. Tests: `cargo test --release`.

## Third-party material

See [THIRD-PARTY.md](THIRD-PARTY.md).
