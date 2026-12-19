//! Ask Windows for elevation once on a normal desktop launch.
use super::platform;
use std::{env, ffi::OsString, os::windows::ffi::OsStrExt, ptr::null};
use windows_sys::Win32::{
    System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    },
    UI::{
        Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

const ATTEMPTED: &str = "--uac-attempted";
const FORWARD: &str = "--uac-forward";

pub(super) fn forwarding_requested() -> bool {
    env::args_os().any(|arg| arg == FORWARD)
}

// Forward only known, constant flags. The marker prevents a loop if Windows
// returns a filtered token. Only the actual token grants forwarding access.
fn parameters(admin: bool, args: impl Iterator<Item = OsString>) -> Option<String> {
    if admin {
        return None;
    }
    let (mut autostart, mut updated) = (false, false);
    for arg in args {
        if arg == ATTEMPTED || arg == FORWARD || arg == "--smoke" {
            return None;
        }
        autostart |= arg == "--autostart";
        updated |= arg == "--updated";
    }
    let mut flags = ATTEMPTED.to_owned();
    if autostart {
        flags.push_str(" --autostart");
    }
    if updated {
        flags.push_str(" --updated");
    }
    Some(flags)
}

// On cancellation or an unavailable elevation service, keep this process
// for login, latency measurements and WebVPN ticket renewal.
pub(super) fn relaunch() -> bool {
    // Inherit the original GUI's token after a verified update. Asking twice
    // would detach the new instance from the installer's process handle.
    if super::updater::awaiting_confirmation() {
        return false;
    }
    let Some(flags) = parameters(platform::can_manage_adapter(), env::args_os().skip(1)) else {
        return false;
    };
    run_as(&flags)
}

// This is called only on an explicit power-button or tray action. A rejected
// request never changes the forwarding preference or interrupts renewal.
pub(super) fn request_forwarding(hidden: bool) -> bool {
    if hidden {
        run_as(&format!("{FORWARD} --autostart"))
    } else {
        run_as(FORWARD)
    }
}

fn run_as(flags: &str) -> bool {
    let Ok(path) = env::current_exe() else {
        return false;
    };
    let file: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let args: Vec<u16> = flags.encode_utf16().chain([0]).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: windows_sys::w!("runas"),
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: the buffers are NUL-terminated and live through the synchronous
    // shell call. No process handle is requested. Balance successful COM init.
    unsafe {
        let hr = CoInitializeEx(
            null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        let started = ShellExecuteExW(&mut info) != 0;
        if hr >= 0 {
            CoUninitialize();
        }
        started
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(admin: bool, args: &[&str]) -> Option<String> {
        parameters(admin, args.iter().map(OsString::from))
    }

    #[test]
    fn ordinary_start_requests_once_and_never_assumes_approval() {
        assert_eq!(flags(false, &[]).as_deref(), Some(ATTEMPTED));
        assert_eq!(flags(false, &[ATTEMPTED]), None);
        assert_eq!(flags(false, &[FORWARD, "--autostart"]), None);
        assert_eq!(flags(true, &["--autostart"]), None);
        assert_eq!(flags(false, &["--smoke", "--tun"]), None);
    }

    #[test]
    fn autostart_and_update_survive_relaunch_without_unknown_arguments() {
        assert_eq!(
            flags(false, &["--updated", "--other", "--autostart", "--updated"]).as_deref(),
            Some("--uac-attempted --autostart --updated")
        );
        assert_eq!(flags(false, &["--updated", ATTEMPTED]), None);
    }
}
