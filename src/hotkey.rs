//! Use the original Ctrl gesture or one registered shortcut, never both.
//! An auto-reset event also lets another launch show a hidden window.
#[path = "double_ctrl.rs"]
mod double_ctrl;

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::mpsc;

use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::Threading::{CreateEventW, GetCurrentThreadId, INFINITE, SetEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
    UnregisterHotKey, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_NOREMOVE, PM_REMOVE, PeekMessageW,
    PostThreadMessageW, QS_ALLINPUT, WM_HOTKEY, WM_QUIT,
};
use windows::core::PCWSTR;

const ID: i32 = 1;
pub const INSTANCE: &str = r"Local\O-SEARCH.Compat.Show.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEvent {
    Toggle,
    Show,
}

/// The first process owns the event for the life of the listener. A second launch
/// can signal it even while the first process is still creating its UI.
pub fn acquire(name: &str, hidden: bool) -> windows::core::Result<Option<OwnedHandle>> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe {
        let handle = CreateEventW(None, false, false, PCWSTR(name.as_ptr()))?;
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let owner = OwnedHandle::from_raw_handle(handle.0);
        if !exists {
            return Ok(Some(owner));
        }
        if !hidden {
            SetEvent(handle)?;
        }
        Ok(None)
    }
}

fn parse(value: &str) -> Result<Option<(HOT_KEY_MODIFIERS, u32)>, &'static str> {
    let value = value.trim().to_ascii_uppercase();
    if value == "NONE" {
        return Ok(None);
    }
    let mut tokens = value.split('+').map(str::trim);
    let key = match tokens.next_back() {
        Some("SPACE") => u32::from(VK_SPACE.0),
        Some(k) if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
            u32::from(k.as_bytes()[0])
        }
        _ => return Err("末键应为字母、数字或 Space"),
    };
    let mut flags = MOD_NOREPEAT;
    for token in tokens {
        let flag = match token {
            "CTRL" => MOD_CONTROL,
            "ALT" => MOD_ALT,
            "SHIFT" => MOD_SHIFT,
            _ => return Err("只支持 Ctrl、Alt、Shift 修饰键"),
        };
        if flags.contains(flag) {
            return Err("修饰键重复");
        }
        flags |= flag;
    }
    if !flags.contains(MOD_CONTROL) && !flags.contains(MOD_ALT) {
        return Err("组合键需包含 Ctrl 或 Alt");
    }
    Ok(Some((flags, key)))
}

fn register(value: &str) -> Result<bool, String> {
    let Some((flags, key)) = parse(value)? else {
        return Ok(false);
    };
    unsafe { RegisterHotKey(None, ID, flags, key) }.map_err(|e| e.to_string())?;
    Ok(true)
}

pub struct Listener(u32);

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.0, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn start(
    wake: OwnedHandle,
    shortcut: String,
    tap_interval_ms: u64,
    on_event: impl Fn(HotkeyEvent) + Send + 'static,
) -> Result<(Listener, Result<bool, String>), String> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("o-search-hotkey".into())
        .spawn(move || unsafe {
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let mut gesture = None;
            let registration = if shortcut.trim().eq_ignore_ascii_case("double_ctrl") {
                double_ctrl::Gesture::start(tap_interval_ms).map(|g| {
                    gesture = Some(g);
                    true
                })
            } else {
                register(&shortcut)
            };
            let registered = gesture.is_none() && registration == Ok(true);
            let handles = [HANDLE(wake.as_raw_handle())];
            if tx.send((GetCurrentThreadId(), registration)).is_err() {
                return;
            }
            drop(tx);
            'pump: loop {
                let result = MsgWaitForMultipleObjectsEx(
                    Some(&handles),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
                if result == WAIT_OBJECT_0 {
                    on_event(HotkeyEvent::Show);
                } else if result.0 == WAIT_OBJECT_0.0 + 1 {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        match msg.message {
                            WM_QUIT => break 'pump,
                            double_ctrl::TOGGLE if gesture.is_some() => {
                                on_event(HotkeyEvent::Toggle)
                            }
                            WM_HOTKEY if registered && msg.wParam.0 == ID as usize => {
                                on_event(HotkeyEvent::Toggle);
                            }
                            _ => {}
                        }
                    }
                } else {
                    log::error!("hotkey wait failed: {:?}", GetLastError());
                    on_event(HotkeyEvent::Show);
                    break;
                }
            }
            if registered {
                let _ = UnregisterHotKey(None, ID);
            }
        })
        .map_err(|e| e.to_string())?;
    let (tid, registration) = rx.recv().map_err(|e| e.to_string())?;
    Ok((Listener(tid), registration))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn shortcut_settings() {
        let (flags, key) = parse(" ctrl + alt + o ").unwrap().unwrap();
        assert_eq!(flags, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT);
        assert_eq!(key, b'O' as u32);
        assert_eq!(parse("Alt+Space").unwrap().unwrap().1, VK_SPACE.0 as u32);
        assert_eq!(parse("none"), Ok(None));
        for bad in ["O", "Shift+A", "Ctrl+Ctrl+X", "Ctrl+Alt", "Ctrl++", "Win+O"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn registered_shortcut_dispatches_and_conflicts_do_not_disable_relaunch() {
        let name = format!(r"Local\O-SEARCH.dispatch.{}", std::process::id());
        let owner = acquire(&name, false).unwrap().unwrap();
        let (tx, rx) = mpsc::channel();
        let shortcut = "Ctrl+Alt+Shift+9";
        let (listener, registered) = start(owner, shortcut.into(), 420, move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        assert_eq!(registered, Ok(true));
        // Simulate hotkey notifications only in this test's own message queue.
        unsafe {
            PostThreadMessageW(listener.0, WM_HOTKEY, WPARAM(ID as usize), LPARAM(0)).unwrap();
        }
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(HotkeyEvent::Toggle)
        );

        let other = format!("{name}.other");
        let second = acquire(&other, false).unwrap().unwrap();
        let (tx, rx) = mpsc::channel();
        let (_second, conflict) = start(second, shortcut.into(), 420, move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        assert!(conflict.is_err());
        assert!(acquire(&other, false).unwrap().is_none());
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(HotkeyEvent::Show)
        );
    }

    #[test]
    fn relaunch_works_without_shortcut_and_during_startup() {
        let name = format!(r"Local\O-SEARCH.test.{}", std::process::id());
        let owner = acquire(&name, false).unwrap().unwrap();
        assert!(acquire(&name, false).unwrap().is_none());
        let (tx, rx) = mpsc::channel();
        let (_listener, registered) = start(owner, "none".into(), 420, move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        assert_eq!(registered, Ok(false));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(HotkeyEvent::Show)
        );
        assert!(acquire(&name, true).unwrap().is_none());
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        assert!(acquire(&name, false).unwrap().is_none());
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(HotkeyEvent::Show)
        );
    }
}
