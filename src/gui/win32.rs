//! A thin layer over the Win32 calls the window is built from, so that the
//! window code reads as what it does and the unsafe calls sit in one place.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DT_CALCRECT, DT_NOPREFIX, DT_SINGLELINE, DT_WORDBREAK, DeleteObject, DrawTextW, GetDC, HFONT, ReleaseDC,
    SelectObject,
};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OPENFILENAMEW};
use windows_sys::Win32::UI::Controls::{
    TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TD_WARNING_ICON, TDCBF_CANCEL_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, IsWindowEnabled, SetFocus};
use windows_sys::Win32::UI::Shell::{
    BFFM_INITIALIZED, BFFM_SETSELECTIONW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW, SHGetPathFromIDListEx,
    ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CreateWindowExW, DestroyWindow, GetClientRect, GetWindowTextLengthW,
    GetWindowTextW, IDCANCEL, IDYES, IsChild, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, MB_DEFBUTTON2, MB_ICONWARNING,
    MB_YESNO, MESSAGEBOX_STYLE, MessageBoxW, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SW_HIDE, SW_SHOW, SW_SHOWNORMAL, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, ShowWindow, WM_SETFONT, WS_CHILD, WS_VISIBLE,
};

// Control styles and messages, gathered here because the bindings spread
// them over several modules with differing integer types.
pub const ES_MULTILINE: u32 = 0x0004;
pub const ES_AUTOVSCROLL: u32 = 0x0040;
pub const ES_AUTOHSCROLL: u32 = 0x0080;
pub const ES_READONLY: u32 = 0x0800;
pub const CBS_DROPDOWNLIST: u32 = 0x0003;
pub const CBS_HASSTRINGS: u32 = 0x0200;
pub const BS_AUTOCHECKBOX: u32 = 0x0003;
pub const LBS_NOTIFY: u32 = 0x0001;
pub const LBS_NOINTEGRALHEIGHT: u32 = 0x0100;
pub const SS_NOPREFIX: u32 = 0x0080;
pub const SS_ENDELLIPSIS: u32 = 0x4000;
pub const PBS_MARQUEE: u32 = 0x08;
pub const TBS_AUTOTICKS: u32 = 0x01;
pub const TBM_GETPOS: u32 = 0x0400;
pub const BST_CHECKED: isize = 1;

/// A string as Win32 wants it: UTF-16 with a terminating NUL.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The module this program was loaded from.
pub fn instance() -> *mut c_void {
    // SAFETY: a null name asks for the handle of the calling process's executable.
    unsafe { GetModuleHandleW(null()) }
}

/// A window or control. Copies refer to the same window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Window(pub HWND);

impl Window {
    pub const NONE: Window = Window(null_mut());

    /// Create a child control of `parent`.
    pub fn child(parent: Window, class: *const u16, text: &str, style: u32, ex_style: u32, id: i32) -> Window {
        let text = wide(text);
        // SAFETY: `class` is a NUL-terminated class name, `text` outlives the
        // call, and a child's menu parameter is its identifier.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class,
                text.as_ptr(),
                style | WS_CHILD | WS_VISIBLE,
                0,
                0,
                0,
                0,
                parent.0,
                id as usize as _,
                instance(),
                null(),
            )
        };
        Window(hwnd)
    }

    pub fn is_none(self) -> bool {
        self.0.is_null()
    }

    pub fn send(self, message: u32, wparam: usize, lparam: isize) -> isize {
        // SAFETY: SendMessageW accepts any window handle, including a dead one.
        unsafe { SendMessageW(self.0, message, wparam, lparam) }
    }

    /// Send a message whose `lparam` is a string.
    pub fn send_text(self, message: u32, wparam: usize, text: &str) -> isize {
        let text = wide(text);
        self.send(message, wparam, text.as_ptr() as isize)
    }

    pub fn text(self) -> String {
        // SAFETY: the buffer is one longer than the reported length, and the
        // length passed is the buffer's.
        unsafe {
            let length = GetWindowTextLengthW(self.0).max(0) as usize;
            let mut buffer = vec![0u16; length + 1];
            let copied = GetWindowTextW(self.0, buffer.as_mut_ptr(), buffer.len() as i32).max(0) as usize;
            String::from_utf16_lossy(&buffer[..copied.min(length)])
        }
    }

    pub fn set_text(self, text: &str) {
        let text = wide(text);
        // SAFETY: `text` is NUL-terminated and outlives the call.
        unsafe { SetWindowTextW(self.0, text.as_ptr()) };
    }

    pub fn enable(self, enabled: bool) {
        // SAFETY: EnableWindow accepts any window handle.
        unsafe { EnableWindow(self.0, enabled.into()) };
    }

    pub fn is_enabled(self) -> bool {
        // SAFETY: IsWindowEnabled accepts any window handle.
        unsafe { IsWindowEnabled(self.0) != 0 }
    }

    /// The window or control that keyboard input goes to, if it is one of this thread's.
    pub fn focused() -> Window {
        // SAFETY: takes no arguments and returns a handle or null.
        Window(unsafe { GetFocus() })
    }

    /// Whether this is a control inside `parent` (and still exists).
    pub fn is_inside(self, parent: Window) -> bool {
        // SAFETY: IsChild accepts any window handles.
        !self.is_none() && unsafe { IsChild(parent.0, self.0) != 0 }
    }

    pub fn show(self, visible: bool) {
        // SAFETY: ShowWindow accepts any window handle.
        unsafe { ShowWindow(self.0, if visible { SW_SHOW } else { SW_HIDE }) };
    }

    pub fn focus(self) {
        // SAFETY: SetFocus accepts any window handle.
        unsafe { SetFocus(self.0) };
    }

    pub fn destroy(self) {
        // SAFETY: DestroyWindow accepts any window handle of this thread.
        unsafe { DestroyWindow(self.0) };
    }

    /// Move and size the window, and put it after `after` in the tab order.
    pub fn place(self, after: Window, x: i32, y: i32, width: i32, height: i32) {
        let flags = SWP_NOACTIVATE | if after.is_none() { SWP_NOZORDER } else { 0 };
        // SAFETY: SetWindowPos accepts any window handles.
        unsafe { SetWindowPos(self.0, after.0, x, y, width.max(0), height.max(0), flags) };
    }

    pub fn set_font(self, font: &Font) {
        self.send(WM_SETFONT, font.0 as usize, 1);
    }

    pub fn dpi(self) -> u32 {
        // SAFETY: GetDpiForWindow accepts any window handle and returns 0 for a dead one.
        match unsafe { GetDpiForWindow(self.0) } {
            0 => 96,
            dpi => dpi,
        }
    }

    /// Width and height of the client area.
    pub fn client_size(self) -> (i32, i32) {
        let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: `rect` is a live output.
        unsafe { GetClientRect(self.0, &mut rect) };
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    // --- list boxes of the drop-down kind ---------------------------------

    pub fn set_items(self, items: &[String], selected: Option<usize>) {
        self.send(CB_RESETCONTENT, 0, 0);
        for item in items {
            self.send_text(CB_ADDSTRING, 0, item);
        }
        self.select(selected);
    }

    pub fn select(self, index: Option<usize>) {
        // An index of -1 clears the selection.
        self.send(CB_SETCURSEL, index.unwrap_or(usize::MAX), 0);
    }

    pub fn selected(self) -> Option<usize> {
        usize::try_from(self.send(CB_GETCURSEL, 0, 0)).ok()
    }

    // --- list boxes that show all their lines -------------------------------

    pub fn set_lines(self, lines: &[String], selected: Option<usize>) {
        self.send(LB_RESETCONTENT, 0, 0);
        for line in lines {
            self.send_text(LB_ADDSTRING, 0, line);
        }
        // An index of -1 clears the selection.
        self.send(LB_SETCURSEL, selected.unwrap_or(usize::MAX), 0);
    }

    pub fn selected_line(self) -> Option<usize> {
        usize::try_from(self.send(LB_GETCURSEL, 0, 0)).ok()
    }
}

/// For trying the layout at a display scale this machine does not have: the
/// environment variable `WOA_DEPLOYER_DPI` (96 is 100 %, 144 is 150 %) makes
/// text and spacing that size. The title bar and the insides of the standard
/// controls keep the real scale, so it shows the layout, not the exact look.
pub fn scale_override() -> Option<u32> {
    std::env::var("WOA_DEPLOYER_DPI").ok()?.trim().parse().ok().filter(|dpi| (48..=960).contains(dpi))
}

/// Prepare this thread for the dialogs of the shell, which are built on COM.
/// Call once, on the thread that shows the windows.
pub fn prepare_shell() {
    // SAFETY: initialises COM for this thread; it stays so for the life of the program.
    unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
}

/// The languages the user has Windows show itself in, most wanted first,
/// as lower-case codes such as `en-gb`.
pub fn ui_languages() -> Vec<String> {
    let (mut count, mut length) = (0u32, 0u32);
    // SAFETY: the first call asks for the length needed, the second fills a
    // buffer of that length; the names come back NUL-separated.
    unsafe {
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, null_mut(), &mut length) == 0 || length == 0 {
            return Vec::new();
        }
        let mut buffer = vec![0u16; length as usize];
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buffer.as_mut_ptr(), &mut length) == 0 {
            return Vec::new();
        }
        buffer.split(|unit| *unit == 0).filter(|name| !name.is_empty()).map(|name| String::from_utf16_lossy(name).to_lowercase()).collect()
    }
}

/// A font, deleted when dropped. Controls using it must be given another first.
pub struct Font(pub HFONT);

impl Font {
    /// The font Windows uses for dialogs and messages, sized for `dpi`.
    pub fn message(dpi: u32) -> Font {
        let mut metrics = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        // SAFETY: `metrics` is a live output of the size stated in its first field.
        let ok = unsafe { SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, metrics.cbSize, (&raw mut metrics).cast(), 0, dpi) };
        if ok == 0 {
            return Font(null_mut());
        }
        // SAFETY: the font description was filled in by the call above.
        Font(unsafe { CreateFontIndirectW(&metrics.lfMessageFont) })
    }

    /// Size of `text` in this font: on one line, or wrapped to `width` when given.
    pub fn measure(&self, window: Window, text: &str, width: Option<i32>) -> (i32, i32) {
        if text.is_empty() {
            return (0, 0);
        }
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut rect = RECT { left: 0, top: 0, right: width.unwrap_or(0).max(1), bottom: 0 };
        let format = DT_CALCRECT | DT_NOPREFIX | if width.is_some() { DT_WORDBREAK } else { DT_SINGLELINE };
        // SAFETY: the device context is released before returning, the
        // previous font is put back, and `text` is passed with its length.
        unsafe {
            let dc = GetDC(window.0);
            let previous = SelectObject(dc, self.0);
            DrawTextW(dc, text.as_ptr(), text.len() as i32, &mut rect, format);
            SelectObject(dc, previous);
            ReleaseDC(window.0, dc);
        }
        (rect.right - rect.left, rect.bottom - rect.top)
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the font was created by this value and is deleted once.
            unsafe { DeleteObject(self.0) };
        }
    }
}

/// Show a message box and return which button was pressed.
pub fn message_box(owner: Window, caption: &str, text: &str, style: MESSAGEBOX_STYLE) -> i32 {
    let (text, caption) = (wide(text), wide(caption));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe { MessageBoxW(owner.0, text.as_ptr(), caption.as_ptr(), style) }
}

/// Ask before something that cannot be undone. The button that goes ahead
/// carries `action` as its label; Cancel is the default, so Enter is safe.
pub fn confirm(owner: Window, title: &str, heading: &str, details: &str, action: &str) -> bool {
    const GO_AHEAD: i32 = 100;
    let (title, heading, details, action) = (wide(title), wide(heading), wide(details), wide(action));
    let buttons = [TASKDIALOG_BUTTON { nButtonID: GO_AHEAD, pszButtonText: action.as_ptr() }];
    // SAFETY: an all-zero configuration is valid; the fields that matter are set below.
    let mut config: TASKDIALOGCONFIG = unsafe { std::mem::zeroed() };
    config.cbSize = size_of::<TASKDIALOGCONFIG>() as u32;
    config.hwndParent = owner.0;
    config.dwFlags = TDF_ALLOW_DIALOG_CANCELLATION;
    config.dwCommonButtons = TDCBF_CANCEL_BUTTON;
    config.pszWindowTitle = title.as_ptr();
    config.Anonymous1.pszMainIcon = TD_WARNING_ICON;
    config.pszMainInstruction = heading.as_ptr();
    config.pszContent = details.as_ptr();
    config.cButtons = buttons.len() as u32;
    config.pButtons = buttons.as_ptr();
    config.nDefaultButton = IDCANCEL;
    let mut pressed = 0;
    // The task dialog only exists in the version of the common controls that
    // the program's manifest asks for. Look it up rather than depend on it,
    // so that a build without the manifest still asks, if less clearly.
    type TaskDialogIndirect = unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut i32) -> i32;
    let library = wide("comctl32.dll");
    // SAFETY: the name is NUL-terminated; a function found under this name
    // has the signature above; every pointer in `config` outlives the call.
    unsafe {
        let module = LoadLibraryW(library.as_ptr());
        if let Some(function) = GetProcAddress(module, c"TaskDialogIndirect".as_ptr().cast()) {
            let show: TaskDialogIndirect = std::mem::transmute(function);
            if show(&config, &mut pressed, null_mut(), null_mut()) >= 0 {
                return pressed == GO_AHEAD;
            }
        }
        let text: Vec<u16> = heading[..heading.len() - 1].iter().chain(&wide("\n\n")[..2]).chain(&details).copied().collect();
        MessageBoxW(owner.0, text.as_ptr(), title.as_ptr(), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES
    }
}

/// Let the user pick an existing file. `filters` are pairs of a description
/// and a pattern such as `*.wim;*.esd`.
pub fn open_file(owner: Window, title: &str, filters: &[(&str, &str)], start: Option<&Path>) -> Option<PathBuf> {
    let title = wide(title);
    let mut filter: Vec<u16> = Vec::new();
    for (description, pattern) in filters {
        filter.extend(description.encode_utf16().chain([0]));
        filter.extend(pattern.encode_utf16().chain([0]));
    }
    filter.push(0);
    let folder = start.filter(|folder| folder.is_dir()).map(|folder| wide(&folder.display().to_string()));
    let mut file = vec![0u16; 32768];
    // SAFETY: an all-zero OPENFILENAMEW is valid; the fields that matter are set below.
    let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    dialog.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    dialog.hwndOwner = owner.0;
    dialog.lpstrFilter = filter.as_ptr();
    dialog.lpstrFile = file.as_mut_ptr();
    dialog.nMaxFile = file.len() as u32;
    dialog.lpstrInitialDir = folder.as_ref().map_or(null(), |folder| folder.as_ptr());
    dialog.lpstrTitle = title.as_ptr();
    dialog.Flags = OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR;
    // SAFETY: every pointer in `dialog` refers to a buffer that outlives the call.
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        return None;
    }
    let length = file.iter().position(|unit| *unit == 0).unwrap_or(0);
    (length > 0).then(|| PathBuf::from(String::from_utf16_lossy(&file[..length])))
}

/// Let the user pick a folder, or make one. The dialog opens at `start`, or
/// at the nearest folder above it that exists.
pub fn choose_folder(owner: Window, title: &str, start: Option<&Path>) -> Option<PathBuf> {
    unsafe extern "system" fn on_message(hwnd: HWND, message: u32, _lparam: LPARAM, data: LPARAM) -> i32 {
        if message == BFFM_INITIALIZED && data != 0 {
            // SAFETY: `data` is the NUL-terminated path given below, which outlives the dialog.
            unsafe { SendMessageW(hwnd, BFFM_SETSELECTIONW, 1, data) };
        }
        0
    }
    let title = wide(title);
    let start = start.and_then(|start| start.ancestors().find(|folder| folder.is_dir())).map(|folder| wide(&folder.display().to_string()));
    let mut name = [0u16; 260];
    let info = BROWSEINFOW {
        hwndOwner: owner.0,
        pidlRoot: null_mut(),
        pszDisplayName: name.as_mut_ptr(),
        lpszTitle: title.as_ptr(),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        lpfn: Some(on_message),
        lParam: start.as_ref().map_or(0, |start| start.as_ptr() as isize),
        iImage: 0,
    };
    let mut path = vec![0u16; 32768];
    // SAFETY: every pointer in `info` refers to a buffer that outlives the
    // call; the item list returned is freed once, and `path` is as long as stated.
    unsafe {
        let item = SHBrowseForFolderW(&info);
        if item.is_null() {
            return None;
        }
        let found = SHGetPathFromIDListEx(item, path.as_mut_ptr(), path.len() as u32, 0) != 0;
        CoTaskMemFree(item.cast());
        if !found {
            return None;
        }
    }
    let length = path.iter().position(|unit| *unit == 0).unwrap_or(0);
    (length > 0).then(|| PathBuf::from(String::from_utf16_lossy(&path[..length])))
}

/// Show the web page at `address` in the user's browser. Returns false when
/// Windows could not find anything to open it with.
pub fn open_address(owner: Window, address: &str) -> bool {
    let (verb, address) = (wide("open"), wide(address));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let result = unsafe { ShellExecuteW(owner.0, verb.as_ptr(), address.as_ptr(), null(), null(), SW_SHOWNORMAL) };
    result as usize > 32
}

/// Start `program` with administrator rights, which makes Windows ask the
/// user. Returns false when it was not started (usually: the user said no).
pub fn run_elevated(owner: Window, program: &Path, parameters: &str) -> bool {
    let (verb, program, parameters) = (wide("runas"), wide(&program.display().to_string()), wide(parameters));
    // SAFETY: all strings are NUL-terminated and outlive the call.
    let result = unsafe { ShellExecuteW(owner.0, verb.as_ptr(), program.as_ptr(), parameters.as_ptr(), null(), SW_SHOWNORMAL) };
    // ShellExecuteW reports success as a value above 32.
    result as usize > 32
}
