//! Saved passwords on Windows: kept in its Credential Manager, asked for by the PIN or fingerprint question.

use windows_future::IAsyncOperation;
use windows::Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCOUNT_RESTRICTION, ERROR_LOGON_FAILURE, HANDLE, HWND};
use windows::Win32::Security::{LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT, LogonUserW};
use windows::Win32::Security::Credentials::{CRED_PACK_FLAGS, CREDUI_INFOW, CREDUIWIN_ENUMERATE_CURRENT_USER, CredUIPromptForWindowsCredentialsW, CredUnPackAuthenticationBufferW};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::Security::Credentials::{CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredEnumerateW, CredFree, CredReadW, CredWriteW};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::WinRT::{IUserConsentVerifierInterop, RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::{HSTRING, PCWSTR, PWSTR, factory, w};

/// The site a page address belongs to: passwords are kept and given per site. Only encrypted pages have one
/// (and this computer's own, which never leave it).
pub fn site(address: &str) -> Option<String> {
    let (scheme, rest) = address.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    let local = host == "localhost" || host.starts_with("localhost:") || host == "127.0.0.1" || host.starts_with("127.0.0.1:");
    let fine = !host.is_empty() && !host.contains(['@', ' ']) && (scheme == "https" || (scheme == "http" && local));
    fine.then(|| format!("{scheme}://{host}"))
}

/// An entry's name: who saved it, the site (which has no spaces) and the user name.
fn target(owner: &str, site: &str, user: &str) -> HSTRING {
    HSTRING::from(format!("Wisp/{owner}/{site} {user}"))
}

pub fn save(owner: &str, site: &str, user: &str, password: &str) -> bool {
    let (mut name, mut who): (Vec<u16>, Vec<u16>) = (wide(&target(owner, site, user).to_string_lossy()), wide(user));
    let mut secret: Vec<u8> = password.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let entry = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(name.as_mut_ptr()),
        UserName: PWSTR(who.as_mut_ptr()),
        CredentialBlob: secret.as_mut_ptr(),
        CredentialBlobSize: secret.len() as u32,
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    unsafe { CredWriteW(&entry, 0).is_ok() }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn password(owner: &str, site: &str, user: &str) -> Option<String> {
    let mut found = std::ptr::null_mut::<CREDENTIALW>();
    unsafe {
        CredReadW(&target(owner, site, user), CRED_TYPE_GENERIC, None, &mut found).ok()?;
        let secret = std::slice::from_raw_parts((*found).CredentialBlob, (*found).CredentialBlobSize as usize);
        let units: Vec<u16> = secret.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
        CredFree(found.cast());
        String::from_utf16(&units).ok()
    }
}

/// Every saved (site, user name), in order.
pub fn list(owner: &str) -> Vec<(String, String)> {
    let prefix = format!("Wisp/{owner}/");
    let (mut count, mut all) = (0, std::ptr::null_mut::<*mut CREDENTIALW>());
    let mut found = Vec::new();
    unsafe {
        if CredEnumerateW(&HSTRING::from(format!("{prefix}*")), None, &mut count, &mut all).is_err() {
            return found; // also how "none" is answered
        }
        for &entry in std::slice::from_raw_parts(all, count as usize) {
            let name = (*entry).TargetName.to_string().unwrap_or_default();
            if let Some((site, user)) = name.strip_prefix(&prefix).and_then(|n| n.split_once(' ')) {
                found.push((site.to_string(), user.to_string()));
            }
        }
        CredFree(all.cast());
    }
    found.sort();
    found
}

pub fn delete(owner: &str, site: &str, user: &str) {
    let _ = unsafe { CredDeleteW(&target(owner, site, user), CRED_TYPE_GENERIC, None) };
}

#[derive(Clone, Copy, PartialEq)]
pub enum Check {
    Yes,
    No,
    Unavailable, // this computer has no PIN or fingerprint set up
}

/// Asks for the Windows PIN or fingerprint over the window `hwnd`. Answers from another thread.
pub fn verify(hwnd: isize, text: &'static str, done: impl FnOnce(Check) + Send + 'static) {
    std::thread::spawn(move || {
        let ask = || -> windows::core::Result<UserConsentVerificationResult> {
            unsafe {
                let _ = RoInitialize(RO_INIT_MULTITHREADED);
                let desktop = factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
                let answer: IAsyncOperation<UserConsentVerificationResult> = desktop.RequestVerificationForWindowAsync(HWND(hwnd as _), &HSTRING::from(text))?;
                answer.join()
            }
        };
        use UserConsentVerificationResult as R;
        done(match ask() {
            Ok(R::Verified) => Check::Yes,
            Ok(R::DeviceNotPresent | R::NotConfiguredForUser | R::DisabledByPolicy) => Check::Unavailable,
            _ => Check::No,
        });
    });
}

/// Windows' own box for the account's password, checked by signing in with it. `Unavailable`: the account has none.
pub fn account_password(hwnd: isize) -> Check {
    let info = CREDUI_INFOW {
        cbSize: size_of::<CREDUI_INFOW>() as u32,
        hwndParent: HWND(hwnd as _),
        pszCaptionText: w!("Wisp"),
        pszMessageText: w!("Şifreleri açmak için Windows şifreni gir"),
        ..Default::default()
    };
    let mut wrong = 0;
    for _ in 0..3 {
        let (mut package, mut buffer, mut size) = (0, std::ptr::null_mut::<std::ffi::c_void>(), 0);
        let asked = unsafe { CredUIPromptForWindowsCredentialsW(Some(&info), wrong, &mut package, None, 0, &mut buffer, &mut size, None, CREDUIWIN_ENUMERATE_CURRENT_USER) };
        if asked != 0 {
            return Check::No; // closed
        }
        let (mut name, mut domain, mut password) = ([0u16; 512], [0u16; 512], [0u16; 512]);
        let (mut name_len, mut domain_len, mut password_len) = (512, 512, 512);
        let unpacked = unsafe {
            let out = CredUnPackAuthenticationBufferW(CRED_PACK_FLAGS(0), buffer, size, Some(PWSTR(name.as_mut_ptr())), &mut name_len, Some(PWSTR(domain.as_mut_ptr())), Some(&mut domain_len), Some(PWSTR(password.as_mut_ptr())), &mut password_len);
            std::ptr::write_bytes(buffer.cast::<u8>(), 0, size as usize);
            CoTaskMemFree(Some(buffer));
            out.is_ok()
        };
        // "PC\name" signs in as two parts, an e-mail address as one.
        let full = String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(0)]);
        let (place, user) = match full.split_once('\\') {
            Some((place, user)) => (Some(HSTRING::from(place)), HSTRING::from(user)),
            None => (None, HSTRING::from(full.as_str())),
        };
        let mut token = HANDLE::default();
        let signed = unpacked.then(|| unsafe {
            LogonUserW(&user, place.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())), PCWSTR(password.as_ptr()), LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT, &mut token)
        });
        password.fill(0);
        match signed {
            Some(Ok(())) => {
                let _ = unsafe { CloseHandle(token) };
                return Check::Yes;
            }
            // The right (empty) password of an account that has none.
            Some(Err(e)) if e.code() == ERROR_ACCOUNT_RESTRICTION.to_hresult() => return Check::Unavailable,
            _ => wrong = ERROR_LOGON_FAILURE.0,
        }
    }
    Check::No
}

/// Puts `text` on the clipboard, marked to stay out of clipboard history and cloud sync.
pub fn copy(hwnd: isize, text: &str) -> bool {
    unsafe fn put(format: u32, bytes: &[u8]) -> windows::core::Result<()> {
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), GlobalLock(memory).cast(), bytes.len());
            let _ = GlobalUnlock(memory);
            SetClipboardData(format, Some(HANDLE(memory.0)))?; // the clipboard owns it now
        }
        Ok(())
    }
    const UNICODE_TEXT: u32 = 13;
    let units: Vec<u8> = wide(text).into_iter().flat_map(u16::to_le_bytes).collect();
    unsafe {
        if OpenClipboard(Some(HWND(hwnd as _))).is_err() {
            return false;
        }
        let done = EmptyClipboard().is_ok() && put(UNICODE_TEXT, &units).is_ok();
        let _ = put(RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")), &[0; 4]);
        let _ = CloseClipboard();
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites() {
        assert_eq!(site("https://a.com:8443/x?y#z").as_deref(), Some("https://a.com:8443"));
        assert_eq!(site("http://127.0.0.1:5000/").as_deref(), Some("http://127.0.0.1:5000"));
        for no in ["http://a.com/", "https://u@a.com/", "file:///c:/a.html", "data:text/html,x", "http://localhost.evil.com/"] {
            assert_eq!(site(no), None, "{no}");
        }
    }

    // Writes to the real Credential Manager under a name of its own, and takes it away again.
    #[test]
    fn kept_and_given_back() {
        let owner = format!("test-{}", std::process::id());
        assert!(save(&owner, "https://a.com", "ali veli", "p4ss şifre"));
        assert_eq!(list(&owner), [("https://a.com".to_string(), "ali veli".to_string())]);
        assert_eq!(password(&owner, "https://a.com", "ali veli").as_deref(), Some("p4ss şifre"));
        delete(&owner, "https://a.com", "ali veli");
        assert!(list(&owner).is_empty());
    }
}
