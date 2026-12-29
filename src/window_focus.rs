use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};

/// Focuses the window of `frame` if it is active and nothing has the focus.
/// Cheap to call every frame.
pub fn restore(frame: &eframe::Frame) {
    if let Ok(handle) = frame.window_handle()
        && let RawWindowHandle::Win32(handle) = handle.as_raw()
    {
        restore_window(HWND(handle.hwnd.get() as *mut _));
    }
}

/// Never activates `window` or takes the focus from another one. A minimized
/// window has no focus to miss: Windows gives it back on restoring.
fn restore_window(window: HWND) {
    // SAFETY: these only read the window and this thread's own focus, and a
    // window that is not this thread's active one is left alone.
    unsafe {
        if GetActiveWindow() == window
            && GetFocus().is_invalid()
            && IsWindowVisible(window).as_bool()
            && !IsIconic(window).as_bool()
        {
            let _ = SetFocus(Some(window));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::GENERIC_ALL;
    use windows::Win32::System::StationsAndDesktops::{CreateDesktopW, SetThreadDesktop};
    use windows::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SW_SHOW, SW_SHOWMAXIMIZED, ShowWindow, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    /// Moves this test's thread to a desktop that is never shown: on the real
    /// one its windows would flash up and take the keyboard from whoever is
    /// using the computer.
    fn leave_the_visible_desktop() {
        // SAFETY: the thread has no windows yet. The desktop closes with the
        // process.
        unsafe {
            let desktop = CreateDesktopW(
                w!("zapfast-window-focus-test"),
                None,
                None,
                Default::default(),
                GENERIC_ALL.0,
                None,
            )
            .unwrap();
            SetThreadDesktop(desktop).unwrap();
        }
    }

    fn window() -> HWND {
        // SAFETY: a plain window of a system class, destroyed by the test.
        unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("focus test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        }
    }

    /// Leaves `window` as opening maximized can: active, with nothing focused.
    /// Whether hiding a window takes its focus depends on the desktop, so this
    /// drops it by hand.
    fn lose_the_focus(window: HWND) {
        // SAFETY: the window belongs to this thread.
        unsafe {
            let _ = SetActiveWindow(window);
            let _ = SetFocus(None);
            assert_eq!(GetActiveWindow(), window, "the window is active");
            assert!(GetFocus().is_invalid(), "and nothing has the focus");
        }
    }

    #[test]
    fn an_active_window_without_the_keyboard_focus_gets_it() {
        // A thread of its own: the test runner's may go on to run other tests.
        std::thread::spawn(|| {
            leave_the_visible_desktop();
            let main = window();
            // SAFETY: the windows belong to this thread and outlive every use.
            unsafe {
                let _ = ShowWindow(main, SW_SHOWMAXIMIZED);
                lose_the_focus(main);
                restore_window(main);
                assert_eq!(GetFocus(), main);

                // The pop-out call window keeps the keyboard while in front.
                let popout = window();
                let _ = ShowWindow(popout, SW_SHOW);
                let _ = SetFocus(Some(popout));
                restore_window(main);
                assert_eq!(GetFocus(), popout);

                // Nor does the main window take it while it is not active.
                lose_the_focus(popout);
                restore_window(main);
                assert!(GetFocus().is_invalid());

                DestroyWindow(popout).unwrap();
                DestroyWindow(main).unwrap();
            }
        })
        .join()
        .unwrap();
    }
}
