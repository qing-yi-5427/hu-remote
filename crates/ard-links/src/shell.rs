use std::{io, path::PathBuf};
use windows::{
    Security::Credentials::UI::{
        UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
    },
    Win32::{
        Foundation::HWND,
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile},
            WinRT::{
                IUserConsentVerifierInterop, RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
            },
        },
        UI::Shell::{
            FOLDERID_Desktop, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink,
        },
    },
    core::{HSTRING, Interface, factory},
};
use windows_future::IAsyncOperation;

struct Apartment;
impl Apartment {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: `RoInitialize` is the documented way to enter a WinRT
        // apartment; the matching `RoUninitialize` runs in this type's `Drop`,
        // so every worker thread balances its own initialization exactly once.
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: pairs with the `RoInitialize` in `new`, on the same thread.
        unsafe { RoUninitialize() };
    }
}
/// Call on a worker thread. The prompt is owned by the initiating desktop window.
pub fn verify_user(hwnd: isize, message: &str) -> Result<(), String> {
    if hwnd == 0 {
        return Err("无法定位发起验证的窗口".into());
    }
    let run = || -> windows::core::Result<bool> {
        let _apartment = Apartment::new()?;
        if UserConsentVerifier::CheckAvailabilityAsync()?.get()?
            != UserConsentVerifierAvailability::Available
        {
            return Ok(false);
        }
        let verifier: IUserConsentVerifierInterop = factory::<UserConsentVerifier, _>()?;
        // SAFETY: `verify_user` rejected a null handle, and the caller passes the
        // live HWND of the initiating desktop window. The apartment above owns
        // the WinRT objects this call touches.
        let request: IAsyncOperation<UserConsentVerificationResult> = unsafe {
            verifier
                .RequestVerificationForWindowAsync(HWND(hwnd as *mut _), &HSTRING::from(message))?
        };
        Ok(request.get()? == UserConsentVerificationResult::Verified)
    };
    if run().map_err(|e| e.to_string())? {
        Ok(())
    } else {
        Err("Windows Hello 未完成验证，请检查本机设置或重试".into())
    }
}

pub fn create_shortcut(profile: &str) -> io::Result<PathBuf> {
    create_named_shortcut(profile, profile)
}

pub fn create_named_shortcut(label: &str, profile: &str) -> io::Result<PathBuf> {
    if label.trim().is_empty()
        || label.chars().any(char::is_control)
        || profile.trim().is_empty()
        || profile.chars().any(char::is_control)
    {
        return Err(io::Error::other("配置名称无效"));
    }
    let executable = std::env::current_exe()?;
    let profile = profile.to_owned();
    let label = label.to_owned();
    // Shell APIs run in their own initialized apartment, also when called by a GUI STA.
    std::thread::spawn(move || -> io::Result<PathBuf> {
        let _apartment = Apartment::new().map_err(io::Error::other)?;
        // SAFETY: the thread entered its own apartment above. `SHGetKnownFolderPath`
        // returns a `CoTaskMemAlloc` string that is copied out and freed exactly
        // once here; `CoCreateInstance` creates the in-process shell link object.
        unsafe {
            let desktop = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None)
                .map_err(io::Error::other)?;
            let dir = desktop.to_string().map(PathBuf::from);
            CoTaskMemFree(Some(desktop.as_ptr().cast()));
            let clean: String = label
                .chars()
                .take(80)
                .map(|c| if r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
                .collect();
            let base = format!("互 - {}", clean.trim_end_matches(['.', ' ']));
            let dir = dir.map_err(io::Error::other)?;
            let mut path = dir.join(format!("{base}.lnk"));
            let mut count = 1;
            while path.exists() {
                count += 1;
                path = dir.join(format!("{base} ({count}).lnk"));
            }
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(io::Error::other)?;
            link.SetPath(&HSTRING::from(executable.as_os_str()))
                .map_err(io::Error::other)?;
            link.SetArguments(&HSTRING::from(format!("--profile {}", quote_arg(&profile))))
                .map_err(io::Error::other)?;
            let file: IPersistFile = link.cast().map_err(io::Error::other)?;
            file.Save(&HSTRING::from(path.as_os_str()), true)
                .map_err(io::Error::other)?;
            Ok(path)
        }
    })
    .join()
    .map_err(|_| io::Error::other("创建快捷方式失败"))?
}

// Windows command-line escaping inside a quoted argument.
fn quote_arg(s: &str) -> String {
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in s.chars() {
        if c == '\\' {
            slashes += 1;
            continue;
        }
        out.extend(std::iter::repeat_n(
            '\\',
            if c == '"' { slashes * 2 + 1 } else { slashes },
        ));
        slashes = 0;
        out.push(c);
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}
