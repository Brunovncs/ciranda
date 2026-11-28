//! The window's place on the taskbar: in a call its thumbnail gets buttons to mute, deafen and
//! leave (`set_thumbs`), so neither needs the window; a call ringing flashes its button; and the
//! tray hides the window and shows it again.

use crate::tray::pictures;

/// The thumbnail's buttons in a call: mute, deafen, disconnect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thumbs {
    pub muted: bool,
    pub deafened: bool,
    /// The taskbar is dark, so the buttons are drawn light.
    pub dark: bool,
}

impl Thumbs {
    /// Each button's picture and colour. One that is "on" (muted, deafened) is red on either
    /// taskbar, as the window's own mute button is.
    fn pictures(self) -> [(&'static str, &'static str); 3] {
        let ink = if self.dark { pictures::INK_DARK } else { pictures::INK_LIGHT };
        [
            if self.muted { ("mic-off", pictures::RED) } else { ("mic", ink) },
            if self.deafened { ("headphones-off", pictures::RED) } else { ("headphones", ink) },
            ("phone-off", ink),
        ]
    }
}

pub use platform::{dark_taskbar, flash_window, forget_thumbs, hide_window, hook_taskbar, is_minimized, set_thumbs, show_window};

#[cfg(windows)]
mod platform {
    use super::Thumbs;
    use crate::tray::{Event, make_icon, pictures, small_icon};
    use crate::win32::fill;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{HICON, RegisterWindowMessageW, SW_HIDE, SW_SHOW, ShowWindowAsync};
    use windows::core::{PCWSTR, w};

    pub fn hide_window(hwnd: isize) {
        // SAFETY: asynchronous, so the window's own procedure does not run inside the caller's
        // update of the app.
        unsafe {
            let _ = ShowWindowAsync(HWND(hwnd as _), SW_HIDE);
        }
    }

    pub fn show_window(hwnd: isize) {
        // SAFETY: as in `hide_window`.
        unsafe {
            let _ = ShowWindowAsync(HWND(hwnd as _), SW_SHOW);
        }
    }

    pub fn is_minimized(hwnd: isize) -> bool {
        // SAFETY: a plain query; a window that is gone answers false.
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(HWND(hwnd as _)).as_bool() }
    }

    /// Flashes the window's taskbar button until it is brought to the front, as a call should.
    pub fn flash_window(hwnd: isize) {
        use windows::Win32::UI::WindowsAndMessaging::{FLASHW_ALL, FLASHW_TIMERNOFG, FLASHWINFO, FlashWindowEx};
        let info = FLASHWINFO {
            cbSize: size_of::<FLASHWINFO>() as u32,
            hwnd: HWND(hwnd as _),
            dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        // SAFETY: `info` is a complete FLASHWINFO for this window, read during the call only.
        unsafe {
            let _ = FlashWindowEx(&info);
        }
    }

    /// What the window's own procedure is told before GPUI's: the thumbnail's buttons and the
    /// taskbar's news. Set once, from the main thread, which owns the window.
    struct Hook {
        events: async_channel::Sender<Event>,
        /// "TaskbarButtonCreated", sent when the window gets a taskbar button: at first, after
        /// being hidden in the tray, and when Explorer starts again.
        created: u32,
    }

    static HOOK: OnceLock<Hook> = OnceLock::new();
    const HOOK_ID: usize = 0xC1DA;
    /// The thumbnail's buttons, by id.
    const THUMB_MUTE: u32 = 1;
    const THUMB_DEAFEN: u32 = 2;
    const THUMB_LEAVE: u32 = 3;

    thread_local! {
        // On the main thread, the window's: the taskbar's COM object lives in its apartment.
        static TASKBAR: RefCell<Option<windows::Win32::UI::Shell::ITaskbarList3>> = const { RefCell::new(None) };
        /// The buttons are on the window's taskbar button, so changing them is an update. A
        /// taskbar button has them added once, and a new button has none.
        static THUMBS_ADDED: Cell<bool> = const { Cell::new(false) };
        /// Each button picture, by icon and colour, drawn once.
        static BUTTON_ICONS: RefCell<HashMap<(&'static str, &'static str), isize>> = RefCell::new(HashMap::new());
    }

    /// Hears the thumbnail's buttons on the window `hwnd`. On the main thread, before its message
    /// loop next runs, so the first "TaskbarButtonCreated" is not missed.
    pub fn hook_taskbar(hwnd: isize, events: async_channel::Sender<Event>) {
        use windows::Win32::UI::Shell::SetWindowSubclass;
        // SAFETY: the window is this thread's, and `subclass` stays valid for the process.
        unsafe {
            let created = RegisterWindowMessageW(w!("TaskbarButtonCreated"));
            if HOOK.set(Hook { events, created }).is_err() {
                return;
            }
            if !SetWindowSubclass(HWND(hwnd as _), Some(subclass), HOOK_ID, 0).as_bool() {
                log::warn!("taskbar: no hook on the window, so no thumbnail buttons");
            }
        }
    }

    unsafe extern "system" fn subclass(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _: usize, _: usize) -> LRESULT {
        use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, THBN_CLICKED};
        use windows::Win32::UI::WindowsAndMessaging::{WM_COMMAND, WM_NCDESTROY, WM_SETTINGCHANGE};
        if msg == WM_NCDESTROY {
            // SAFETY: the window's last message; the hook goes before the window does.
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(subclass), HOOK_ID);
            }
        } else if let Some(h) = HOOK.get() {
            // Only sent on: what they ask for is done on the app's next turn, never in here.
            let send = |e| {
                let _ = h.events.try_send(e);
            };
            if msg == h.created {
                THUMBS_ADDED.set(false);
                send(Event::Taskbar);
            } else if msg == WM_COMMAND && (wparam.0 >> 16) & 0xFFFF == THBN_CLICKED as usize {
                let event = match (wparam.0 & 0xFFFF) as u32 {
                    THUMB_MUTE => Some(Event::Mute),
                    THUMB_DEAFEN => Some(Event::Deafen),
                    THUMB_LEAVE => Some(Event::Leave),
                    _ => None,
                };
                if let Some(e) = event {
                    send(e);
                    return LRESULT(0);
                }
            } else if msg == WM_SETTINGCHANGE && lparam.0 != 0 {
                // SAFETY: with this message, a non-null lParam is the setting's nul-terminated name.
                if unsafe { PCWSTR(lparam.0 as *const u16).to_string() }.is_ok_and(|s| s == "ImmersiveColorSet") {
                    send(Event::Taskbar);
                }
            }
        }
        // SAFETY: passes the message on to GPUI's own procedure, unchanged.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    /// Whether the taskbar is dark, which Windows can set apart from the apps' own theme.
    pub fn dark_taskbar() -> bool {
        crate::win32::registry_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "SystemUsesLightTheme")
            .is_none_or(|light| light == 0)
    }

    /// The next `set_thumbs` adds the buttons rather than changing them: the window is shown
    /// again, on a new taskbar button.
    pub fn forget_thumbs() {
        THUMBS_ADDED.set(false);
    }

    fn button_icon(name: &'static str, color: &'static str) -> HICON {
        let icon = BUTTON_ICONS.with(|icons| {
            *icons.borrow_mut().entry((name, color)).or_insert_with(|| {
                let size = small_icon();
                pictures::paint(&pictures::button_svg(name, color), size as u32).map_or(0, |px| make_icon(&px, size))
            })
        });
        HICON(icon as _)
    }

    /// Puts the thumbnail's buttons on as `thumbs` says, or hides them outside a call (a taskbar
    /// button keeps the buttons it was given). On the main thread, outside any update of the app:
    /// the taskbar may call back into the window while this waits. False when it did not take
    /// them, before the window has its taskbar button say, so the caller tries again.
    pub fn set_thumbs(hwnd: isize, thumbs: Option<Thumbs>) -> bool {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
        use windows::Win32::UI::Shell::{
            ITaskbarList3, THB_FLAGS, THB_ICON, THB_TOOLTIP, THBF_ENABLED, THBF_HIDDEN, THUMBBUTTON, TaskbarList,
        };
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        let added = THUMBS_ADDED.get();
        if thumbs.is_none() && !added {
            return true;
        }
        let hwnd = HWND(hwnd as _);
        // SAFETY: a plain query. Hidden in the tray, the window has no taskbar button; showing it
        // makes a new one, which says so.
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            THUMBS_ADDED.set(false);
            return false;
        }
        let list: Option<ITaskbarList3> = TASKBAR.with(|t| {
            let mut t = t.borrow_mut();
            if t.is_none() {
                // SAFETY: COM is initialised on this thread (GPUI's OleInitialize).
                *t = unsafe { CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER) }
                    .ok()
                    .filter(|l| unsafe { l.HrInit() }.is_ok());
            }
            t.clone()
        });
        let Some(list) = list else { return false };
        let on = thumbs.unwrap_or(Thumbs { muted: false, deafened: false, dark: true });
        let tips = [
            if on.muted { tr!("Unmute", "Ativar microfone") } else { tr!("Mute", "Silenciar") },
            if on.deafened { tr!("Undeafen", "Ativar o som") } else { tr!("Deafen", "Desativar o som") },
            tr!("Disconnect", "Desconectar"),
        ];
        let ids = [THUMB_MUTE, THUMB_DEAFEN, THUMB_LEAVE];
        let mut buttons = [THUMBBUTTON::default(); 3];
        for (b, (((name, color), tip), id)) in buttons.iter_mut().zip(on.pictures().into_iter().zip(tips).zip(ids)) {
            b.dwMask = THB_ICON | THB_TOOLTIP | THB_FLAGS;
            b.iId = id;
            b.hIcon = button_icon(name, color);
            fill(&mut b.szTip, tip);
            b.dwFlags = if thumbs.is_some() { THBF_ENABLED } else { THBF_HIDDEN };
        }
        // SAFETY: `buttons` are complete and outlive the calls. Each way is tried second when the
        // first fails: a new taskbar button not heard of yet, or one that kept its buttons.
        let done = unsafe {
            if added {
                list.ThumbBarUpdateButtons(hwnd, &buttons).or_else(|_| list.ThumbBarAddButtons(hwnd, &buttons))
            } else {
                list.ThumbBarAddButtons(hwnd, &buttons).or_else(|_| list.ThumbBarUpdateButtons(hwnd, &buttons))
            }
        };
        match done {
            Ok(()) => {
                THUMBS_ADDED.set(true);
                true
            }
            Err(e) => {
                log::debug!("taskbar: the thumbnail's buttons were not taken yet ({e})");
                THUMBS_ADDED.set(false);
                false
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::Thumbs;
    use crate::tray::Event;

    pub fn hook_taskbar(_: isize, _: async_channel::Sender<Event>) {}

    pub fn set_app_icon(_: Option<isize>, _: f32, _: Option<&Tray>, _: Option<String>) {}

    pub fn set_thumbs(_: isize, _: Option<Thumbs>) -> bool {
        true
    }

    pub fn forget_thumbs() {}

    pub fn dark_taskbar() -> bool {
        true
    }

    pub fn hide_window(_: isize) {}

    pub fn show_window(_: isize) {}

    pub fn flash_window(_: isize) {}

    pub fn is_minimized(_: isize) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_that_is_on_is_red_on_either_taskbar() {
        let t = |muted, deafened, dark| Thumbs { muted, deafened, dark }.pictures();
        assert_eq!(
            t(false, false, true),
            [("mic", pictures::INK_DARK), ("headphones", pictures::INK_DARK), ("phone-off", pictures::INK_DARK)]
        );
        assert_eq!(t(true, false, false)[0], ("mic-off", pictures::RED));
        assert_eq!(t(true, true, true)[1], ("headphones-off", pictures::RED));
        assert_eq!(t(false, false, false)[2], ("phone-off", pictures::INK_LIGHT));
    }
}
