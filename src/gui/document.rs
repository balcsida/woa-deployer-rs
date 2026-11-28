//! A window that shows a document a script wants the user to read, such as
//! a changelog. It does not hold up the script: it can be read and closed at
//! any time.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{COLOR_WINDOW, GetSysColor, GetSysColorBrush, HDC, SetBkColor};
use windows_sys::Win32::UI::Controls::WC_EDITW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW, IDCANCEL, LoadCursorW, RegisterClassExW,
    SWP_NOMOVE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WM_COMMAND, WM_CTLCOLORSTATIC, WM_NCDESTROY, WM_SETFOCUS, WM_SIZE,
    WNDCLASSEXW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VSCROLL,
};

use super::model::edit_text;
use super::win32::{ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, Font, Window, instance, wide};

const CLASS: &str = "WoaDeployerDocument";
const ID_TEXT: i32 = 201;

/// What a document window owns: its text box and the font the text box uses.
struct Document {
    text: Window,
    _font: Font,
}

/// Register the window class. Call once, before [`show`].
pub fn register() {
    let class_name = wide(CLASS);
    // SAFETY: an all-zero class description is valid; the fields that matter
    // are set, and the strings outlive the call.
    unsafe {
        let mut class: WNDCLASSEXW = std::mem::zeroed();
        class.cbSize = size_of::<WNDCLASSEXW>() as u32;
        class.lpfnWndProc = Some(procedure);
        class.hInstance = instance();
        class.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        class.hbrBackground = GetSysColorBrush(COLOR_WINDOW);
        class.lpszClassName = class_name.as_ptr();
        RegisterClassExW(&class);
    }
}

/// Open a window showing `text`, owned by `owner`.
pub fn show(owner: Window, title: &str, text: &str) {
    let (class_name, title) = (wide(CLASS), wide(title));
    // SAFETY: the class was registered by `register`, and the strings outlive the call.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            owner.0,
            null_mut(),
            instance(),
            null(),
        )
    };
    let window = Window(hwnd);
    if window.is_none() {
        return;
    }
    let scale = |dip: i32| dip * window.dpi() as i32 / 96;
    let font = Font::message(window.dpi());
    let style = ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | WS_VSCROLL | WS_TABSTOP;
    let text_box = Window::child(window, WC_EDITW, &edit_text(text), style, 0, ID_TEXT);
    text_box.set_font(&font);
    let document = Box::new(Document { text: text_box, _font: font });
    // SAFETY: the window takes ownership of the box and frees it in WM_NCDESTROY.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(document) as isize);
        SetWindowPos(hwnd, null_mut(), 0, 0, scale(640), scale(520), SWP_NOMOVE | SWP_NOZORDER);
    }
    window.show(true);
    text_box.focus();
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the pointer is either null or the box stored by `show`, which
    // lives until WM_NCDESTROY takes it back below.
    unsafe {
        let document = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Document;
        if document.is_null() {
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        match message {
            WM_SIZE => {
                let (width, height) = Window(hwnd).client_size();
                (*document).text.place(Window::NONE, 0, 0, width, height);
                0
            }
            WM_SETFOCUS => {
                (*document).text.focus();
                0
            }
            // A read-only text box asks for its colours as if it were a label; make it white.
            WM_CTLCOLORSTATIC => {
                SetBkColor(wparam as HDC, GetSysColor(COLOR_WINDOW));
                GetSysColorBrush(COLOR_WINDOW) as LRESULT
            }
            // Escape arrives as the Cancel command.
            WM_COMMAND if (wparam & 0xffff) as i32 == IDCANCEL => {
                Window(hwnd).destroy();
                0
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(document));
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}
