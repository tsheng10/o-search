//! Original o-search Ctrl gesture, isolated from the registered shortcut mode.
//! Only a toggle notification leaves the callback. All keys pass through.
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};
pub(super) const TOGGLE: u32 = WM_APP + 77;
pub(super) struct Gesture(HHOOK);

impl Gesture {
    pub(super) fn start(interval: u64) -> Result<Self, String> {
        STATE.lock().reset();
        set_tap_interval_ms(interval);
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0) }
            .map(Self)
            .map_err(|e| e.to_string())
    }
}

impl Drop for Gesture {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
    }
}
/// Exact v0.1.2 double-tap Ctrl state machine:
/// fires immediately on the **2nd Ctrl key-down** after a clean 1st tap,
/// so wake-up feels instantaneous and zero-lag.
#[derive(Clone, Debug, Default)]
pub struct DoubleTapState {
    ctrl_down: bool,
    clean_press: bool,
    last_tap_up: Option<Instant>,
}

impl DoubleTapState {
    pub fn reset(&mut self) {
        self.ctrl_down = false;
        self.clean_press = false;
        self.last_tap_up = None;
    }

    /// Processes a low-level key event.
    /// Returns `true` when the 2nd clean Ctrl key-down completes a double-tap.
    pub fn on_key(
        &mut self,
        vk: u32,
        is_down: bool,
        injected: bool,
        other_modifiers_down: bool,
        now: Instant,
        tap_interval: Duration,
    ) -> bool {
        if injected {
            return false;
        }
        let is_ctrl = vk == u32::from(VK_CONTROL.0)
            || vk == u32::from(VK_LCONTROL.0)
            || vk == u32::from(VK_RCONTROL.0);

        if is_ctrl {
            if is_down {
                if self.ctrl_down {
                    // Key auto-repeat while held — ignore
                    return false;
                }
                self.ctrl_down = true;
                if !other_modifiers_down {
                    if let Some(prev_up) = self.last_tap_up {
                        if now.duration_since(prev_up) <= tap_interval {
                            self.last_tap_up = None;
                            self.clean_press = false;
                            return true;
                        }
                    }
                    self.clean_press = true;
                } else {
                    self.clean_press = false;
                }
                self.last_tap_up = None;
                return false;
            } else {
                if !self.ctrl_down {
                    return false;
                }
                self.ctrl_down = false;
                if self.clean_press && !other_modifiers_down {
                    self.last_tap_up = Some(now);
                } else {
                    self.last_tap_up = None;
                }
                self.clean_press = false;
                return false;
            }
        }

        // Any non-Ctrl key down cancels a pending tap (prevents Ctrl+C/V/Z false triggers)
        if is_down {
            self.clean_press = false;
            self.last_tap_up = None;
        }
        false
    }
}

static STATE: Mutex<DoubleTapState> = Mutex::new(DoubleTapState {
    ctrl_down: false,
    clean_press: false,
    last_tap_up: None,
});
static TAP_INTERVAL_MS: AtomicU64 = AtomicU64::new(420);
pub fn set_tap_interval_ms(ms: u64) {
    TAP_INTERVAL_MS.store(ms.clamp(180, 1200), Ordering::Relaxed);
}

#[inline]
fn is_key_down_async(vk: i32) -> bool {
    unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
}

#[inline]
fn alt_async_down() -> bool {
    is_key_down_async(i32::from(VK_MENU.0))
        || is_key_down_async(i32::from(VK_LMENU.0))
        || is_key_down_async(i32::from(VK_RMENU.0))
}

/// Exact v0.1.2 modifier_check helper: Shift (L/R), Alt (L/R), Win (L/R).
#[inline]
fn other_modifiers_async_down() -> bool {
    is_key_down_async(i32::from(VK_SHIFT.0))
        || is_key_down_async(i32::from(VK_LSHIFT.0))
        || is_key_down_async(i32::from(VK_RSHIFT.0))
        || alt_async_down()
        || is_key_down_async(i32::from(VK_LWIN.0))
        || is_key_down_async(i32::from(VK_RWIN.0))
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        let injected = (info.flags.0 & LLKHF_INJECTED.0) != 0;
        let vk = info.vkCode;

        if is_down || is_up {
            let interval = Duration::from_millis(TAP_INTERVAL_MS.load(Ordering::Relaxed));
            let other_mods = other_modifiers_async_down();
            let triggered = if let Some(mut guard) = STATE.try_lock() {
                guard.on_key(vk, is_down, injected, other_mods, Instant::now(), interval)
            } else {
                false
            };
            if triggered {
                unsafe {
                    let _ = PostThreadMessageW(GetCurrentThreadId(), TOGGLE, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_tap_ctrl_fires_immediately_on_second_keydown() {
        let mut s = DoubleTapState::default();
        let t0 = Instant::now();
        let interval = Duration::from_millis(420);
        let lctrl = u32::from(VK_LCONTROL.0);

        assert!(!s.on_key(lctrl, true, false, false, t0, interval));
        assert!(!s.on_key(
            lctrl,
            false,
            false,
            false,
            t0 + Duration::from_millis(80),
            interval
        ));
        // Second Ctrl key-down fires immediately without waiting for key-up!
        assert!(s.on_key(
            lctrl,
            true,
            false,
            false,
            t0 + Duration::from_millis(200),
            interval
        ));
        // Releasing second Ctrl must NOT fire again
        assert!(!s.on_key(
            lctrl,
            false,
            false,
            false,
            t0 + Duration::from_millis(260),
            interval
        ));
    }

    #[test]
    fn double_tap_ctrl_rejects_ctrl_c_modifiers_injected_and_timeout() {
        let t0 = Instant::now();
        let interval = Duration::from_millis(420);
        let lctrl = u32::from(VK_LCONTROL.0);

        // Ctrl+C cancels tap
        let mut s1 = DoubleTapState::default();
        s1.on_key(lctrl, true, false, false, t0, interval);
        s1.on_key(
            b'C' as u32,
            true,
            false,
            false,
            t0 + Duration::from_millis(30),
            interval,
        );
        s1.on_key(
            lctrl,
            false,
            false,
            false,
            t0 + Duration::from_millis(80),
            interval,
        );
        assert!(!s1.on_key(
            lctrl,
            true,
            false,
            false,
            t0 + Duration::from_millis(180),
            interval
        ));

        // Other modifier (Shift/Alt/Win) held cancels tap
        let mut s2 = DoubleTapState::default();
        s2.on_key(lctrl, true, false, false, t0, interval);
        s2.on_key(
            lctrl,
            false,
            false,
            false,
            t0 + Duration::from_millis(60),
            interval,
        );
        assert!(!s2.on_key(
            lctrl,
            true,
            false,
            true,
            t0 + Duration::from_millis(160),
            interval
        ));

        // Injected keys ignored
        let mut s3 = DoubleTapState::default();
        s3.on_key(lctrl, true, true, false, t0, interval);
        s3.on_key(
            lctrl,
            false,
            true,
            false,
            t0 + Duration::from_millis(50),
            interval,
        );
        assert!(!s3.on_key(
            lctrl,
            true,
            true,
            false,
            t0 + Duration::from_millis(150),
            interval
        ));

        // Timeout past tap_interval does not trigger
        let mut s4 = DoubleTapState::default();
        s4.on_key(lctrl, true, false, false, t0, interval);
        s4.on_key(
            lctrl,
            false,
            false,
            false,
            t0 + Duration::from_millis(60),
            interval,
        );
        assert!(!s4.on_key(
            lctrl,
            true,
            false,
            false,
            t0 + Duration::from_millis(600),
            interval
        ));
    }
}
